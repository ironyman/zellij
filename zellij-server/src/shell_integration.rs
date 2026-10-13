//! Shell integration for PowerShell (pwsh and powershell).
//!
//! PowerShell's location (`$PWD`) is not its process working directory: `Set-Location` does not
//! change the latter, so reading the cwd of the shell's process returns the directory it was
//! started in. To know where the shell is, we load a small script into it that wraps the prompt
//! and reports the location with OSC 7 each time the prompt is drawn.
//!
//! The script is passed with the `shell_integration_args` option (by default
//! `-NoExit -Command "<script>"`), appended to the shell's command line when the process is
//! created. This runs it after the user's profile, so it wraps whatever prompt the profile set
//! up. The `RunCommand` itself is left untouched so the arguments don't show up in pane titles,
//! re-runs or serialized sessions.

use std::borrow::Cow;
use std::path::Path;
use std::sync::RwLock;

use zellij_utils::input::{command::RunCommand, options::DEFAULT_SHELL_INTEGRATION_ARGS};

/// Mirrors the `shell_integration` and `shell_integration_args` options: the text to append to
/// the command line, or `None` when shell integration is off. Set from the server thread.
static APPENDED_ARGS: RwLock<Option<String>> = RwLock::new(None);

pub fn configure(enabled: bool, args: Option<String>) {
    let args = enabled.then(|| args.unwrap_or_else(|| DEFAULT_SHELL_INTEGRATION_ARGS.to_owned()));
    *APPENDED_ARGS.write().unwrap() = args;
}

/// Arguments that don't run anything themselves, so the shell is still an interactive one we can
/// load the script into.
const PASSIVE_POWERSHELL_ARGS: &[&str] = &[
    "-nologo",
    "-noprofile",
    "-nop",
    "-login",
    "-l",
    "-mta",
    "-sta",
    "-noprofileloadtime",
];

fn is_powershell(command: &Path) -> bool {
    command
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.eq_ignore_ascii_case("pwsh") || stem.eq_ignore_ascii_case("powershell"))
        .unwrap_or(false)
}

/// What to append to the command line of `cmd`, quoted like a Windows command line: the
/// `shell_integration_args` when shell integration is on and `cmd` is an interactive PowerShell.
pub fn appended_args(cmd: &RunCommand) -> Option<String> {
    let interactive = cmd
        .args
        .iter()
        .all(|arg| PASSIVE_POWERSHELL_ARGS.contains(&arg.to_ascii_lowercase().as_str()));
    if !interactive || !is_powershell(&cmd.command) {
        return None;
    }
    APPENDED_ARGS
        .read()
        .unwrap()
        .clone()
        .filter(|args| !args.trim().is_empty())
}

/// The arguments to start `cmd` with: its own, plus the shell integration ones if any.
#[cfg_attr(windows, allow(dead_code))]
pub fn args_for_spawn(cmd: &RunCommand) -> Cow<'_, [String]> {
    match appended_args(cmd) {
        Some(appended) => {
            let mut args = cmd.args.clone();
            args.extend(split_command_line(&appended));
            Cow::Owned(args)
        },
        None => Cow::Borrowed(&cmd.args),
    }
}

/// Removes the arguments added by `appended_args` from a process's command line, as read back
/// from the OS.
pub fn strip_injected_args(cmd: &mut Vec<String>) {
    let Some(appended) = APPENDED_ARGS.read().unwrap().clone() else {
        return;
    };
    let injected = split_command_line(&appended);
    if !injected.is_empty()
        && cmd.len() > injected.len()
        && cmd[cmd.len() - injected.len()..] == injected[..]
    {
        cmd.truncate(cmd.len() - injected.len());
    }
}

/// Splits a command line into arguments the way Windows programs do (`CommandLineToArgvW`):
/// whitespace separates arguments outside of double quotes, `""` inside quotes and `\"` are a
/// literal quote, and backslashes are only special before a quote.
pub fn split_command_line(command_line: &str) -> Vec<String> {
    let mut args = vec![];
    let mut current = String::new();
    let mut in_arg = false;
    let mut in_quotes = false;
    let mut chars = command_line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut backslashes = 1;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    backslashes += 1;
                }
                in_arg = true;
                if chars.peek() == Some(&'"') {
                    current.extend(std::iter::repeat('\\').take(backslashes / 2));
                    if backslashes % 2 == 1 {
                        chars.next();
                        current.push('"');
                    }
                } else {
                    current.extend(std::iter::repeat('\\').take(backslashes));
                }
            },
            '"' => {
                in_arg = true;
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            },
            c if c.is_whitespace() && !in_quotes => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            },
            c => {
                in_arg = true;
                current.push(c);
            },
        }
    }
    if in_arg {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    // the configuration is global
    static LOCK: Mutex<()> = Mutex::new(());

    fn cmd(command: &str, args: &[&str]) -> RunCommand {
        RunCommand {
            command: PathBuf::from(command),
            args: args.iter().map(|a| a.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn interactive_powershell_gets_the_default_args() {
        let _lock = LOCK.lock().unwrap();
        configure(true, None);
        let mut commands = vec!["pwsh", "pwsh.exe", "/usr/bin/pwsh", "PowerShell.EXE"];
        if cfg!(windows) {
            commands.push("C:\\Program Files\\PowerShell\\7\\pwsh.exe");
        }
        for command in commands {
            let run_command = cmd(command, &["-NoLogo"]);
            assert_eq!(
                appended_args(&run_command).as_deref(),
                Some(DEFAULT_SHELL_INTEGRATION_ARGS)
            );
            let args = args_for_spawn(&run_command);
            assert_eq!(args.len(), 4);
            assert_eq!(args[..3], ["-NoLogo", "-NoExit", "-Command"]);
            assert!(args[3]
                .trim()
                .starts_with("if (-not $global:__ZellijShellIntegration)"));
            assert!(args[3].trim().ends_with('}'));
        }
    }

    #[test]
    fn other_commands_are_left_alone() {
        let _lock = LOCK.lock().unwrap();
        configure(true, None);
        for (command, args) in [
            ("cmd.exe", &[][..]),
            ("bash", &[][..]),
            ("pwsh", &["-Command", "ls"][..]),
            ("pwsh", &["-File", "script.ps1"][..]),
            ("powershell", &["-NoExit", "-Command", "x"][..]),
        ] {
            let run_command = cmd(command, args);
            assert_eq!(appended_args(&run_command), None);
            assert_eq!(*args_for_spawn(&run_command), run_command.args);
        }
    }

    #[test]
    fn the_args_can_be_changed_or_turned_off() {
        let _lock = LOCK.lock().unwrap();
        let pwsh = cmd("pwsh", &[]);
        configure(
            true,
            Some("-NoExit -Command \". C:\\my integration.ps1\"".to_owned()),
        );
        assert_eq!(
            *args_for_spawn(&pwsh),
            ["-NoExit", "-Command", ". C:\\my integration.ps1"]
        );
        configure(true, Some("  ".to_owned()));
        assert_eq!(appended_args(&pwsh), None);
        configure(false, None);
        assert_eq!(appended_args(&pwsh), None);
        configure(true, None);
    }

    #[test]
    fn injected_args_are_stripped_from_the_command_line() {
        let _lock = LOCK.lock().unwrap();
        configure(true, None);
        let mut command_line = vec!["pwsh.exe".to_owned(), "-NoLogo".to_owned()];
        command_line.extend(split_command_line(DEFAULT_SHELL_INTEGRATION_ARGS));
        strip_injected_args(&mut command_line);
        assert_eq!(command_line, ["pwsh.exe", "-NoLogo"]);

        let mut unrelated = vec![
            "pwsh.exe".to_owned(),
            "-Command".to_owned(),
            "ls".to_owned(),
        ];
        strip_injected_args(&mut unrelated);
        assert_eq!(unrelated, ["pwsh.exe", "-Command", "ls"]);
    }

    #[test]
    fn command_lines_are_split_like_windows_does() {
        assert_eq!(split_command_line("  a  b\tc "), ["a", "b", "c"]);
        assert_eq!(split_command_line(r#""a b" c"#), ["a b", "c"]);
        assert_eq!(split_command_line(r#"a"b c"d"#), ["ab cd"]);
        assert_eq!(split_command_line(r#""""#), [""]);
        assert_eq!(split_command_line(r#""a""b""#), [r#"a"b"#]);
        assert_eq!(split_command_line(r#"a\\b"#), [r#"a\\b"#]);
        assert_eq!(split_command_line(r#"a\"b"#), [r#"a"b"#]);
        assert_eq!(split_command_line(r#""a\\" b"#), [r#"a\"#, "b"]);
        assert_eq!(split_command_line(r#"'\'"#), [r#"'\'"#]);
    }

    #[test]
    fn default_script_has_no_double_quotes() {
        let args = split_command_line(DEFAULT_SHELL_INTEGRATION_ARGS);
        assert_eq!(args.len(), 3);
        assert!(!args[2].contains('"'));
    }
}
