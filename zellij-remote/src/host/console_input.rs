//! Typing into the console of a program that runs in a terminal outside Zellij (eg. Claude Code
//! in Windows Terminal), so that a device can send it a message as it can to one in a Zellij
//! pane. Windows only: a console's input buffer can be written to by any process attached to the
//! console, as key presses - which is what the program reads when the user types.
//!
//! A process is attached to one console at most, so attaching to the program's detaches the
//! bridge from its own: the bridge runs a helper instead (`zellij --remote <cache folder>
//! console-input <pid>`, see `type_into`), which attaches, writes the key presses and ends.
//!
//! Multi-line text is pasted (bracketed, `ESC [200~ ... ESC [201~`), as `send_message` does in a
//! Zellij pane, so that its new lines do not submit it early: a pane's pty turns those bytes into
//! key presses the same way.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

/// What the helper is asked to type (on its stdin, as JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleInput {
    /// Text typed as it is (pasted when it has more than one line)
    #[serde(default)]
    pub text: String,
    /// Keys pressed after it, by the names `zellij action send-keys` takes (eg. `Enter`, `Esc`,
    /// `Up`, `Ctrl c`, `1`)
    #[serde(default)]
    pub keys: Vec<String>,
}

/// A key press: its virtual-key code, the character it types (0: none), and whether Ctrl is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub virtual_key: u16,
    pub character: u16,
    pub ctrl: bool,
    pub shift: bool,
}

/// Virtual-key codes (winuser.h).
mod vk {
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const RETURN: u16 = 0x0D;
    pub const ESCAPE: u16 = 0x1B;
    pub const SPACE: u16 = 0x20;
    /// A character with no key of its own (what `SendInput` types Unicode with)
    pub const PACKET: u16 = 0xE7;
}

/// The key presses that type `c`.
fn char_keys(c: char) -> Vec<Key> {
    let virtual_key = |c: char| match c {
        'a'..='z' => (c.to_ascii_uppercase() as u16, false),
        'A'..='Z' => (c as u16, true),
        '0'..='9' => (c as u16, false),
        ' ' => (vk::SPACE, false),
        '\t' => (vk::TAB, false),
        '\r' | '\n' => (vk::RETURN, false),
        '\u{1b}' => (vk::ESCAPE, false),
        _ => (vk::PACKET, false),
    };
    let mut units = [0u16; 2];
    c.encode_utf16(&mut units)
        .iter()
        .map(|&unit| {
            let (key, shift) = virtual_key(c);
            Key {
                virtual_key: key,
                character: unit,
                ctrl: false,
                shift,
            }
        })
        .collect()
}

fn text_keys(text: &str) -> Vec<Key> {
    text.chars().flat_map(char_keys).collect()
}

/// The key presses of a key named as `zellij action send-keys` takes it.
pub fn named_key(name: &str) -> Result<Vec<Key>> {
    let key = |virtual_key, character: u16| {
        vec![Key {
            virtual_key,
            character,
            ctrl: false,
            shift: false,
        }]
    };
    Ok(match name {
        "Enter" => key(vk::RETURN, '\r' as u16),
        "Esc" | "Escape" => key(vk::ESCAPE, 0x1b),
        "Tab" => key(vk::TAB, '\t' as u16),
        "Backspace" => key(vk::BACK, 0x08),
        "Space" => key(vk::SPACE, ' ' as u16),
        // (as the escape sequences a terminal sends: what a program in a pty gets for them)
        "Up" => text_keys("\u{1b}[A"),
        "Down" => text_keys("\u{1b}[B"),
        "Right" => text_keys("\u{1b}[C"),
        "Left" => text_keys("\u{1b}[D"),
        "BackTab" => text_keys("\u{1b}[Z"),
        _ => {
            if let Some(letter) = name.strip_prefix("Ctrl ") {
                let mut chars = letter.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_alphabetic() => {
                        let upper = c.to_ascii_uppercase();
                        vec![Key {
                            virtual_key: upper as u16,
                            character: upper as u16 - 'A' as u16 + 1,
                            ctrl: true,
                            shift: false,
                        }]
                    },
                    _ => bail!("unknown key {}", name),
                }
            } else {
                let mut chars = name.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if !c.is_control() => char_keys(c),
                    _ => bail!("unknown key {}", name),
                }
            }
        },
    })
}

/// The key presses for what is asked: the text (pasted when it has more than one line), then the
/// keys.
pub fn key_presses(input: &ConsoleInput) -> Result<Vec<Key>> {
    let mut keys = if input.text.contains('\n') {
        let text = input.text.replace("\r\n", "\n");
        text_keys(&format!("\u{1b}[200~{}\u{1b}[201~", text))
    } else {
        text_keys(&input.text)
    };
    for name in &input.keys {
        keys.extend(named_key(name)?);
    }
    Ok(keys)
}

/// Types into the console of process `pid`, through the helper (see the module's header).
/// `program` is the zellij that runs the bridge, `cache_dir` the folder it was given.
pub async fn type_into(
    program: &str,
    cache_dir: &std::path::Path,
    pid: u32,
    input: &ConsoleInput,
) -> Result<()> {
    use anyhow::Context;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    if !cfg!(windows) {
        bail!("typing into a terminal outside Zellij works on Windows only");
    }
    // (checked here too, so that a bad key is told before anything is typed)
    key_presses(input)?;
    let mut command = tokio::process::Command::new(program);
    command
        .arg("--remote")
        .arg(cache_dir)
        .args(["console-input", &pid.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // (no console of its own: it attaches to the program's)
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(DETACHED_PROCESS);
    }
    let mut child = command
        .spawn()
        .context("failed to start the console helper")?;
    let mut stdin = child
        .stdin
        .take()
        .context("no stdin for the console helper")?;
    stdin.write_all(&serde_json::to_vec(input)?).await?;
    drop(stdin);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait_with_output())
        .await
        .context("the console helper did not finish")??;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!(
            "could not type into its terminal: {}",
            error
                .trim()
                .lines()
                .last()
                .map_or("the helper failed", |line| line
                    .trim_start_matches("Error: "))
        );
    }
    Ok(())
}

/// The helper's side (`console-input <pid>`): reads a `ConsoleInput` from stdin and types it into
/// the console of `pid`.
pub fn helper_main(pid: &str) -> Result<()> {
    use anyhow::Context;
    use std::io::Read;
    let pid: u32 = pid.parse().context("console-input needs a process id")?;
    let mut json = String::new();
    std::io::stdin().read_to_string(&mut json)?;
    let input: ConsoleInput = serde_json::from_str(&json).context("invalid input")?;
    let keys = key_presses(&input)?;
    write_keys(pid, &keys)
}

#[cfg(windows)]
fn write_keys(pid: u32, keys: &[Key]) -> Result<()> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, WriteConsoleInputW, INPUT_RECORD, INPUT_RECORD_0, KEY_EVENT,
        KEY_EVENT_RECORD, KEY_EVENT_RECORD_0, LEFT_CTRL_PRESSED, SHIFT_PRESSED,
    };
    const ENTER_SCAN_CODE: u16 = 0x1C;
    let records: Vec<INPUT_RECORD> = keys
        .iter()
        .flat_map(|key| {
            [true, false].map(|down| INPUT_RECORD {
                EventType: KEY_EVENT as u16,
                Event: INPUT_RECORD_0 {
                    KeyEvent: KEY_EVENT_RECORD {
                        bKeyDown: down as i32,
                        wRepeatCount: 1,
                        wVirtualKeyCode: key.virtual_key,
                        wVirtualScanCode: if key.virtual_key == vk::RETURN {
                            ENTER_SCAN_CODE
                        } else {
                            0
                        },
                        uChar: KEY_EVENT_RECORD_0 {
                            UnicodeChar: key.character,
                        },
                        dwControlKeyState: if key.ctrl { LEFT_CTRL_PRESSED } else { 0 }
                            | if key.shift { SHIFT_PRESSED } else { 0 },
                    },
                },
            })
        })
        .collect();
    // SAFETY: plain Win32 calls; the handle is closed before the console is left, and `records`
    // outlives the write.
    unsafe {
        FreeConsole();
        if AttachConsole(pid) == 0 {
            bail!(
                "could not attach to the console of process {}: {}",
                pid,
                std::io::Error::last_os_error()
            );
        }
        let name: Vec<u16> = "CONIN$\0".encode_utf16().collect();
        let input = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if input == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error();
            FreeConsole();
            bail!("could not open the console's input: {}", error);
        }
        // (in parts: a console takes a limited number of records at a time)
        let mut result = Ok(());
        for chunk in records.chunks(512) {
            let mut written = 0u32;
            if WriteConsoleInputW(input, chunk.as_ptr(), chunk.len() as u32, &mut written) == 0
                || written as usize != chunk.len()
            {
                result = Err(anyhow::anyhow!(
                    "could not write to the console's input: {}",
                    std::io::Error::last_os_error()
                ));
                break;
            }
        }
        CloseHandle(input);
        FreeConsole();
        result
    }
}

#[cfg(not(windows))]
fn write_keys(_pid: u32, _keys: &[Key]) -> Result<()> {
    bail!("typing into a terminal outside Zellij works on Windows only")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(keys: &[Key]) -> String {
        String::from_utf16_lossy(&keys.iter().map(|k| k.character).collect::<Vec<_>>())
    }

    #[test]
    fn a_line_is_typed_and_more_lines_are_pasted() {
        let line = key_presses(&ConsoleInput {
            text: "fix it".to_owned(),
            keys: vec!["Enter".to_owned()],
        })
        .unwrap();
        assert_eq!(typed(&line), "fix it\r");
        assert_eq!(line.last().unwrap().virtual_key, vk::RETURN);
        assert_eq!(line[0].virtual_key, 'F' as u16);

        let lines = key_presses(&ConsoleInput {
            text: "one\r\ntwo".to_owned(),
            keys: vec![],
        })
        .unwrap();
        assert_eq!(typed(&lines), "\u{1b}[200~one\ntwo\u{1b}[201~");
    }

    #[test]
    fn keys_are_named_as_send_keys_names_them() {
        assert_eq!(typed(&named_key("Esc").unwrap()), "\u{1b}");
        assert_eq!(typed(&named_key("Up").unwrap()), "\u{1b}[A");
        let ctrl_c = named_key("Ctrl c").unwrap();
        assert_eq!((ctrl_c[0].character, ctrl_c[0].ctrl), (3, true));
        assert_eq!(typed(&named_key("1").unwrap()), "1");
        // (beyond the Basic Multilingual Plane: two UTF-16 units)
        assert_eq!(typed(&named_key("😀").unwrap()), "😀");
        assert!(named_key("Hyper x").is_err());
    }

    /// Types into a console program it starts (cmd reading a line), as the bridge does
    /// into Claude Code's terminal, and checks what the program read.
    #[cfg(windows)]
    #[test]
    fn a_program_in_another_console_reads_what_is_typed() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out =
            std::env::temp_dir().join(format!("zellij-console-input-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&out);
        // (reading the console itself: its stdin is this test's, not the console)
        let mut program = Command::new("cmd.exe")
            .raw_arg(format!(
                "/d /v:on /c \"set /p line=<CON & echo !line!>\"{}\"\"",
                out.display()
            ))
            .creation_flags(CREATE_NEW_CONSOLE | CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .spawn()
            .expect("cmd");
        // (until it waits for the line)
        std::thread::sleep(std::time::Duration::from_secs(3));
        // the helper's side, in a process of its own (attaching detaches this one's console)
        let helper = std::env::current_exe().unwrap();
        let typed = Command::new(helper)
            .args([
                "--exact",
                "host::console_input::tests::helper_in_a_process_of_its_own",
                "--ignored",
                "--nocapture",
            ])
            .env("ZELLIJ_CONSOLE_INPUT_TEST_PID", program.id().to_string())
            .output()
            .unwrap();
        let status = program.wait_timeout_or_kill();
        assert!(
            typed.status.success(),
            "{}{}",
            String::from_utf8_lossy(&typed.stdout),
            String::from_utf8_lossy(&typed.stderr)
        );
        let read = std::fs::read_to_string(&out).unwrap_or_default();
        let _ = std::fs::remove_file(&out);
        assert!(status, "the program did not end");
        assert_eq!(read.trim_end(), "fix the build, then run the tests");
    }

    /// The helper's side of the test above (run by it, in a process of its own).
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn helper_in_a_process_of_its_own() {
        let Ok(pid) = std::env::var("ZELLIJ_CONSOLE_INPUT_TEST_PID") else {
            return;
        };
        // (or what ZELLIJ_CONSOLE_INPUT_TEST_JSON says, to try other programs by hand)
        let input = match std::env::var("ZELLIJ_CONSOLE_INPUT_TEST_JSON") {
            Ok(json) => serde_json::from_str(&json).unwrap(),
            Err(_) => ConsoleInput {
                text: "fix the build, then run the tests".to_owned(),
                keys: vec!["Enter".to_owned()],
            },
        };
        let keys = key_presses(&input).unwrap();
        write_keys(pid.parse().unwrap(), &keys).unwrap();
    }

    #[cfg(windows)]
    trait WaitTimeout {
        fn wait_timeout_or_kill(&mut self) -> bool;
    }

    #[cfg(windows)]
    impl WaitTimeout for std::process::Child {
        /// Whether it ended within 10 seconds (else it is killed).
        fn wait_timeout_or_kill(&mut self) -> bool {
            for _ in 0..100 {
                if let Ok(Some(_)) = self.try_wait() {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let _ = self.kill();
            let _ = self.wait();
            false
        }
    }
}
