//! Zellij Remote (the mobile and Pebble apps): the palette's "Zellij Remote" items run the bridge
//! that is part of Zellij (`zellij --remote <cache folder> <command>`, see the `zellij-remote`
//! crate), and start it when Zellij starts once it is set up. The bridge keeps its configuration
//! in the palette's cache folder (`remote/`), so the palette can tell whether it is.

use std::collections::BTreeMap;
use std::fs;

use zellij_tile::prelude::{run_command, OWNED_BY_SESSION_CONTEXT_KEY};

use crate::tasks::HostCacheDir;

const CONFIG_FILE: &str = "/cache/remote/bridge.json";
const CONTEXT_KEY: &str = "command_palette_remote";
const THEN_KEY: &str = "command_palette_remote_then";
/// Set on a start or stop the user asked for: once it is done, the status opens in a pane.
const SHOW_STATUS_KEY: &str = "command_palette_remote_show_status";
/// The status the Zellij Remote panel reads (`status --json`), see `read_status`.
const PANEL_STATUS_KEY: &str = "command_palette_remote_panel_status";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Registers with the server, pairs a device, starts the bridge.
    Setup,
    Pair,
    Start,
    /// The bridge itself (see `start_owned_bridge`).
    Run,
    Stop,
    Status,
    /// Whether the `zellij` on the PATH (which the palette runs) has Zellij Remote: asked before
    /// a command opens a pane, which would otherwise close before its error could be read.
    Check,
}

impl RemoteCommand {
    pub fn name(self) -> &'static str {
        match self {
            RemoteCommand::Setup => "setup",
            RemoteCommand::Pair => "pair",
            RemoteCommand::Start => "start",
            RemoteCommand::Run => "run",
            RemoteCommand::Stop => "stop",
            RemoteCommand::Status => "status",
            RemoteCommand::Check => "check",
        }
    }

    /// Whether it talks with the user (in a pane), rather than running in the background.
    pub fn is_interactive(self) -> bool {
        matches!(
            self,
            RemoteCommand::Setup | RemoteCommand::Pair | RemoteCommand::Status
        )
    }
}

/// The arguments of `zellij` that run a command.
pub fn args(cache_dir: &HostCacheDir, command: RemoteCommand) -> Vec<String> {
    let mut args = vec![
        "--remote".to_owned(),
        // (without a trailing separator, which would escape a closing quote on Windows)
        cache_dir.path.trim_end_matches(['/', '\\']).to_owned(),
        command.name().to_owned(),
    ];
    // the palette starts the bridge, owned by the session, rather than the pane (see
    // `start_owned_bridge`)
    if matches!(command, RemoteCommand::Setup | RemoteCommand::Pair) {
        args.push("--no-bridge".to_owned());
    }
    args
}

/// An option of the bridge in `remote/bridge.json` that the palette toggles (or, for one with
/// more than two values, moves to the next one).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteSetting {
    /// The palette starts the bridge when Zellij starts.
    Autostart,
    /// The bridge keeps running once the session that started it exits.
    KeepRunning,
    /// Devices may type into panes, open tabs and message agents.
    AllowPaneInput,
    /// Devices may add, change, delete and run tasks.
    AllowTaskChanges,
    /// Tell about Claude sessions that are not AI tasks too.
    NotifySessions,
    /// What pushes say: `full`, `generic` or `off`.
    PushContent,
    /// Devices may forward this computer's ports.
    AllowForwarding,
    /// Forwarded ports may be on other machines, not only on `localhost`.
    ForwardAnyHost,
    /// Devices may open the files a pane shows.
    AllowFiles,
}

/// The values of `push_content`, in the order the palette goes through them.
const PUSH_CONTENT: &[&str] = &["full", "generic", "off"];

impl RemoteSetting {
    pub const ALL: &'static [RemoteSetting] = &[
        RemoteSetting::Autostart,
        RemoteSetting::KeepRunning,
        RemoteSetting::AllowPaneInput,
        RemoteSetting::AllowTaskChanges,
        RemoteSetting::NotifySessions,
        RemoteSetting::PushContent,
        RemoteSetting::AllowForwarding,
        RemoteSetting::ForwardAnyHost,
        RemoteSetting::AllowFiles,
    ];

    /// The palette item.
    pub fn name(self) -> &'static str {
        match self {
            RemoteSetting::Autostart => "Zellij Remote: Start the bridge with Zellij",
            RemoteSetting::KeepRunning => {
                "Zellij Remote: Keep the bridge running after its session exits"
            },
            RemoteSetting::AllowPaneInput => {
                "Zellij Remote: Let devices type into panes and message agents"
            },
            RemoteSetting::AllowTaskChanges => {
                "Zellij Remote: Let devices add, change and run tasks"
            },
            RemoteSetting::NotifySessions => {
                "Zellij Remote: Notify about Claude sessions that are not tasks"
            },
            RemoteSetting::PushContent => "Zellij Remote: What push notifications say",
            RemoteSetting::AllowForwarding => {
                "Zellij Remote: Let devices forward this computer's ports"
            },
            RemoteSetting::ForwardAnyHost => {
                "Zellij Remote: Let forwarded ports reach other machines (not only localhost)"
            },
            RemoteSetting::AllowFiles => "Zellij Remote: Let devices open files that panes show",
        }
    }

    fn key(self) -> &'static str {
        match self {
            RemoteSetting::Autostart => "autostart",
            RemoteSetting::KeepRunning => "keep_running",
            RemoteSetting::AllowPaneInput => "allow_pane_input",
            RemoteSetting::AllowTaskChanges => "allow_task_changes",
            RemoteSetting::NotifySessions => "notify_sessions",
            RemoteSetting::PushContent => "push_content",
            RemoteSetting::AllowForwarding => "allow_forwarding",
            RemoteSetting::ForwardAnyHost => "forward_any_host",
            RemoteSetting::AllowFiles => "allow_files",
        }
    }

    /// The other values than on and off, if it has some.
    fn choices(self) -> Option<&'static [&'static str]> {
        match self {
            RemoteSetting::PushContent => Some(PUSH_CONTENT),
            _ => None,
        }
    }

    // (as in the bridge's `Config`)
    fn default(self) -> serde_json::Value {
        match self {
            RemoteSetting::Autostart
            | RemoteSetting::KeepRunning
            | RemoteSetting::ForwardAnyHost => false.into(),
            RemoteSetting::AllowPaneInput
            | RemoteSetting::AllowTaskChanges
            | RemoteSetting::NotifySessions
            | RemoteSetting::AllowForwarding
            | RemoteSetting::AllowFiles => true.into(),
            RemoteSetting::PushContent => "full".into(),
        }
    }

    /// Whether a running bridge sees a change only once restarted (it reads these when it
    /// starts; the palette reads `autostart`, and the bridge `keep_running` when its session
    /// exits).
    pub fn needs_restart(self) -> bool {
        !matches!(self, RemoteSetting::Autostart | RemoteSetting::KeepRunning)
    }

    /// Its value in `config`, as the palette shows it (`on`, `off`, or one of its choices).
    fn shown(self, config: &serde_json::Value) -> String {
        let value = config.get(self.key()).cloned().unwrap_or(self.default());
        match (self.choices(), value) {
            (Some(choices), serde_json::Value::String(s)) if choices.contains(&s.as_str()) => s,
            (Some(_), _) => self.default().as_str().unwrap_or_default().to_owned(),
            (None, serde_json::Value::Bool(true)) => "on".to_owned(),
            (None, serde_json::Value::Bool(false)) => "off".to_owned(),
            (None, _) => {
                if self.default() == true {
                    "on".to_owned()
                } else {
                    "off".to_owned()
                }
            },
        }
    }
}

fn read_config() -> Option<serde_json::Value> {
    let text = fs::read_to_string(CONFIG_FILE).ok()?;
    serde_json::from_str(&text).ok()
}

/// Whether the bridge is set up (registered with the server).
pub fn is_set_up() -> bool {
    read_config().is_some()
}

/// The value of `setting` as the palette shows it (`on`, `off`, or one of its choices), if the
/// bridge is set up.
pub fn setting(setting: RemoteSetting) -> Option<String> {
    Some(setting.shown(&read_config()?))
}

/// Turns `setting` on or off, or to its next choice (the rest of the configuration stays as it
/// is); returns its new value, as `setting` gives it.
pub fn toggle_setting(setting: RemoteSetting) -> Result<String, String> {
    let Some(mut config) = read_config() else {
        return Err("Zellij Remote is not set up yet".to_owned());
    };
    let now = setting.shown(&config);
    let next: serde_json::Value = match setting.choices() {
        Some(choices) => {
            let at = choices.iter().position(|c| *c == now).unwrap_or(0);
            choices[(at + 1) % choices.len()].into()
        },
        None => (now != "on").into(),
    };
    config[setting.key()] = next;
    let text = serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?;
    fs::write(CONFIG_FILE, text).map_err(|e| format!("could not save the setting: {}", e))?;
    Ok(setting.shown(&config))
}

/// Whether the bridge is set up, and to be started with Zellij.
pub fn autostart() -> bool {
    setting(RemoteSetting::Autostart).map_or(false, |value| value == "on")
}

/// Runs a background command (start, stop); the result should be passed to `handle_result`.
/// `session` is this one: it starts the bridge, which then belongs to it (see
/// `start_owned_bridge`).
pub fn run_in_background(cache_dir: &HostCacheDir, command: RemoteCommand, session: Option<&str>) {
    run_quietly_or_not(cache_dir, command, session, false);
}

/// As `run_in_background`, for a start or stop the user asked for: then the status opens in a
/// pane (see `shows_status`), whatever came of it.
pub fn run_then_show_status(
    cache_dir: &HostCacheDir,
    command: RemoteCommand,
    session: Option<&str>,
) {
    run_quietly_or_not(cache_dir, command, session, true);
}

fn run_quietly_or_not(
    cache_dir: &HostCacheDir,
    command: RemoteCommand,
    session: Option<&str>,
    show_status: bool,
) {
    if command == RemoteCommand::Start {
        start_owned_bridge(cache_dir, session, show_status);
        return;
    }
    let mut context = BTreeMap::new();
    if show_status {
        context.insert(SHOW_STATUS_KEY.to_owned(), "1".to_owned());
    }
    run_args(command, args(cache_dir, command), None, context);
}

/// Whether the status should open now that this result is in.
pub fn shows_status(context: &BTreeMap<String, String>) -> bool {
    context.contains_key(CONTEXT_KEY) && context.contains_key(SHOW_STATUS_KEY)
}

/// Starts the bridge, owned by this session (`zellij --remote <cache folder> run --owned`): it
/// runs until the session ends, which tells it to stop - unless `keep_running` is on. Only one
/// session's bridge runs; started from another session, it says which one owns it.
fn start_owned_bridge(cache_dir: &HostCacheDir, session: Option<&str>, show_status: bool) {
    let mut args = args(cache_dir, RemoteCommand::Run);
    args.push("--owned".to_owned());
    if let Some(session) = session {
        args.push("--session".to_owned());
        args.push(session.to_owned());
    }
    let mut context = BTreeMap::new();
    context.insert(
        CONTEXT_KEY.to_owned(),
        RemoteCommand::Start.name().to_owned(),
    );
    context.insert(
        OWNED_BY_SESSION_CONTEXT_KEY.to_owned(),
        "remote-bridge".to_owned(),
    );
    if show_status {
        context.insert(SHOW_STATUS_KEY.to_owned(), "1".to_owned());
    }
    let mut full = vec!["zellij".to_owned()];
    full.extend(args);
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    run_command(&full, context);
}

/// Reads the bridge's status for the Zellij Remote panel (`status --json`); the result should be
/// passed to `handle_status_result`.
pub fn read_status(cache_dir: &HostCacheDir) {
    let mut full = vec!["zellij".to_owned()];
    full.extend(args(cache_dir, RemoteCommand::Status));
    full.push("--json".to_owned());
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    let mut context = BTreeMap::new();
    context.insert(PANEL_STATUS_KEY.to_owned(), "1".to_owned());
    run_command(&full, context);
}

/// The status `read_status` read (or why it could not), if this result is its.
pub fn handle_status_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Result<serde_json::Value, String>> {
    context.get(PANEL_STATUS_KEY)?;
    if exit_code != Some(0) {
        let error = String::from_utf8_lossy(stderr).trim().to_owned();
        let error = error.strip_prefix("Error: ").unwrap_or(&error).to_owned();
        return Some(Err(if error.contains("'--remote'") || error.contains("'--json'") {
            "the zellij on your PATH is an older build, install this one (scripts\\install.ps1)".to_owned()
        } else if error.is_empty() {
            "zellij could not be run".to_owned()
        } else {
            error
        }));
    }
    Some(serde_json::from_slice(stdout).map_err(|e| format!("unreadable status: {}", e)))
}

/// Disconnects (`disconnect`) or unpairs (`revoke`) a device, in the background; the result
/// comes to `handle_result` as a `Done` with what the bridge said.
pub fn run_on_device(cache_dir: &HostCacheDir, command: &str, device: &str) {
    let mut full = vec!["zellij".to_owned()];
    full.extend(args(cache_dir, RemoteCommand::Stop).into_iter().take(2));
    full.push(command.to_owned());
    full.push(device.to_owned());
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), command.to_owned());
    run_command(&full, context);
}

/// The command a result is of (`start`, `stop`, `disconnect`...), if it is one of these.
pub fn command_of(context: &BTreeMap<String, String>) -> Option<&str> {
    context.get(CONTEXT_KEY).map(String::as_str)
}

/// Checks that the `zellij` on the PATH has Zellij Remote; `handle_result` then says to open
/// `then` in a pane.
pub fn check_then(cache_dir: &HostCacheDir, then: RemoteCommand) {
    run(cache_dir, RemoteCommand::Check, Some(then));
}

fn run(cache_dir: &HostCacheDir, command: RemoteCommand, then: Option<RemoteCommand>) {
    run_args(command, args(cache_dir, command), then, BTreeMap::new());
}

fn run_args(
    command: RemoteCommand,
    args: Vec<String>,
    then: Option<RemoteCommand>,
    mut context: BTreeMap<String, String>,
) {
    context.insert(CONTEXT_KEY.to_owned(), command.name().to_owned());
    if let Some(then) = then {
        context.insert(THEN_KEY.to_owned(), then.name().to_owned());
    }
    let mut full = vec!["zellij".to_owned()];
    full.extend(args);
    let full: Vec<&str> = full.iter().map(String::as_str).collect();
    run_command(&full, context);
}

/// What a background command came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It worked: what it said.
    Done(String),
    /// The check passed: open this command in a pane.
    Open(RemoteCommand),
    Failed(String),
}

fn command_named(name: &str) -> Option<RemoteCommand> {
    [
        RemoteCommand::Setup,
        RemoteCommand::Pair,
        RemoteCommand::Start,
        RemoteCommand::Stop,
        RemoteCommand::Status,
    ]
    .into_iter()
    .find(|command| command.name() == name)
}

/// What a background command came to, if this result is one's.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Outcome> {
    context.get(CONTEXT_KEY)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if exit_code != Some(0) {
        let error = text(stderr);
        // the zellij on the PATH is a build from before Zellij Remote
        if error.contains("'--remote'") {
            return Some(Outcome::Failed(
                "the zellij on your PATH is an older build without Zellij Remote, install this one \
                 (scripts\\install.ps1)"
                    .to_owned(),
            ));
        }
        let error = error.strip_prefix("Error: ").unwrap_or(&error).to_owned();
        return Some(Outcome::Failed(if error.is_empty() {
            "zellij could not be run".to_owned()
        } else {
            error
        }));
    }
    Some(
        match context.get(THEN_KEY).and_then(|name| command_named(name)) {
            Some(then) => Outcome::Open(then),
            None => Outcome::Done(text(stdout)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_run_the_bridge_in_the_cache_folder() {
        let cache_dir = HostCacheDir {
            path: "C:\\Users\\me\\cache\\".to_owned(),
            windows: true,
        };
        assert_eq!(
            args(&cache_dir, RemoteCommand::Stop),
            ["--remote", "C:\\Users\\me\\cache", "stop"]
        );
        // (the palette starts the bridge, owned by its session)
        assert_eq!(
            args(&cache_dir, RemoteCommand::Pair),
            ["--remote", "C:\\Users\\me\\cache", "pair", "--no-bridge"]
        );
        assert!(RemoteCommand::Setup.is_interactive());
        assert!(!RemoteCommand::Start.is_interactive());
        let mut context = BTreeMap::new();
        context.insert(CONTEXT_KEY.to_owned(), "start".to_owned());
        assert_eq!(
            handle_result(Some(1), b"", b"Error: not set up\n", &context),
            Some(Outcome::Failed("not set up".to_owned()))
        );
        assert_eq!(
            handle_result(Some(0), b"Started.", b"", &context),
            Some(Outcome::Done("Started.".to_owned()))
        );
        assert_eq!(handle_result(Some(0), b"ok", b"", &BTreeMap::new()), None);
        // the status opens after a start or stop the user asked for, not after the autostart
        assert!(!shows_status(&context));
        let mut asked = context.clone();
        asked.insert(SHOW_STATUS_KEY.to_owned(), "1".to_owned());
        assert!(shows_status(&asked));
        // a pane opens once the check passed; an old zellij is said plainly
        context.insert(CONTEXT_KEY.to_owned(), "check".to_owned());
        context.insert(THEN_KEY.to_owned(), "pair".to_owned());
        assert_eq!(
            handle_result(Some(0), b"zellij-remote 0.1.0", b"", &context),
            Some(Outcome::Open(RemoteCommand::Pair))
        );
        let old = handle_result(
            Some(2),
            b"",
            b"error: unexpected argument '--remote' found",
            &context,
        );
        assert!(matches!(old, Some(Outcome::Failed(message)) if message.contains("older build")));
    }

    #[test]
    fn the_panel_reads_the_status_as_json() {
        let mut context = BTreeMap::new();
        assert_eq!(handle_status_result(Some(0), b"{}", b"", &context), None);
        context.insert(PANEL_STATUS_KEY.to_owned(), "1".to_owned());
        assert_eq!(
            handle_status_result(Some(0), br#"{"set_up": false}"#, b"", &context),
            Some(Ok(serde_json::json!({"set_up": false})))
        );
        let old = handle_status_result(Some(2), b"", b"error: unexpected argument '--json' found", &context);
        assert!(matches!(old, Some(Err(message)) if message.contains("older build")));
        // (not taken for another command's result)
        assert_eq!(handle_result(Some(0), b"{}", b"", &context), None);
    }

    #[test]
    fn settings_show_their_defaults_when_missing() {
        let config = serde_json::json!({});
        assert_eq!(RemoteSetting::Autostart.shown(&config), "off");
        assert_eq!(RemoteSetting::AllowForwarding.shown(&config), "on");
        assert_eq!(RemoteSetting::ForwardAnyHost.shown(&config), "off");
        assert_eq!(RemoteSetting::PushContent.shown(&config), "full");
    }

    #[test]
    fn settings_show_what_the_file_says() {
        let config = serde_json::json!({"forward_any_host": true, "allow_files": false, "push_content": "generic"});
        assert_eq!(RemoteSetting::ForwardAnyHost.shown(&config), "on");
        assert_eq!(RemoteSetting::AllowFiles.shown(&config), "off");
        assert_eq!(RemoteSetting::PushContent.shown(&config), "generic");
        // (an unknown value shows as the default)
        assert_eq!(
            RemoteSetting::PushContent.shown(&serde_json::json!({"push_content": "x"})),
            "full"
        );
    }

    #[test]
    fn every_setting_is_listed_once() {
        let mut keys: Vec<_> = RemoteSetting::ALL.iter().map(|s| s.key()).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), RemoteSetting::ALL.len());
    }
}
