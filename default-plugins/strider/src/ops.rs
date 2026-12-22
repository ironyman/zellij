//! What changes files (makes, renames, deletes, copies and moves them) and opens them with the
//! system's default application: commands run on the host, on absolute paths (so that a
//! selection made in other folders can be copied here). On Windows they are PowerShell scripts,
//! passed encoded so that no path needs quoting; elsewhere the usual tools, with `--` before the
//! paths.

use std::collections::BTreeMap;

use zellij_tile::prelude::*;

use crate::platform::Platform;

/// The context key that marks the results of these commands (its value is what was done, to say
/// so once it is).
pub const CONTEXT_KEY: &str = "strider_op";
/// The context key of the results of opening a file with the default application on Unix, which
/// tries `xdg-open`, then `open` (macOS).
pub const OPEN_CONTEXT_KEY: &str = "strider_open";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    NewFolder(String),
    NewFile(String),
    Rename { from: String, to: String },
    Delete(Vec<String>),
    Copy { sources: Vec<String>, to: String },
    Move { sources: Vec<String>, to: String },
}

impl Op {
    /// What it did, said once it is done.
    pub fn done(&self) -> String {
        let items = |n: usize| {
            if n == 1 {
                "1 item".to_owned()
            } else {
                format!("{} items", n)
            }
        };
        match self {
            Op::NewFolder(path) => format!("created {}/", file_name(path)),
            Op::NewFile(path) => format!("created {}", file_name(path)),
            Op::Rename { to, .. } => format!("renamed to {}", file_name(to)),
            Op::Delete(paths) => format!("deleted {}", items(paths.len())),
            Op::Copy { sources, .. } => format!("copied {}", items(sources.len())),
            Op::Move { sources, .. } => format!("moved {}", items(sources.len())),
        }
    }
}

fn file_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
}

/// Runs `op` on the host; its result comes back as a `RunCommandResult` with `CONTEXT_KEY`.
/// The paths are absolute, as the host writes them.
pub fn run(op: &Op, platform: Platform) {
    let command: Vec<String> = match platform {
        Platform::Windows => powershell(&script(op)),
        Platform::Unix => unix_command(op),
    };
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), op.done());
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    run_command(&command, context);
}

/// Opens `path` with the application the system opens such files with.
pub fn open_with_default_app(path: &str, platform: Platform) {
    let mut context = BTreeMap::new();
    match platform {
        // (Explorer opens a file with its application, a folder in a window)
        Platform::Windows => {
            context.insert(OPEN_CONTEXT_KEY.to_owned(), String::new());
            run_command(&["explorer.exe", path], context);
        },
        Platform::Unix => {
            context.insert(OPEN_CONTEXT_KEY.to_owned(), path.to_owned());
            run_command(&["xdg-open", path], context);
        },
    }
}

/// After `xdg-open` failed (eg. on macOS), the other way to open `path`.
pub fn open_with_default_app_again(path: &str) {
    run_command(&["open", path], BTreeMap::new());
}

fn unix_command(op: &Op) -> Vec<String> {
    let mut command: Vec<String> = match op {
        Op::NewFolder(_) => vec!["mkdir".into(), "-p".into()],
        Op::NewFile(_) => vec!["touch".into()],
        Op::Rename { .. } => vec!["mv".into(), "-n".into()],
        Op::Delete(_) => vec!["rm".into(), "-rf".into()],
        Op::Copy { .. } => vec!["cp".into(), "-R".into()],
        Op::Move { .. } => vec!["mv".into()],
    };
    command.push("--".into());
    match op {
        Op::NewFolder(path) | Op::NewFile(path) => command.push(path.clone()),
        Op::Rename { from, to } => {
            command.push(from.clone());
            command.push(to.clone());
        },
        Op::Delete(paths) => command.extend(paths.iter().cloned()),
        Op::Copy { sources, to } | Op::Move { sources, to } => {
            command.extend(sources.iter().cloned());
            command.push(format!("{}/", to.trim_end_matches('/')));
        },
    }
    command
}

/// The PowerShell script that does `op`: it stops at the first error (and says it).
pub fn script(op: &Op) -> String {
    let quote = |path: &str| format!("'{}'", path.replace('\'', "''"));
    let list = |paths: &[String]| paths.iter().map(|p| quote(p)).collect::<Vec<_>>().join(",");
    let body = match op {
        Op::NewFolder(path) => format!(
            "New-Item -ItemType Directory -Force -Path {} | Out-Null",
            quote(path)
        ),
        Op::NewFile(path) => format!("New-Item -ItemType File -Path {} | Out-Null", quote(path)),
        Op::Rename { from, to } => format!(
            "if (Test-Path -LiteralPath {to}) {{ throw 'already exists' }}; Move-Item -LiteralPath {from} -Destination {to}",
            from = quote(from),
            to = quote(to)
        ),
        Op::Delete(paths) => format!("Remove-Item -LiteralPath {} -Recurse -Force", list(paths)),
        Op::Copy { sources, to } => format!(
            "Copy-Item -LiteralPath {} -Destination {} -Recurse -Force",
            list(sources),
            quote(to)
        ),
        Op::Move { sources, to } => format!(
            "Move-Item -LiteralPath {} -Destination {} -Force",
            list(sources),
            quote(to)
        ),
    };
    format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; {}",
        body
    )
}

fn powershell(script: &str) -> Vec<String> {
    vec![
        "powershell.exe".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-EncodedCommand".into(),
        encode_command(script),
    ]
}

/// What `-EncodedCommand` takes: the script in UTF-16LE, in base64.
pub fn encode_command(script: &str) -> String {
    let bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The first line of what a failed command said, to show.
pub fn error_of(exit_code: Option<i32>, stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let line = stderr
        .lines()
        .map(str::trim)
        // (PowerShell's own lines around the message)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with("At line:")
                && !line.starts_with("+ ")
                && !line.starts_with("#< CLIXML")
        })
        .map(|line| line.to_owned());
    match (line, exit_code) {
        (Some(line), _) => line,
        (None, Some(code)) => format!("failed (exit code {})", code),
        (None, None) => "failed".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn encoded_commands_are_utf16() {
        // what `[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes('dir'))` gives
        assert_eq!(encode_command("dir"), "ZABpAHIA");
    }

    #[test]
    fn scripts_quote_paths_literally() {
        let op = Op::Delete(vec!["C:\\a b\\it's".to_owned(), "C:\\$x".to_owned()]);
        assert!(script(&op)
            .ends_with("Remove-Item -LiteralPath 'C:\\a b\\it''s','C:\\$x' -Recurse -Force"));
    }

    #[test]
    fn unix_commands_end_options_before_the_paths() {
        let op = Op::Copy {
            sources: vec!["/a/-x".to_owned()],
            to: "/b".to_owned(),
        };
        assert_eq!(unix_command(&op), vec!["cp", "-R", "--", "/a/-x", "/b/"]);
    }

    #[test]
    fn powershell_noise_is_skipped() {
        let stderr = b"#< CLIXML\r\nAt line:1 char:5\r\nCannot find path 'x'\r\n";
        assert_eq!(error_of(Some(1), stderr), "Cannot find path 'x'");
    }
}
