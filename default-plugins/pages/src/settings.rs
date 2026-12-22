use std::collections::BTreeMap;

use zellij_tile::prelude::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detect {
    Shells,
    Editors,
    TaskManagers,
}

/// A value offered for a setting, eg. a detected shell. `value` is what gets written to the
/// config, `detail` is extra context shown next to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub value: String,
    pub detail: String,
}

const SHELLS_WINDOWS: &[&str] = &["pwsh", "powershell", "cmd", "nu", "bash", "wsl"];
const SHELLS_UNIX: &[&str] = &[
    "bash", "zsh", "fish", "nu", "pwsh", "sh", "dash", "ksh", "tcsh", "xonsh", "elvish",
];
const EDITORS_WINDOWS: &[&str] = &["code", "nvim", "vim", "hx", "micro", "nano", "notepad"];
const EDITORS_UNIX: &[&str] = &["nvim", "vim", "vi", "hx", "micro", "nano", "emacs", "code"];
/// In order of preference (`btm` is bottom).
pub const TASK_MANAGERS: &[&str] = &["btop", "htop", "btm", "top"];
// common install locations that are usually not on the PATH
const EXTRA_WINDOWS_LOCATIONS: &[(&str, &str)] = &[("C:\\Program Files\\Git\\bin", "bash")];

const DETECT_CONTEXT_KEY: &str = "command_palette_detect";
const PLATFORM_CONTEXT_KEY: &str = "command_palette_platform";

/// Looks for installed executables. Results arrive as `RunCommandResult` events that should be
/// passed to `handle_detection_result`. We try the Windows lookup first, and fall back to a POSIX
/// shell if `where.exe` is not available.
pub fn start_detection() {
    for detect in [Detect::Shells, Detect::Editors, Detect::TaskManagers] {
        let candidates = match detect {
            Detect::Shells => SHELLS_WINDOWS,
            Detect::Editors => EDITORS_WINDOWS,
            Detect::TaskManagers => TASK_MANAGERS,
        };
        let mut cmd: Vec<String> = vec!["where.exe".to_owned()];
        cmd.extend(candidates.iter().map(|c| c.to_string()));
        if detect == Detect::Shells {
            cmd.extend(
                EXTRA_WINDOWS_LOCATIONS
                    .iter()
                    .map(|(dir, name)| format!("{}:{}", dir, name)),
            );
        }
        run_detection_command(cmd, detect, "windows");
    }
}

fn run_detection_command(cmd: Vec<String>, detect: Detect, platform: &str) {
    let mut context = BTreeMap::new();
    context.insert(
        DETECT_CONTEXT_KEY.to_owned(),
        detect_name(detect).to_owned(),
    );
    context.insert(PLATFORM_CONTEXT_KEY.to_owned(), platform.to_owned());
    let cmd: Vec<&str> = cmd.iter().map(|s| s.as_str()).collect();
    run_command(&cmd, context);
}

fn detect_name(detect: Detect) -> &'static str {
    match detect {
        Detect::Shells => "shells",
        Detect::Editors => "editors",
        Detect::TaskManagers => "task_managers",
    }
}

/// Returns the detected executables if this result belongs to a detection command.
pub fn handle_detection_result(
    stdout: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<(Detect, Vec<Suggestion>)> {
    let detect = match context.get(DETECT_CONTEXT_KEY)?.as_str() {
        "shells" => Detect::Shells,
        "editors" => Detect::Editors,
        "task_managers" => Detect::TaskManagers,
        _ => return None,
    };
    let platform = context.get(PLATFORM_CONTEXT_KEY)?;
    let stdout = String::from_utf8_lossy(stdout);
    let found = if platform == "windows" {
        parse_windows_paths(&stdout)
    } else {
        parse_unix_paths(&stdout)
    };
    if found.is_empty() && platform == "windows" {
        // where.exe is missing (or nothing was found) - try a POSIX shell instead
        let candidates = match detect {
            Detect::Shells => SHELLS_UNIX,
            Detect::Editors => EDITORS_UNIX,
            Detect::TaskManagers => TASK_MANAGERS,
        };
        let script = format!(
            "for c in {}; do command -v \"$c\"; done",
            candidates.join(" ")
        );
        run_detection_command(
            vec!["sh".to_owned(), "-c".to_owned(), script],
            detect,
            "unix",
        );
        return None;
    }
    Some((detect, found))
}

fn parse_windows_paths(stdout: &str) -> Vec<Suggestion> {
    const RUNNABLE: &[&str] = &["exe", "cmd", "bat", "com"];
    let mut suggestions: Vec<Suggestion> = vec![];
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        // plugins run in wasm, where std::path does not understand Windows separators
        let name = line.rsplit(['\\', '/']).next().unwrap_or(line);
        let extension = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        // skip extension-less scripts that sit next to eg. code.cmd
        if !RUNNABLE.contains(&extension.as_str()) {
            continue;
        }
        // these locations are usually not on the PATH, so the bare name would not resolve
        let lowercase_line = line.to_ascii_lowercase();
        let outside_path = EXTRA_WINDOWS_LOCATIONS
            .iter()
            .any(|(dir, _)| lowercase_line.starts_with(&format!("{}\\", dir.to_ascii_lowercase())));
        add_suggestion(&mut suggestions, name, line, outside_path);
    }
    suggestions
}

fn parse_unix_paths(stdout: &str) -> Vec<Suggestion> {
    let mut suggestions: Vec<Suggestion> = vec![];
    for line in stdout.lines().map(str::trim).filter(|l| l.starts_with('/')) {
        let name = line.rsplit('/').next().unwrap_or(line);
        add_suggestion(&mut suggestions, name, line, false);
    }
    suggestions
}

/// Suggests the executable name when it's the first one found on the PATH (so it resolves the
/// same way a shell would), and the full path for any other copies.
fn add_suggestion(suggestions: &mut Vec<Suggestion>, name: &str, path: &str, outside_path: bool) {
    let already_suggested = suggestions
        .iter()
        .any(|s| s.value.eq_ignore_ascii_case(path) || s.detail.eq_ignore_ascii_case(path));
    if already_suggested {
        return;
    }
    let name_taken = suggestions
        .iter()
        .any(|s| s.value.eq_ignore_ascii_case(name));
    if name_taken || outside_path {
        suggestions.push(Suggestion {
            value: path.to_owned(),
            detail: String::new(),
        });
    } else {
        suggestions.push(Suggestion {
            value: name.to_owned(),
            detail: path.to_owned(),
        });
    }
}

/// The most preferred of the detected task managers, as the command to run.
/// The task manager to run for the `task_manager` setting ("auto" or none: the first one found, in
/// the order of `TASK_MANAGERS`), as the command to run.
pub fn pick_task_manager(found: &[Suggestion], preferred: Option<&str>) -> Option<String> {
    let name_of = |suggestion: &Suggestion| {
        let path = if suggestion.detail.is_empty() {
            &suggestion.value
        } else {
            &suggestion.detail
        };
        let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let stem = match file_name.rsplit_once('.') {
            Some((stem, _extension)) => stem,
            None => file_name,
        };
        stem.to_ascii_lowercase()
    };
    let candidates: Vec<&str> = match preferred {
        None | Some("auto") => TASK_MANAGERS.to_vec(),
        // bottom's executable
        Some("bottom") => vec!["btm"],
        Some(preferred) => vec![preferred],
    };
    candidates.into_iter().find_map(|candidate| {
        found
            .iter()
            .find(|suggestion| name_of(suggestion) == *candidate)
            .map(|suggestion| suggestion.value.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preferred_task_manager_is_picked() {
        let found = vec![
            Suggestion {
                value: "top".to_owned(),
                detail: "/usr/bin/top".to_owned(),
            },
            Suggestion {
                value: "htop".to_owned(),
                detail: "/usr/bin/htop".to_owned(),
            },
        ];
        assert_eq!(pick_task_manager(&found, None), Some("htop".to_owned()));
        assert_eq!(
            pick_task_manager(&found, Some("auto")),
            Some("htop".to_owned())
        );
        assert_eq!(
            pick_task_manager(&found, Some("top")),
            Some("top".to_owned())
        );
        assert_eq!(pick_task_manager(&found, Some("btop")), None);
        let windows = parse_windows_paths("C:/tools/btm.exe");
        assert_eq!(
            pick_task_manager(&windows, None),
            Some("btm.exe".to_owned())
        );
        assert_eq!(
            pick_task_manager(&windows, Some("bottom")),
            Some("btm.exe".to_owned())
        );
        assert_eq!(pick_task_manager(&[], None), None);
    }

    #[test]
    fn windows_paths_prefer_names_and_skip_scripts() {
        let stdout = "C:\\Program Files\\PowerShell\\7\\pwsh.exe\r\n\
                      C:\\Windows\\System32\\cmd.exe\r\n\
                      C:\\Users\\me\\AppData\\Local\\Programs\\Microsoft VS Code\\bin\\code\r\n\
                      C:\\Users\\me\\AppData\\Local\\Programs\\Microsoft VS Code\\bin\\code.cmd\r\n\
                      C:\\Windows\\System32\\bash.exe\r\n\
                      C:\\Program Files\\Git\\bin\\bash.exe\r\n\
                      C:\\Program Files\\PowerShell\\7\\pwsh.exe\r\n";
        let values: Vec<String> = parse_windows_paths(stdout)
            .into_iter()
            .map(|s| s.value)
            .collect();
        assert_eq!(
            values,
            vec![
                "pwsh.exe",
                "cmd.exe",
                "code.cmd",
                "bash.exe",
                "C:\\Program Files\\Git\\bin\\bash.exe",
            ]
        );
    }

}
