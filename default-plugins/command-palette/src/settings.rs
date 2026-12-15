use std::collections::BTreeMap;
use std::sync::LazyLock;

use kdl::{KdlDocument, KdlValue};
use zellij_tile::prelude::*;
use zellij_utils::input::options::Options;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Detect {
    Shells,
    Editors,
    TaskManagers,
}

#[derive(Debug)]
pub enum SettingKind {
    Bool,
    Number,
    Choice(&'static [&'static str]),
    Text(Option<Detect>),
    /// Free text, with the value used when the setting is not set offered as a suggestion.
    TextWithDefault(&'static str),
}

#[derive(Debug)]
pub struct Setting {
    pub key: &'static str,
    pub label: &'static str,
    /// What it does (the doc comment of its field in `Options`), shown while a value is typed.
    pub help: &'static str,
    pub kind: SettingKind,
}

const THEMES: &[&str] = &[
    "default",
    "ansi",
    "ao",
    "atelier-sulphurpool",
    "ayu-dark",
    "ayu-light",
    "ayu-mirage",
    "blade-runner",
    "catppuccin-frappe",
    "catppuccin-latte",
    "catppuccin-macchiato",
    "catppuccin-mocha",
    "cyber-noir",
    "dayfox",
    "dracula",
    "everforest-dark",
    "everforest-light",
    "flexoki-dark",
    "gruber-darker",
    "gruvbox-dark",
    "gruvbox-light",
    "iceberg-dark",
    "iceberg-light",
    "kanagawa",
    "lucario",
    "menace",
    "molokai-dark",
    "night-owl",
    "nightfox",
    "nord",
    "one-half-dark",
    "onedark",
    "pencil-light",
    "retro-wave",
    "solarized-dark",
    "solarized-light",
    "terafox",
    "tokyo-night",
    "tokyo-night-dark",
    "tokyo-night-light",
    "tokyo-night-storm",
    "vesper",
];

/// Every option of `Options`, as clap describes it (see `all_settings`), less the `SKIPPED` ones.
/// The ones in `EXTRAS` come first, in its order (the most used); the rest in `Options`' order.
pub static SETTINGS: LazyLock<Vec<Setting>> = LazyLock::new(all_settings);

/// What clap cannot tell about an option: a better label than "Set <its name>", or a better kind
/// (eg. the values of a string that only takes some, or where to look for suggestions). Only
/// options that need one are here: every other option is offered as it is.
struct Extra {
    key: &'static str,
    label: Option<&'static str>,
    kind: Option<SettingKind>,
}

const fn label(key: &'static str, label: &'static str) -> Extra {
    Extra {
        key,
        label: Some(label),
        kind: None,
    }
}

const fn kind(key: &'static str, kind: SettingKind) -> Extra {
    Extra {
        key,
        label: None,
        kind: Some(kind),
    }
}

const fn both(key: &'static str, label: &'static str, kind: SettingKind) -> Extra {
    Extra {
        key,
        label: Some(label),
        kind: Some(kind),
    }
}

use zellij_utils::input::options as opts;

const EXTRAS: &[Extra] = &[
    kind("default_shell", SettingKind::Text(Some(Detect::Shells))),
    both(
        "system_meters",
        "Set system meters list",
        SettingKind::Text(None),
    ),
    kind(
        "system_meters_position",
        SettingKind::Choice(&["bottom", "top"]),
    ),
    kind(
        "system_meters_style",
        SettingKind::Choice(&["bars", "braille", "text"]),
    ),
    kind(
        "system_meters_labels",
        SettingKind::Choice(&["letters", "ascii", "emoji", "none"]),
    ),
    both(
        "ai_usage_agent",
        "Set which AI agent's usage the ai meters show",
        SettingKind::Choice(&["claude", "antigravity"]),
    ),
    both(
        "expand_blinking_tabs",
        "Set what a blinking tab shows (pane title, tab name or off)",
        SettingKind::Choice(opts::EXPAND_BLINKING_TABS_CHOICES),
    ),
    label(
        "agent_panes_group_by_path",
        "Set AI agent panes: group by folder",
    ),
    both(
        "agent_panes_path",
        "Set AI agent panes: full path or folder name",
        SettingKind::Choice(&["last", "full"]),
    ),
    both(
        "system_meters_hide_from",
        "Set which end of the system meters hides first",
        SettingKind::Choice(&["right", "left"]),
    ),
    label("default_cwd", "Set default working directory"),
    kind(
        "scrollback_editor",
        SettingKind::Text(Some(Detect::Editors)),
    ),
    kind("theme", SettingKind::Choice(THEMES)),
    both(
        "theme_dark",
        "Set theme for dark terminals",
        SettingKind::Choice(THEMES),
    ),
    both(
        "theme_light",
        "Set theme for light terminals",
        SettingKind::Choice(THEMES),
    ),
    // (the other modes are not ones to start in)
    kind("default_mode", SettingKind::Choice(&["normal", "locked"])),
    kind(
        "default_layout",
        SettingKind::Choice(&["default", "compact", "classic", "strider"]),
    ),
    kind(
        "pane_frame_style",
        SettingKind::Choice(&["titles", "full", "none"]),
    ),
    label(
        "compact_tabs",
        "Set compact tabs (only the active tab shows its name)",
    ),
    both(
        "task_manager",
        "Set task manager (opened by clicking the system meters)",
        SettingKind::Choice(opts::TASK_MANAGER_CHOICES),
    ),
    both(
        "command_output_pager",
        "Set command output pager (opened by \"Open last command output\")",
        SettingKind::Choice(opts::COMMAND_OUTPUT_PAGER_CHOICES),
    ),
    both(
        "command_output_pager_placement",
        "Set command output pager placement (pane, fullscreen or floating)",
        SettingKind::Choice(opts::COMMAND_OUTPUT_PAGER_PLACEMENTS),
    ),
    label(
        "shell_integration",
        "Set shell integration (appends args to pwsh/powershell to track the cwd)",
    ),
    both(
        "shell_integration_args",
        "Set shell integration args (appended to the pwsh/powershell command line)",
        SettingKind::TextWithDefault(opts::DEFAULT_SHELL_INTEGRATION_ARGS),
    ),
    label(
        "git_tracking",
        "Set git project tracking (records the git projects panes go to)",
    ),
    label(
        "tmux_keybind",
        "Set tmux keybind (Ctrl b switches to tmux mode)",
    ),
    both(
        "lock_indicator",
        "Set lock indicator (shown in the top bar while locked with the bottom bar hidden)",
        SettingKind::Choice(opts::LOCK_INDICATOR_CHOICES),
    ),
    both(
        "ai_notifications",
        "Set AI notifications (system notifications for all Claude sessions or only AI tasks)",
        SettingKind::Choice(opts::AI_NOTIFICATIONS_CHOICES),
    ),
    label(
        "ai_notifications_focused_pane",
        "Set AI notifications for the focused pane (off: none for the pane you are in)",
    ),
    label(
        "sticky_pinned_panes",
        "Set sticky pinned panes (pinned floating panes follow you to every tab)",
    ),
    label(
        "claude_command",
        "Set the Claude command (new tab button menu; \"\" hides it)",
    ),
    label(
        "codex_command",
        "Set the Codex command (new tab button menu; \"\" hides it)",
    ),
    label(
        "opencode_command",
        "Set the OpenCode command (new tab button menu; \"\" hides it)",
    ),
    label(
        "antigravity_command",
        "Set the Antigravity command (new tab button menu; \"\" hides it)",
    ),
    both(
        "windows_console_host",
        "Set console host for new panes (Windows)",
        SettingKind::Choice(&["auto", "openconsole", "conhost", "bundled"]),
    ),
    both(
        "notification_duration",
        "Set notification duration (how long system notifications stay on screen)",
        SettingKind::Choice(opts::NOTIFICATION_DURATION_CHOICES),
    ),
    both(
        "path_detection",
        "Set path detection (find the files and folders in panes, to jump to and open)",
        SettingKind::Choice(opts::PATH_DETECTION_CHOICES),
    ),
    // (upstream's HiddenBars: clap can't tell it is text)
    both(
        "bars_hidden_on_start",
        "Set which bars a new session starts with hidden (none, all, or bar names separated by commas)",
        SettingKind::Text(None),
    ),
    both(
        "tab_attention_style",
        "Set how tabs that need attention show (blink or attention markers)",
        SettingKind::Choice(opts::TAB_ATTENTION_STYLE_CHOICES),
    ),
    both(
        "pane_right_click",
        "Set what right clicking a pane does (copy/paste, path menu, context menu)",
        SettingKind::Choice(opts::PANE_RIGHT_CLICK_CHOICES),
    ),
    both(
        "path_editor",
        "Set the editor that opens detected files",
        SettingKind::Choice(opts::PATH_EDITOR_CHOICES),
    ),
    label("simplified_ui", "Set simplified UI (no arrow fonts)"),
    label("copy_clipboard", "Set clipboard"),
    label("on_force_close", "Set action on force close"),
    label(
        "session_serialization",
        "Set session serialization (resurrection)",
    ),
    label("osc8_hyperlinks", "Set OSC 8 hyperlinks"),
    label(
        "osc133_command_selection",
        "Set OSC 133 command selection (triple click selects a command and its output)",
    ),
];

/// Options the palette does not offer, and why.
const SKIPPED: &[(&str, &str)] = &[
    ("session_name", "only means something when Zellij starts"),
    (
        "attach_to_session",
        "only means something when Zellij starts",
    ),
    (
        "dangerously_enable_paste_buffer_read",
        "lets programs in panes read the clipboard: only on purpose, in the config file",
    ),
    (
        "post_command_discovery_hook",
        "runs a command: only on purpose, in the config file",
    ),
    ("client_async_worker_tasks", "an internal tuning knob"),
    (
        "web_server_ip",
        "an IP address, which the palette cannot edit",
    ),
    (
        "web_server_cert",
        "security: only on purpose, in the config file",
    ),
    (
        "web_server_key",
        "security: only on purpose, in the config file",
    ),
    (
        "enforce_https_for_localhost",
        "security: only on purpose, in the config file",
    ),
];

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// The options clap knows `Options` to have (each with its value parser and doc comment).
fn option_args() -> Vec<clap::Arg> {
    use clap::Args;
    Options::augment_args(clap::Command::new("options"))
        .get_arguments()
        .cloned()
        .collect()
}

/// What kind of value clap says `arg` takes, if the palette can edit it.
fn kind_of(arg: &clap::Arg) -> Option<SettingKind> {
    use std::any::TypeId;
    let parser = arg.get_value_parser();
    if let Some(values) = parser.possible_values() {
        let values: Vec<&'static str> = values
            .filter(|v| !v.is_hide_set())
            .map(|v| leak(v.get_name().to_owned()))
            .collect();
        return Some(if values == ["true", "false"] {
            SettingKind::Bool
        } else {
            SettingKind::Choice(Box::leak(values.into_boxed_slice()))
        });
    }
    let type_id = parser.type_id();
    let is = |id: TypeId| type_id == id;
    if is(TypeId::of::<String>()) || is(TypeId::of::<std::path::PathBuf>()) {
        Some(SettingKind::Text(None))
    } else if [
        TypeId::of::<u8>(),
        TypeId::of::<u16>(),
        TypeId::of::<u32>(),
        TypeId::of::<u64>(),
        TypeId::of::<usize>(),
        TypeId::of::<i32>(),
        TypeId::of::<i64>(),
    ]
    .into_iter()
    .any(is)
    {
        Some(SettingKind::Number)
    } else {
        None
    }
}

/// "Set <the option's name in words>".
fn default_label(key: &str) -> String {
    format!("Set {}", key.replace('_', " "))
}

fn setting_of(arg: &clap::Arg, extra: Option<&Extra>) -> Option<Setting> {
    let key = leak(arg.get_id().as_str().to_owned());
    let kind = match extra.and_then(|e| e.kind.as_ref()) {
        Some(kind) => copy_kind(kind),
        None => kind_of(arg)?,
    };
    let label = match extra.and_then(|e| e.label) {
        Some(label) => label,
        None => leak(default_label(key)),
    };
    let help = leak(
        arg.get_help()
            .map(|help| help.to_string())
            .unwrap_or_default(),
    );
    Some(Setting {
        key,
        label,
        help,
        kind,
    })
}

fn copy_kind(kind: &SettingKind) -> SettingKind {
    match kind {
        SettingKind::Bool => SettingKind::Bool,
        SettingKind::Number => SettingKind::Number,
        SettingKind::Choice(values) => SettingKind::Choice(values),
        SettingKind::Text(detect) => SettingKind::Text(*detect),
        SettingKind::TextWithDefault(default) => SettingKind::TextWithDefault(default),
    }
}

fn all_settings() -> Vec<Setting> {
    let args = option_args();
    let arg = |key: &str| args.iter().find(|a| a.get_id().as_str() == key);
    let mut settings: Vec<Setting> = EXTRAS
        .iter()
        .filter_map(|extra| setting_of(arg(extra.key)?, Some(extra)))
        .collect();
    for arg in &args {
        let key = arg.get_id().as_str();
        let listed = EXTRAS.iter().any(|e| e.key == key);
        let skipped = SKIPPED.iter().any(|(k, _)| *k == key);
        if !listed && !skipped {
            settings.extend(setting_of(arg, None));
        }
    }
    settings
}

/// A value offered for a setting, eg. a detected shell. `value` is what gets written to the
/// config, `detail` is extra context shown next to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub value: String,
    pub detail: String,
}

impl Setting {
    pub fn suggestions(&self, detected: &BTreeMap<Detect, Vec<Suggestion>>) -> Vec<Suggestion> {
        let plain = |values: &[&str]| {
            values
                .iter()
                .map(|v| Suggestion {
                    value: v.to_string(),
                    detail: String::new(),
                })
                .collect()
        };
        match &self.kind {
            SettingKind::Bool => plain(&["true", "false"]),
            SettingKind::Choice(choices) => choices
                .iter()
                .map(|v| Suggestion {
                    value: v.to_string(),
                    detail: choice_detail(self.key, v).unwrap_or_default().to_owned(),
                })
                .collect(),
            SettingKind::Text(Some(detect)) => detected.get(detect).cloned().unwrap_or_default(),
            SettingKind::TextWithDefault(default) => vec![Suggestion {
                value: default.to_string(),
                detail: "default".to_owned(),
            }],
            SettingKind::Text(None) | SettingKind::Number => vec![],
        }
    }
    /// Whether values that are not one of the suggestions are allowed.
    pub fn accepts_free_text(&self) -> bool {
        matches!(
            self.kind,
            SettingKind::Text(_) | SettingKind::TextWithDefault(_) | SettingKind::Number
        )
    }
    /// Renders `key value` as a config snippet, verifying that Zellij will accept it.
    pub fn to_config(&self, value: &str) -> Result<String, String> {
        let value = value.trim();
        // an empty list of meters turns them off
        if value.is_empty() && self.key != "system_meters" {
            return Err("value cannot be empty".to_owned());
        }
        let kdl_value = match self.kind {
            SettingKind::Bool => match value {
                "true" => KdlValue::Bool(true).to_string(),
                "false" => KdlValue::Bool(false).to_string(),
                _ => return Err(format!("'{}' must be true or false", self.key)),
            },
            SettingKind::Number => value
                .parse::<i64>()
                .map(|n| KdlValue::Base10(n).to_string())
                .map_err(|_| format!("'{}' must be a number", self.key))?,
            SettingKind::Choice(_) | SettingKind::Text(_) | SettingKind::TextWithDefault(_) => {
                kdl_string(value)
            },
        };
        let config = format!("{} {}", self.key, kdl_value);
        let document: KdlDocument = config.parse().map_err(|e| format!("{}", e))?;
        Options::from_kdl(&document).map_err(|e| format!("{}", e))?;
        Ok(config)
    }
}

/// What a value of a `SettingKind::Choice` setting means, when its name does not say.
pub fn choice_detail(key: &str, value: &str) -> Option<&'static str> {
    match (key, value) {
        ("ai_notifications", "all") => Some("All AI tasks"),
        ("ai_notifications", "tasks") => Some("Scheduled AI tasks (created using New AI task)"),
        ("windows_console_host", "auto") => Some("bundled, then openconsole, then conhost"),
        ("windows_console_host", "openconsole") => {
            Some("Windows Terminal's, passes queries like Sixel detection through")
        },
        ("windows_console_host", "conhost") => Some("built into Windows"),
        ("windows_console_host", "bundled") => Some("needs a bundled_conpty build"),
        _ => None,
    }
}

/// `value` as a KDL string: a raw one (`r#"..."#`) when it has line breaks, so that it reads in
/// the config file as it was written.
fn kdl_string(value: &str) -> String {
    if !value.contains('\n') {
        return KdlValue::String(value.to_owned()).to_string();
    }
    let mut hashes = "#".to_owned();
    while value.contains(&format!("\"{}", hashes)) {
        hashes.push('#');
    }
    format!("r{}\"{}\"{}", hashes, value, hashes)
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
    fn shell_integration_args_survive_the_config_file() {
        let setting = SETTINGS
            .iter()
            .find(|s| s.key == "shell_integration_args")
            .unwrap();
        let default = zellij_utils::input::options::DEFAULT_SHELL_INTEGRATION_ARGS;
        assert_eq!(setting.suggestions(&BTreeMap::new())[0].value, default);
        let config = setting.to_config(default).unwrap();
        // readable in the config file, line breaks and all
        assert!(config.starts_with("shell_integration_args r#\"-NoExit -Command \"\nif"));
        let document: KdlDocument = config.parse().unwrap();
        let options = Options::from_kdl(&document).unwrap();
        assert_eq!(
            options.shell_integration_args.as_deref(),
            Some(default.trim())
        );
    }

    #[test]
    fn only_multi_line_strings_are_raw() {
        assert_eq!(kdl_string("less -R"), "\"less -R\"");
        assert_eq!(kdl_string("C:\\x"), "\"C:\\\\x\"");
        assert_eq!(kdl_string("a\n\"# b"), "r##\"a\n\"# b\"##");
        for value in ["a\nb", "C:\\x", "x\n\"# y \"## z"] {
            let config = format!("copy_command {}", kdl_string(value));
            let document: KdlDocument = config.parse().unwrap();
            let options = Options::from_kdl(&document).unwrap();
            assert_eq!(options.copy_command.as_deref(), Some(value));
        }
    }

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

    #[test]
    fn config_values_are_validated_and_escaped() {
        let shell = SETTINGS.iter().find(|s| s.key == "default_shell").unwrap();
        assert_eq!(
            shell.to_config("C:\\Program Files\\Git\\bin\\bash.exe"),
            Ok("default_shell \"C:\\\\Program Files\\\\Git\\\\bin\\\\bash.exe\"".to_owned())
        );
        let frames = SETTINGS.iter().find(|s| s.key == "pane_frames").unwrap();
        assert_eq!(frames.to_config("true"), Ok("pane_frames true".to_owned()));
        assert!(frames.to_config("yes").is_err());
        let mode = SETTINGS.iter().find(|s| s.key == "default_mode").unwrap();
        assert!(mode.to_config("bogus").is_err());
        let top_bar = SETTINGS.iter().find(|s| s.key == "top_bar_style").unwrap();
        assert_eq!(
            top_bar.to_config("simplified"),
            Ok("top_bar_style \"simplified\"".to_owned())
        );
        assert!(top_bar.to_config("bogus").is_err());
        let bottom_bar = SETTINGS
            .iter()
            .find(|s| s.key == "bottom_bar_style")
            .unwrap();
        assert_eq!(
            bottom_bar.to_config("hidden"),
            Ok("bottom_bar_style \"hidden\"".to_owned())
        );
        let compact_tabs = SETTINGS.iter().find(|s| s.key == "compact_tabs").unwrap();
        assert_eq!(
            compact_tabs.to_config("true"),
            Ok("compact_tabs true".to_owned())
        );
    }

    #[test]
    fn every_option_is_offered_or_skipped() {
        for arg in option_args() {
            let key = arg.get_id().as_str();
            let offered = SETTINGS.iter().any(|s| s.key == key);
            let skipped = SKIPPED.iter().any(|(k, _)| *k == key);
            assert!(
                offered != skipped,
                "{}: offered {}, skipped {} (a new option of a type the palette cannot edit \
                 goes in SKIPPED, or gets a kind in EXTRAS)",
                key,
                offered,
                skipped
            );
        }
    }

    #[test]
    fn extras_and_skipped_name_real_options() {
        let args = option_args();
        let keys: Vec<&str> = EXTRAS
            .iter()
            .map(|e| e.key)
            .chain(SKIPPED.iter().map(|(k, _)| *k))
            .collect();
        for key in keys {
            assert!(
                args.iter().any(|a| a.get_id().as_str() == key),
                "{} is not an option (renamed?)",
                key
            );
        }
    }

    #[test]
    fn every_setting_takes_a_value_zellij_accepts() {
        for setting in SETTINGS.iter() {
            let value = match &setting.kind {
                SettingKind::Bool => "true",
                SettingKind::Number => "1",
                SettingKind::Choice(values) => values[0],
                // (a list of meters)
                SettingKind::Text(_) if setting.key == "system_meters" => "cpu",
                SettingKind::Text(_) => "x",
                SettingKind::TextWithDefault(default) => default,
            };
            if let Err(e) = setting.to_config(value) {
                panic!("{} {}: {}", setting.key, value, e);
            }
        }
    }

    #[test]
    fn options_clap_knows_get_their_kind() {
        let kind = |key: &str| &SETTINGS.iter().find(|s| s.key == key).unwrap().kind;
        assert!(matches!(kind("mouse_hover_tips"), SettingKind::Bool));
        assert!(matches!(
            kind("serialization_interval"),
            SettingKind::Number
        ));
        assert!(matches!(kind("word_separators"), SettingKind::Text(None)));
        assert!(matches!(
            kind("nested_session_handling"),
            SettingKind::Choice(&["ask", "fullscreen", "descend", "never"])
        ));
        let tips = SETTINGS
            .iter()
            .find(|s| s.key == "mouse_hover_tips")
            .unwrap();
        assert_eq!(tips.label, "Set mouse hover tips");
        assert!(tips.help.starts_with("Whether to show mouse hover"));
    }
}
