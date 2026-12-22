//! Zellij Remote (the mobile and Pebble apps): the palette's "Zellij Remote" items run the bridge
//! that is part of Zellij (`zellij --remote <cache folder> <command>`, see the `zellij-remote`
//! crate), and start it when Zellij starts once it is set up. The bridge keeps its configuration
//! in the palette's cache folder (`remote/`), so the palette can tell whether it is.

use std::fs;

const CONFIG_FILE: &str = "/cache/remote/bridge.json";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Registers with the server, pairs a device, starts the bridge.
    Setup,
    Pair,
    Start,
    Stop,
    Status,
}

impl RemoteCommand {
    pub fn name(self) -> &'static str {
        match self {
            RemoteCommand::Setup => "setup",
            RemoteCommand::Pair => "pair",
            RemoteCommand::Start => "start",
            RemoteCommand::Stop => "stop",
            RemoteCommand::Status => "status",
        }
    }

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

#[cfg(test)]
mod tests {
    use super::*;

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
