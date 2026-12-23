//! Decoding of Windows Terminal's win32-input-mode (`CSI ? 9001 h`).
//!
//! In this mode every key event arrives as `CSI Vk ; Sc ; Uc ; Kd ; Cs ; Rc _` (virtual key code,
//! scan code, unicode char, key down, control key state, repeat count), which carries the full
//! modifier state. Legacy encodings do not: eg. Ctrl+Backspace and Ctrl+H are both sent as 0x08, so
//! Ctrl+Backspace would trigger a "Ctrl h" keybinding.
//!
//! We rewrite these events back into the legacy byte encoding the rest of the input pipeline
//! expects (so that eg. bracketed paste, which contains win32-encoded Enter key presses, keeps
//! working), except for the keys that encoding cannot represent unambiguously. Those are handed
//! out as already-decoded keys instead.
//!
//! <https://github.com/microsoft/terminal/blob/main/doc/specs/%234999%20-%20Improved%20keyboard%20handling%20in%20Conpty.md>

use zellij_utils::data::{BareKey, KeyModifier, KeyWithModifier};
use zellij_utils::vendored::termwiz::input::{
    KeyCode, KeyCodeEncodeModes, KeyboardEncoding, Modifiers,
};

#[cfg(windows)]
pub(crate) const ENABLE_WIN32_INPUT_MODE: &str = "\u{1b}[?9001h";
#[cfg(windows)]
pub(crate) const DISABLE_WIN32_INPUT_MODE: &str = "\u{1b}[?9001l";

// a generous upper bound for `CSI Vk;Sc;Uc;Kd;Cs;Rc _`, beyond which we stop looking
const MAX_SEQUENCE_LENGTH: usize = 48;

const RIGHT_ALT_PRESSED: u32 = 0x0001;
const LEFT_ALT_PRESSED: u32 = 0x0002;
const RIGHT_CTRL_PRESSED: u32 = 0x0004;
const LEFT_CTRL_PRESSED: u32 = 0x0008;
const SHIFT_PRESSED: u32 = 0x0010;

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_ESCAPE: u32 = 0x1b;
const VK_SPACE: u32 = 0x20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyboardInput {
    /// Bytes for the regular (termwiz/kitty) input parsers.
    Bytes(Vec<u8>),
    /// A key the legacy encoding cannot represent unambiguously, and the bytes to send to the
    /// focused pane for it.
    Key(KeyWithModifier, Vec<u8>),
}

#[derive(Debug, Default)]
pub(crate) struct Win32InputDecoder {
    // the start of a sequence that was cut off at the end of the previous read
    pending: Vec<u8>,
    // the first half of a character outside the basic multilingual plane
    high_surrogate: Option<u16>,
}

impl Win32InputDecoder {
    pub fn feed(&mut self, input: &[u8]) -> Vec<KeyboardInput> {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(input);
        let mut output = Output::default();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] != 0x1b {
                output.push_bytes(&bytes[index..index + 1]);
                index += 1;
                continue;
            }
            match parse_sequence(&bytes[index..]) {
                Parsed::Sequence(params, length) => {
                    if let Some(input) = self.decode(&params) {
                        output.push(input);
                    }
                    index += length;
                },
                Parsed::Incomplete => {
                    self.pending = bytes[index..].to_vec();
                    break;
                },
                Parsed::NotWin32 => {
                    output.push_bytes(&bytes[index..index + 1]);
                    index += 1;
                },
            }
        }
        output.inputs
    }
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }
    /// Gives up on a sequence that never completed, returning its bytes as they are.
    pub fn flush(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.pending)
    }
    fn decode(&mut self, params: &[u32; 6]) -> Option<KeyboardInput> {
        let [virtual_key, _scan_code, unicode_char, key_down, control_key_state, repeat_count] =
            *params;
        if key_down == 0 || is_modifier_key(virtual_key) {
            return None;
        }
        let character = match unicode_char {
            0 => None,
            0xD800..=0xDBFF => {
                self.high_surrogate = Some(unicode_char as u16);
                return None;
            },
            0xDC00..=0xDFFF => {
                let high = self.high_surrogate.take()?;
                char::decode_utf16([high, unicode_char as u16]).next()?.ok()
            },
            _ => char::from_u32(unicode_char),
        };
        let input = decode_key(virtual_key, character, control_key_state)?;
        let repeat_count = repeat_count.clamp(1, 64) as usize;
        Some(match input {
            KeyboardInput::Bytes(bytes) => KeyboardInput::Bytes(bytes.repeat(repeat_count)),
            // decoded keys are rare enough (and auto-repeat on them unusual enough) that a single
            // event is fine
            key => key,
        })
    }
}

#[derive(Default)]
struct Output {
    inputs: Vec<KeyboardInput>,
}

impl Output {
    fn push(&mut self, input: KeyboardInput) {
        match input {
            KeyboardInput::Bytes(bytes) => self.push_bytes(&bytes),
            key => self.inputs.push(key),
        }
    }
    fn push_bytes(&mut self, bytes: &[u8]) {
        match self.inputs.last_mut() {
            Some(KeyboardInput::Bytes(existing)) => existing.extend_from_slice(bytes),
            _ => self.inputs.push(KeyboardInput::Bytes(bytes.to_vec())),
        }
    }
}

enum Parsed {
    Sequence([u32; 6], usize),
    Incomplete,
    NotWin32,
}

fn parse_sequence(bytes: &[u8]) -> Parsed {
    // bytes[0] is ESC
    match bytes.get(1) {
        None => return Parsed::Incomplete,
        Some(b'[') => {},
        Some(_) => return Parsed::NotWin32,
    }
    // defaults as per the spec
    let mut params = [0, 0, 0, 0, 0, 1];
    let mut param_index = 0;
    let mut current: Option<u32> = None;
    for (offset, byte) in bytes.iter().enumerate().skip(2) {
        if offset >= MAX_SEQUENCE_LENGTH {
            return Parsed::NotWin32;
        }
        match byte {
            b'0'..=b'9' => {
                let digit = (byte - b'0') as u32;
                current = Some(
                    current
                        .unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(digit),
                );
            },
            b';' => {
                if let (Some(value), Some(param)) = (current.take(), params.get_mut(param_index)) {
                    *param = value;
                }
                param_index += 1;
            },
            b'_' => {
                if let (Some(value), Some(param)) = (current.take(), params.get_mut(param_index)) {
                    *param = value;
                }
                return Parsed::Sequence(params, offset + 1);
            },
            _ => return Parsed::NotWin32,
        }
    }
    Parsed::Incomplete
}

fn is_modifier_key(virtual_key: u32) -> bool {
    matches!(
        virtual_key,
        0x10..=0x12 // shift, control, alt
            | 0x14 // caps lock
            | 0x5B | 0x5C // windows keys
            | 0x90 | 0x91 // num lock, scroll lock
            | 0xA0..=0xA5 // left/right shift, control, alt
    )
}

fn decode_key(
    virtual_key: u32,
    character: Option<char>,
    control_key_state: u32,
) -> Option<KeyboardInput> {
    let ctrl = control_key_state & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0;
    let alt = control_key_state & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0;
    let shift = control_key_state & SHIFT_PRESSED != 0;
    // AltGr is reported as right alt + left control
    let altgr = control_key_state & RIGHT_ALT_PRESSED != 0
        && control_key_state & LEFT_CTRL_PRESSED != 0
        && character.map(|c| !c.is_control()).unwrap_or(false);

    let alt_prefix = |bytes: Vec<u8>| -> Vec<u8> {
        if alt && !altgr {
            let mut prefixed = vec![0x1b];
            prefixed.extend(bytes);
            prefixed
        } else {
            bytes
        }
    };
    let modifiers = || {
        let mut modifiers = vec![];
        if ctrl {
            modifiers.push(KeyModifier::Ctrl);
        }
        if alt {
            modifiers.push(KeyModifier::Alt);
        }
        if shift {
            modifiers.push(KeyModifier::Shift);
        }
        modifiers.into_iter().collect()
    };

    match virtual_key {
        // the legacy encoding of Ctrl+Backspace (0x08) is the same as Ctrl+H
        VK_BACK if ctrl => Some(KeyboardInput::Key(
            KeyWithModifier::new_with_modifiers(BareKey::Backspace, modifiers()),
            alt_prefix(vec![0x08]),
        )),
        // win32 reports Backspace with the character 0x08 (which would read as Ctrl+H), while
        // terminals send DEL for it
        VK_BACK => Some(KeyboardInput::Bytes(alt_prefix(vec![0x7f]))),
        // a lone ESC byte is ambiguous with the start of an Alt+<key> sequence
        VK_ESCAPE => Some(KeyboardInput::Key(
            KeyWithModifier::new_with_modifiers(BareKey::Esc, modifiers()),
            alt_prefix(vec![0x1b]),
        )),
        VK_TAB if shift && !ctrl => Some(KeyboardInput::Bytes(b"\x1b[Z".to_vec())),
        VK_SPACE if ctrl && character.map(|c| c == ' ').unwrap_or(true) => {
            Some(KeyboardInput::Bytes(alt_prefix(vec![0x00])))
        },
        // Ctrl with a punctuation key: the terminal reports no character for it (or the
        // character alone), so it is reported as the key - the character it has without Shift,
        // with all of its modifiers (Ctrl Shift ; is not Ctrl ;) - and the pane gets the
        // character, if there was one, as before
        _ if ctrl
            && !altgr
            && is_punctuation_key(virtual_key)
            && character.map_or(true, |c| !c.is_control()) =>
        {
            let key = unshifted_char(virtual_key)?;
            let bytes = character
                .map(|c| {
                    let mut buf = [0u8; 4];
                    alt_prefix(c.encode_utf8(&mut buf).as_bytes().to_vec())
                })
                .unwrap_or_default();
            Some(KeyboardInput::Key(
                KeyWithModifier::new_with_modifiers(BareKey::Char(key), modifiers()),
                bytes,
            ))
        },
        _ => match character {
            Some(c) => {
                let mut buf = [0u8; 4];
                let bytes = c.encode_utf8(&mut buf).as_bytes().to_vec();
                Some(KeyboardInput::Bytes(alt_prefix(bytes)))
            },
            None => encode_non_character_key(virtual_key, ctrl, alt, shift)
                .map(|bytes| KeyboardInput::Bytes(bytes)),
        },
    }
}

/// The OEM keys: punctuation, whose characters depend on the keyboard layout.
fn is_punctuation_key(virtual_key: u32) -> bool {
    matches!(virtual_key, 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2)
}

/// The character a key produces without modifiers, in the current keyboard layout.
#[cfg(windows)]
fn unshifted_char(virtual_key: u32) -> Option<char> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_CHAR};
    let mapped = unsafe { MapVirtualKeyW(virtual_key, MAPVK_VK_TO_CHAR) };
    // (the top bit marks a dead key)
    if mapped == 0 || mapped & 0x8000_0000 != 0 {
        return None;
    }
    char::from_u32(mapped).filter(|c| !c.is_control())
}

/// The character a key produces without modifiers, in the US keyboard layout.
#[cfg(not(windows))]
fn unshifted_char(virtual_key: u32) -> Option<char> {
    Some(match virtual_key {
        0xBA => ';',
        0xBB => '=',
        0xBC => ',',
        0xBD => '-',
        0xBE => '.',
        0xBF => '/',
        0xC0 => '`',
        0xDB => '[',
        0xDC => '\\',
        0xDD => ']',
        0xDE => '\'',
        _ => return None,
    })
}

/// Keys that do not produce a character (arrows, function keys...) or whose character was
/// swallowed by the modifiers (eg. Ctrl+Alt+<letter> on some layouts).
fn encode_non_character_key(
    virtual_key: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<Vec<u8>> {
    let key_code = match virtual_key {
        0x0D => KeyCode::Enter,
        0x21 => KeyCode::PageUp,
        0x22 => KeyCode::PageDown,
        0x23 => KeyCode::End,
        0x24 => KeyCode::Home,
        0x25 => KeyCode::LeftArrow,
        0x26 => KeyCode::UpArrow,
        0x27 => KeyCode::RightArrow,
        0x28 => KeyCode::DownArrow,
        0x2D => KeyCode::Insert,
        0x2E => KeyCode::Delete,
        0x30..=0x39 => KeyCode::Char(char::from_u32(virtual_key)?),
        0x41..=0x5A => KeyCode::Char(char::from_u32(virtual_key)?.to_ascii_lowercase()),
        0x70..=0x87 => KeyCode::Function((virtual_key - 0x6F) as u8),
        _ => return None,
    };
    let mut modifiers = Modifiers::NONE;
    if ctrl {
        modifiers |= Modifiers::CTRL;
    }
    if alt {
        modifiers |= Modifiers::ALT;
    }
    if shift {
        modifiers |= Modifiers::SHIFT;
    }
    let modes = KeyCodeEncodeModes {
        encoding: KeyboardEncoding::Xterm,
        application_cursor_keys: false,
        newline_mode: false,
        modify_other_keys: None,
    };
    key_code
        .encode(modifiers, modes, true)
        .ok()
        .filter(|encoded| !encoded.is_empty())
        .map(|encoded| encoded.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_down(virtual_key: u32, unicode_char: u32, control_key_state: u32) -> String {
        format!(
            "\x1b[{};0;{};1;{};1_",
            virtual_key, unicode_char, control_key_state
        )
    }

    fn key_up(virtual_key: u32, unicode_char: u32, control_key_state: u32) -> String {
        format!(
            "\x1b[{};0;{};0;{};1_",
            virtual_key, unicode_char, control_key_state
        )
    }

    fn feed(decoder: &mut Win32InputDecoder, input: &str) -> Vec<KeyboardInput> {
        decoder.feed(input.as_bytes())
    }

    fn bytes(b: &[u8]) -> KeyboardInput {
        KeyboardInput::Bytes(b.to_vec())
    }

    #[test]
    fn ctrl_backspace_is_not_ctrl_h() {
        let mut decoder = Win32InputDecoder::default();
        let ctrl_down = key_down(0x11, 0, LEFT_CTRL_PRESSED);
        let ctrl_backspace = key_down(VK_BACK, 0x7f, LEFT_CTRL_PRESSED);
        let ctrl_h = key_down(0x48, 0x08, LEFT_CTRL_PRESSED);
        assert_eq!(
            feed(&mut decoder, &format!("{}{}", ctrl_down, ctrl_backspace)),
            vec![KeyboardInput::Key(
                KeyWithModifier::new(BareKey::Backspace).with_ctrl_modifier(),
                vec![0x08]
            )]
        );
        assert_eq!(feed(&mut decoder, &ctrl_h), vec![bytes(&[0x08])]);
    }

    #[test]
    fn plain_keys_become_legacy_bytes_and_key_ups_are_dropped() {
        let mut decoder = Win32InputDecoder::default();
        let input = format!(
            "{}{}{}{}{}{}",
            key_down(0x41, 'a' as u32, 0),
            key_up(0x41, 'a' as u32, 0),
            key_down(0x4C, 0x0c, LEFT_CTRL_PRESSED),
            key_down(0x4B, 'k' as u32, LEFT_ALT_PRESSED),
            key_down(0x08, 0x08, 0),
            key_down(0x08, 0x08, LEFT_ALT_PRESSED),
        );
        // Backspace is sent as DEL, not as its win32 character (0x08 - which is Ctrl+H)
        assert_eq!(
            feed(&mut decoder, &input),
            vec![bytes(b"a\x0c\x1bk\x7f\x1b\x7f")]
        );
    }

    #[test]
    fn ctrl_with_a_punctuation_key_is_that_key_with_its_modifiers() {
        let mut decoder = Win32InputDecoder::default();
        let key = |text: &str| text.parse::<KeyWithModifier>().unwrap();
        // ; is 0xBA (on a US layout); with Ctrl the terminal reports no character
        assert_eq!(
            feed(&mut decoder, &key_down(0xBA, 0, LEFT_CTRL_PRESSED)),
            vec![KeyboardInput::Key(key("Ctrl ;"), vec![])]
        );
        assert_eq!(
            feed(
                &mut decoder,
                &key_down(0xBA, 0, LEFT_CTRL_PRESSED | SHIFT_PRESSED)
            ),
            vec![KeyboardInput::Key(key("Ctrl Shift ;"), vec![])]
        );
        // a character the terminal did report goes to the pane, unless the key is bound
        assert_eq!(
            feed(&mut decoder, &key_down(0xBA, ';' as u32, LEFT_CTRL_PRESSED)),
            vec![KeyboardInput::Key(key("Ctrl ;"), b";".to_vec())]
        );
        // without Ctrl, and for the control characters of Ctrl [ and the like, as before
        assert_eq!(
            feed(&mut decoder, &key_down(0xBA, ':' as u32, SHIFT_PRESSED)),
            vec![bytes(b":")]
        );
        assert_eq!(
            feed(&mut decoder, &key_down(0xDB, 0x1b, LEFT_CTRL_PRESSED)),
            vec![bytes(b"\x1b")]
        );
    }

    #[test]
    fn escape_is_unambiguous() {
        let mut decoder = Win32InputDecoder::default();
        assert_eq!(
            feed(&mut decoder, &key_down(VK_ESCAPE, 0x1b, 0)),
            vec![KeyboardInput::Key(
                KeyWithModifier::new(BareKey::Esc),
                vec![0x1b]
            )]
        );
    }

    #[test]
    fn bracketed_paste_with_win32_enter_stays_one_paste() {
        let mut decoder = Win32InputDecoder::default();
        let input = format!(
            "\x1b[200~line1{}{}line2\x1b[201~",
            key_down(0x0D, 13, 0),
            key_up(0x0D, 13, 0)
        );
        assert_eq!(
            feed(&mut decoder, &input),
            vec![bytes(b"\x1b[200~line1\rline2\x1b[201~")]
        );
    }

    #[test]
    fn other_sequences_pass_through() {
        let mut decoder = Win32InputDecoder::default();
        let input = "\x1b[<0;10;5M\x1b[A\x1bOP";
        assert_eq!(feed(&mut decoder, input), vec![bytes(input.as_bytes())]);
    }

    #[test]
    fn sequences_split_across_reads_are_completed() {
        let mut decoder = Win32InputDecoder::default();
        let sequence = key_down(0x41, 'a' as u32, 0);
        let (first, second) = sequence.split_at(5);
        assert_eq!(
            feed(&mut decoder, &format!("x{}", first)),
            vec![bytes(b"x")]
        );
        assert!(decoder.has_pending());
        assert_eq!(feed(&mut decoder, second), vec![bytes(b"a")]);
        assert!(!decoder.has_pending());
    }

    #[test]
    fn altgr_characters_have_no_modifiers() {
        let mut decoder = Win32InputDecoder::default();
        let altgr = RIGHT_ALT_PRESSED | LEFT_CTRL_PRESSED;
        assert_eq!(
            feed(&mut decoder, &key_down(0x51, '@' as u32, altgr)),
            vec![bytes(b"@")]
        );
    }

    #[test]
    fn surrogate_pairs_are_combined() {
        let mut decoder = Win32InputDecoder::default();
        let input = format!("{}{}", key_down(0, 0xD83D, 0), key_down(0, 0xDE00, 0));
        assert_eq!(feed(&mut decoder, &input), vec![bytes("😀".as_bytes())]);
    }

    #[test]
    fn non_character_keys_use_xterm_sequences() {
        let mut decoder = Win32InputDecoder::default();
        let input = format!(
            "{}{}{}",
            key_down(0x26, 0, 0),
            key_down(0x25, 0, LEFT_CTRL_PRESSED),
            key_down(0x09, 9, SHIFT_PRESSED)
        );
        assert_eq!(
            feed(&mut decoder, &input),
            vec![bytes(b"\x1b[A\x1b[1;5D\x1b[Z")]
        );
    }
}
