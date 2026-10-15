use anyhow::Result;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::engine::Engine as _;
use zellij_utils::{data::CopyDestination, input::options::Clipboard};

use super::copy_command::CopyCommand;

pub(crate) enum ClipboardProvider {
    Command(CopyCommand),
    Osc52(Clipboard),
}

impl ClipboardProvider {
    pub(crate) fn set_content(&self, content: &str) -> Result<Option<String>> {
        match &self {
            ClipboardProvider::Command(command) => {
                command.set(content.to_string())?;
                Ok(None)
            },
            ClipboardProvider::Osc52(clipboard) => {
                let dest = match clipboard {
                    #[cfg(not(target_os = "macos"))]
                    Clipboard::Primary => 'p',
                    #[cfg(target_os = "macos")] // primary selection does not exist on macos
                    Clipboard::Primary => 'c',
                    Clipboard::System => 'c',
                };
                Ok(Some(format!(
                    "\u{1b}]52;{};{}\u{1b}\\",
                    dest,
                    BASE64_STANDARD.encode(content)
                )))
            },
        }
    }

    pub(crate) fn as_copy_destination(&self) -> CopyDestination {
        match self {
            ClipboardProvider::Command(_) => CopyDestination::Command,
            ClipboardProvider::Osc52(clipboard) => match clipboard {
                Clipboard::Primary => CopyDestination::Primary,
                Clipboard::System => CopyDestination::System,
            },
        }
    }
}

/// The text in the system clipboard of the machine the server runs on (for pasting with a right
/// click), with its line endings as a terminal pastes them (a carriage return per line).
pub(crate) fn read_system_clipboard() -> Option<String> {
    let text = read_platform_clipboard()?;
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

// tests paste from this rather than from the clipboard of the machine
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_CLIPBOARD: std::cell::RefCell<Option<String>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
fn read_platform_clipboard() -> Option<String> {
    TEST_CLIPBOARD.with(|clipboard| clipboard.borrow().clone())
}

#[cfg(all(windows, not(test)))]
fn read_platform_clipboard() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    // (another program may have it open for a moment)
    let mut opened = false;
    for _ in 0..10 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !opened {
        log::error!("failed to open the clipboard to paste from it");
        return None;
    }
    let text = unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT as u32);
        if handle.is_null() {
            None
        } else {
            let data = GlobalLock(handle) as *const u16;
            if data.is_null() {
                None
            } else {
                let mut len = 0;
                while *data.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(data, len));
                GlobalUnlock(handle);
                Some(text)
            }
        }
    };
    unsafe {
        CloseClipboard();
    }
    text
}

#[cfg(all(not(windows), not(test)))]
fn read_platform_clipboard() -> Option<String> {
    use std::process::{Command, Stdio};
    let commands: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbpaste", &[])]
    } else {
        &[
            ("wl-paste", &["--no-newline"]),
            ("xclip", &["-selection", "clipboard", "-o"]),
            ("xsel", &["--clipboard", "--output"]),
        ]
    };
    commands.iter().find_map(|(program, args)| {
        let output = Command::new(program)
            .args(*args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if output.status.success() {
            String::from_utf8(output.stdout).ok()
        } else {
            None
        }
    })
}
