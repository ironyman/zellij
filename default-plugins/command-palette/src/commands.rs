use std::collections::BTreeMap;

use kdl::KdlDocument;
use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::{
    pipe_message_to_plugin, FloatingPaneCoordinates, MessageToPlugin, SystemMeter,
};
use zellij_utils::input::options::Options;

use crate::pickers::Picker;
use crate::remote::{RemoteCommand, RemoteSetting};
use crate::settings::SETTINGS;

#[derive(Debug)]
pub enum CommandKind {
    Actions(Vec<Action>),
    ShowKeybindings,
    // index into `settings::SETTINGS`
    EditSetting(usize),
    ChangePaletteHotkey,
    ToggleMeter(SystemMeter),
    ConfigureMeters,
    RenameSession,
    LaunchTaskManager,
    // yazi in the working directory of the focused pane
    OpenYazi,
    // lazygit in the working directory of the focused pane
    OpenLazygit,
    // the file manager (Strider) in the working directory of the focused pane
    OpenFiles,
    // the CPU or Memory page (a task manager) of the pages' plugin: its message
    ShowMonitor(&'static str),
    // a page listing tabs, panes, sessions...
    Pick(Picker),
    // the form that creates an AI task
    NewTask,
    // the AI tasks as cards: to do, running, review
    TaskBoard,
    ShowClaudeUsage,
    // the bridge to the Zellij Remote apps, see `remote`
    Remote(RemoteCommand),
    RemoteSetting(RemoteSetting),
    // switches a setting between its two values, see `TOGGLED_SETTINGS`
    ToggleSetting(&'static str),
    // how long each step of starting this session took (`zellij --startup-profile`)
    ShowStartupProfile,
    // switches to one of the built-in keybinding presets (its name in the config), and saves it
    KeybindPreset(&'static str),
}

/// The built-in keybinding presets: the palette's command, and the preset's name in the config.
pub const KEYBIND_PRESETS: &[(&str, &str)] = &[
    (
        "Use the Default keybinding preset (Ctrl p, Ctrl t... reach the modes)",
        "default",
    ),
    (
        "Use the Unlock first keybinding preset (Ctrl g, then p, t...)",
        "unlock-first",
    ),
];

impl CommandKind {
    /// The message to the palette that does the same, for commands that are bound to keys that
    /// way.
    pub fn message(&self) -> Option<&'static str> {
        match self {
            CommandKind::NewTask => Some(NEW_TASK_MESSAGE),
            CommandKind::TaskBoard => Some(TASK_BOARD_MESSAGE),
            CommandKind::ShowClaudeUsage => Some(SHOW_CLAUDE_USAGE_MESSAGE),
            CommandKind::OpenYazi => Some(OPEN_YAZI_MESSAGE),
            CommandKind::OpenLazygit => Some(OPEN_LAZYGIT_MESSAGE),
            CommandKind::OpenFiles => Some(OPEN_FILES_MESSAGE),
            CommandKind::ShowMonitor(message) => Some(message),
            CommandKind::ToggleSetting(key) => TOGGLED_SETTINGS
                .iter()
                .find(|(_, _, k)| k == key)
                .map(|(_, message, _)| *message),
            _ => None,
        }
    }
    /// What a keybinding runs to trigger the command, for commands that can be bound to keys.
    pub fn key_actions(&self) -> Option<Vec<Action>> {
        match self {
            CommandKind::Actions(actions) => Some(actions.clone()),
            CommandKind::ChangePaletteHotkey => Some(open_palette_actions()),
            CommandKind::Pick(picker) => Some(picker_actions(*picker)),
            _ => self.message().map(message_actions),
        }
    }
}

pub const PALETTE_URL: &str = "zellij:command-palette";
/// The file manager.
pub const FILES_URL: &str = "zellij:strider";
/// The plugin of the pages that stay open (Agent status, Inbox, Git changes, AI tasks, Agent
/// search, Git projects, Zellij Remote): one of its own, so that what they do (often, and in the
/// background) never keeps the palette from opening.
pub const PAGES_URL: &str = "zellij:pages";

/// Whether the message `name` is one for the pages' plugin (see `PAGES_URL`): opening one of
/// its pages, or something they do.
pub fn is_pages_message(name: &str) -> bool {
    [
        LAUNCH_TASK_MANAGER_MESSAGE,
        SHOW_CPU_MESSAGE,
        SHOW_MEMORY_MESSAGE,
        NEW_TASK_MESSAGE,
        TASK_BOARD_MESSAGE,
        SHOW_CLAUDE_USAGE_MESSAGE,
        BRIDGE_STATUS_MESSAGE,
        START_BRIDGE_MESSAGE,
        STOP_BRIDGE_MESSAGE,
        AI_TASK_MENU_MESSAGE,
        REMOTE_MESSAGE,
        SHOW_DOCK_LAYOUTS_MESSAGE,
    ]
    .contains(&name)
        || Picker::from_message(name).map_or(false, Picker::in_pages)
}

/// The name of the message that shows the Dock layouts page (in the pages' plugin): which pages
/// are docked where, and which of them the meters show or hide there.
pub const SHOW_DOCK_LAYOUTS_MESSAGE: &str = "show_dock_layouts";
/// The argument a click on a meter sends with its message to show or hide the pane it opens
/// (which the pages' plugin does, see `TOGGLE_ARG` there).
pub const TOGGLE_ARG: &str = "toggle";

/// Sends the message `name` to the pages' plugin (which loads it, if it isn't yet).
pub fn send_to_pages(name: &str, payload: Option<&str>, args: BTreeMap<String, String>) {
    send_to_pages_at(name, payload, args, None);
}
/// Like `send_to_pages`, to the pages' plugin running in the background when it has no pane open
/// (rather than a pane started for the message): for a meter's click, which it answers by
/// showing a pane it has open, or opening one where it goes.
pub fn send_to_running_pages(name: &str, args: BTreeMap<String, String>) {
    pipe_message_to_plugin(
        MessageToPlugin::new(name)
            .with_plugin_url(PAGES_URL)
            .with_args(args)
            .to_running_instance(),
    );
}
/// Like `send_to_pages`, with where the pane the pages' plugin is started in goes, if it is not
/// loaded yet (it shows the page in it).
pub fn send_to_pages_at(
    name: &str,
    payload: Option<&str>,
    args: BTreeMap<String, String>,
    coordinates: Option<FloatingPaneCoordinates>,
) {
    let mut message = MessageToPlugin::new(name)
        .with_plugin_url(PAGES_URL)
        .with_args(args);
    if let Some(payload) = payload {
        message = message.with_payload(payload);
    }
    if let Some(coordinates) = coordinates {
        message = message.with_floating_pane_coordinates(coordinates);
    }
    pipe_message_to_plugin(message);
}
/// Sent back by the pages' plugin once the page the palette closes for has been drawn over it
/// (the palette pane's id as the `palette_slot` argument), so that there is no frame with
/// neither.
pub const PAGE_SHOWN_MESSAGE: &str = "page_shown";
/// The name of the message that opens the palette.
pub const OPEN_MESSAGE: &str = "open";
/// The name of the message that launches a task manager (eg. when the system meters are clicked).
pub const LAUNCH_TASK_MANAGER_MESSAGE: &str = "launch_task_manager";
/// The names of the messages that show the CPU and Memory pages (a task manager, in the pages'
/// plugin), eg. when the CPU or memory meter is clicked.
pub const SHOW_CPU_MESSAGE: &str = "show_cpu";
pub const SHOW_MEMORY_MESSAGE: &str = "show_memory";
/// The name of the message that opens the file manager (Strider) in the working directory of the
/// focused pane (eg. when the disk meter is clicked).
pub const OPEN_FILES_MESSAGE: &str = "open_files";
/// The name of the message that opens the form creating an AI task.
pub const NEW_TASK_MESSAGE: &str = "new_ai_task";
/// The task board (the AI tasks as cards: to do, running, review) of the pages' plugin.
pub const TASK_BOARD_MESSAGE: &str = "show_task_board";
/// The name of the message that shows Claude Code's `/usage` (eg. when the Claude usage meters
/// are clicked).
pub const SHOW_CLAUDE_USAGE_MESSAGE: &str = "show_claude_usage";
/// The name of the message that opens yazi in the working directory of the focused pane (eg.
/// when the disk meter is clicked).
pub const OPEN_YAZI_MESSAGE: &str = "open_yazi";
/// The name of the message that opens lazygit in the working directory of the focused pane (eg.
/// when the git meter is clicked).
pub const OPEN_LAZYGIT_MESSAGE: &str = "open_lazygit";
/// The name of the message that opens nvim in the working directory of the focused pane (eg.
/// from the menu of the disk meter).
pub const OPEN_NVIM_MESSAGE: &str = "open_nvim";
/// The names of the messages that show the status of the Zellij Remote bridge, and start and
/// stop it (eg. from the network meter and its menu).
pub const BRIDGE_STATUS_MESSAGE: &str = "bridge_status";
pub const START_BRIDGE_MESSAGE: &str = "start_bridge";
pub const STOP_BRIDGE_MESSAGE: &str = "stop_bridge";
/// Runs a command of the bridge (its name as the payload, see `RemoteCommand::name`), or shows its
/// panel ("status"): from the palette's commands, in the pages' plugin.
pub const REMOTE_MESSAGE: &str = "remote";
/// The name of the message that asks for the AI tasks open in this session, for the menu of the
/// Claude usage meters (its payload is the id of the plugin to send them to, then and whenever
/// they change), and of the message that sends them (see `State::send_ai_task_menu`).
pub const AI_TASK_MENU_MESSAGE: &str = "ai_task_menu";
/// The names of the messages that switch the bottom bar between shown and hidden, and compact
/// tabs on and off (eg. from the menu of the new tab button).
pub const TOGGLE_BOTTOM_BAR_MESSAGE: &str = "toggle_bottom_bar";
pub const TOGGLE_COMPACT_TABS_MESSAGE: &str = "toggle_compact_tabs";
/// The settings with two values that a command (and a message) switches between: (command name,
/// message, setting key).
pub const TOGGLED_SETTINGS: &[(&str, &str, &str)] = &[
    (
        "Toggle bottom bar",
        TOGGLE_BOTTOM_BAR_MESSAGE,
        "bottom_bar_style",
    ),
    (
        "Toggle compact tabs",
        TOGGLE_COMPACT_TABS_MESSAGE,
        "compact_tabs",
    ),
];
/// The setting that the message `name` toggles, if it is one of `TOGGLED_SETTINGS`.
pub fn toggled_setting(name: &str) -> Option<&'static str> {
    TOGGLED_SETTINGS
        .iter()
        .find(|(_, message, _)| *message == name)
        .map(|(_, _, key)| *key)
}
/// The name of the message that shows the keybindings, of the input mode in its payload (eg.
/// "scroll") if it has one. The palette leaves that mode while it is open (so that keys reach
/// it), and goes back to it when it is closed.
pub const SHOW_KEYBINDINGS_MESSAGE: &str = "show_keybindings";
/// The name of the message from the server that shows the menu of a detected path (see
/// `detected_paths`).
pub const DETECTED_PATH_MENU_MESSAGE: &str = "detected_path_menu";

/// What the keybinding that opens the palette runs (see the default config): it asks the instance
/// that is already running in the background to open its pane, so that the pane can be created at
/// its final size rather than resized after it appears.
const OPEN_PALETTE: &str = r#"MessagePlugin "zellij:command-palette" { name "open"; }"#;

pub fn open_palette_actions() -> Vec<Action> {
    parse_actions(OPEN_PALETTE).unwrap_or_default()
}

/// Whether a plugin location (eg. `zellij:command-palette`) is this plugin.
pub fn is_palette_location(location: &str) -> bool {
    let name = location.strip_prefix("zellij:").unwrap_or(location);
    name == "command-palette"
}

/// What a keybinding runs to open the palette on the page of `picker`.
pub fn picker_actions(picker: Picker) -> Vec<Action> {
    message_actions(picker.message())
}

/// What a keybinding runs to send the message `name` to the palette.
pub fn message_actions(name: &str) -> Vec<Action> {
    let kdl = format!(r#"MessagePlugin "{}" {{ name "{}"; }}"#, PALETTE_URL, name);
    parse_actions(&kdl).unwrap_or_default()
}

/// The name of the message `action` sends to the palette, if it does. Opening the palette the
/// way earlier versions of the default config did it (`LaunchOrFocusPlugin "command-palette"`)
/// counts as the "open" message.
pub fn palette_message(action: &Action) -> Option<&str> {
    let is_palette = is_palette_location;
    match action {
        Action::KeybindPipe { plugin, name, .. } if plugin.as_deref().map_or(false, is_palette) => {
            name.as_deref()
        },
        Action::LaunchOrFocusPlugin { plugin, .. } if is_palette(&plugin.location_string()) => {
            Some(OPEN_MESSAGE)
        },
        _ => None,
    }
}

#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    pub category: &'static str,
    pub kind: CommandKind,
}

// (name, category, actions in the same KDL syntax used by keybindings in the config)
const COMMANDS: &[(&str, &str, &str)] = &[
    ("New pane", "pane", "NewPane"),
    ("Split right", "pane", r#"NewPane "Right""#),
    ("Split down", "pane", r#"NewPane "Down""#),
    ("New stacked pane", "pane", r#"NewPane "stacked""#),
    ("Close pane", "pane", "CloseFocus"),
    ("Focus next pane", "pane", "FocusNextPane"),
    ("Focus previous pane", "pane", "FocusPreviousPane"),
    ("Toggle fullscreen", "pane", "ToggleFocusFullscreen"),
    ("Toggle floating panes", "pane", "ToggleFloatingPanes"),
    ("Float or embed pane", "pane", "TogglePaneEmbedOrFloating"),
    ("Pin floating pane", "pane", "TogglePanePinned"),
    (
        "Toggle sticky floating pane (show in all tabs)",
        "pane",
        "TogglePaneSticky",
    ),
    // docked panes are shown in every tab, see docs/DOCKS.md
    ("Dock pane on the left", "pane", r#"DockPane "left""#),
    ("Dock pane on the right", "pane", r#"DockPane "right""#),
    ("Dock pane at the bottom", "pane", r#"DockPane "bottom""#),
    ("Undock pane (float it again)", "pane", "UndockPane"),
    ("Show or hide the left dock", "pane", r#"ToggleDock "left""#),
    (
        "Show or hide the right dock",
        "pane",
        r#"ToggleDock "right""#,
    ),
    (
        "Show or hide the bottom dock",
        "pane",
        r#"ToggleDock "bottom""#,
    ),
    // strider, Zellij's file browser: docked, it opens files in a floating editor and stays
    (
        "File tree",
        "pane",
        r#"LaunchOrFocusPlugin "zellij:strider" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "File tree docked on the left",
        "pane",
        r#"LaunchOrFocusPlugin "zellij:strider" { floating true; move_to_focused_tab true; dock "left"; }"#,
    ),
    (
        "Dock layouts (which pages are docked where)",
        "pane",
        r#"MessagePlugin "zellij:command-palette" { name "show_dock_layouts"; }"#,
    ),
    ("Toggle pane frames", "pane", "TogglePaneFrames"),
    (
        "Rename pane",
        "pane",
        r#"SwitchToMode "RenamePane"; PaneNameInput 0"#,
    ),
    ("Break pane to new tab", "pane", "BreakPane"),
    ("Break pane to tab on the right", "pane", "BreakPaneRight"),
    ("Break pane to tab on the left", "pane", "BreakPaneLeft"),
    ("Next swap layout", "pane", "NextSwapLayout"),
    ("Previous swap layout", "pane", "PreviousSwapLayout"),
    ("Edit scrollback in editor", "pane", "EditScrollback"),
    (
        "Scroll to previous command",
        "pane",
        "ScrollToPreviousPrompt",
    ),
    ("Scroll to next command", "pane", "ScrollToNextPrompt"),
    ("Copy last command output", "pane", "CopyLastCommandOutput"),
    (
        "Open last command output in pager",
        "pane",
        "OpenLastCommandOutput",
    ),
    (
        "Open last command output in editor",
        "pane",
        r#"CommandBlock "OpenOutput""#,
    ),
    (
        "Select last command output",
        "pane",
        r#"CommandBlock "SelectOutput""#,
    ),
    (
        "Run last command again",
        "pane",
        r#"CommandBlock "RunAgain""#,
    ),
    (
        "Open folder of last command in new tab",
        "pane",
        r#"CommandBlock "OpenFolder""#,
    ),
    (
        "Search scrollback",
        "pane",
        r#"SwitchToMode "EnterSearch"; SearchInput 0"#,
    ),
    (
        "Jump to previous detected path",
        "pane",
        r#"DetectedPath "Previous""#,
    ),
    (
        "Jump to next detected path",
        "pane",
        r#"DetectedPath "Next""#,
    ),
    ("Open detected path", "pane", r#"DetectedPath "Open""#),
    ("Cd into detected folder", "pane", r#"DetectedPath "Cd""#),
    ("Copy detected path", "pane", r#"DetectedPath "Copy""#),
    (
        "Type detected path into command line",
        "pane",
        r#"DetectedPath "Insert""#,
    ),
    (
        "Choose a detected path by its tag",
        "pane",
        r#"DetectedPath "Hint""#,
    ),
    (
        "Show what can be done with the detected path",
        "pane",
        r#"DetectedPath "Menu""#,
    ),
    (
        "Show what can be done with the selected path",
        "pane",
        r#"DetectedPath "Choose""#,
    ),
    ("Clear screen", "pane", "Clear"),
    ("Toggle pane in group", "pane", "TogglePaneInGroup"),
    ("New tab", "tab", "NewTab"),
    (
        "Redetect AI agents (Claude, Codex, OpenCode, Antigravity)",
        "tab",
        "RedetectAiAgents",
    ),
    ("Close tab", "tab", "CloseTab"),
    (
        "Rename tab",
        "tab",
        r#"SwitchToMode "RenameTab"; TabNameInput 0"#,
    ),
    ("Next tab", "tab", "GoToNextTab"),
    ("Previous tab", "tab", "GoToPreviousTab"),
    ("Last used tab", "tab", "ToggleTab"),
    ("Move tab left", "tab", r#"MoveTab "Left""#),
    ("Move tab right", "tab", r#"MoveTab "Right""#),
    (
        "Sync input to all panes in tab",
        "tab",
        "ToggleActiveSyncTab",
    ),
    (
        "Session manager",
        "session",
        r#"LaunchOrFocusPlugin "session-manager" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "Layout manager",
        "session",
        r#"LaunchOrFocusPlugin "zellij:layout-manager" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "Share session",
        "session",
        r#"LaunchOrFocusPlugin "zellij:share" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "Settings (configuration)",
        "session",
        r#"LaunchOrFocusPlugin "configuration" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "Plugin manager",
        "session",
        r#"LaunchOrFocusPlugin "plugin-manager" { floating true; move_to_focused_tab true; }"#,
    ),
    (
        "About Zellij",
        "session",
        r#"LaunchOrFocusPlugin "zellij:about" { floating true; move_to_focused_tab true; }"#,
    ),
    ("Toggle theme", "session", "ToggleTheme"),
    ("Toggle mouse mode", "session", "ToggleMouseMode"),
    ("Toggle debug logging", "session", "ToggleDebugLogging"),
    ("Detach", "session", "Detach"),
    ("Quit", "session", "Quit"),
    (
        "Lock (pass all keys through)",
        "mode",
        r#"SwitchToMode "Locked""#,
    ),
    ("Pane mode", "mode", r#"SwitchToMode "Pane""#),
    ("Tab mode", "mode", r#"SwitchToMode "Tab""#),
    ("Resize mode", "mode", r#"SwitchToMode "Resize""#),
    ("Move mode", "mode", r#"SwitchToMode "Move""#),
    ("Scroll mode", "mode", r#"SwitchToMode "Scroll""#),
    ("Session mode", "mode", r#"SwitchToMode "Session""#),
];

pub fn all() -> Vec<Command> {
    let mut commands: Vec<Command> = COMMANDS
        .iter()
        .filter_map(|(name, category, kdl)| match parse_actions(kdl) {
            Ok(actions) => Some(Command {
                name,
                category,
                kind: CommandKind::Actions(actions),
            }),
            Err(e) => {
                eprintln!("Failed to parse command palette entry '{}': {}", name, e);
                None
            },
        })
        .collect();
    commands.extend(Picker::ALL.iter().map(|picker| Command {
        name: match picker {
            Picker::Tabs => "Show tabs",
            Picker::Panes => "Show panes",
            Picker::TabPanes => "Show panes in current tab",
            Picker::Sessions => "Show sessions",
            Picker::Layouts => "New tab from layout",
            Picker::Tasks => "Show AI tasks",
            Picker::Projects => "Show git projects",
            Picker::Agents => "Agent search (search all AI conversations)",
            Picker::Changes => "Show git changes (of the focused terminal's repository)",
            Picker::Repos => "Show git repos (where the AI conversations were, latest first)",
            Picker::Inbox => "Show inbox (what is waiting for you)",
            Picker::Status => {
                "Agent status (the AI agents in panes: needs you, done, working, idle)"
            },
        },
        category: match picker {
            Picker::Tabs | Picker::Layouts => "tab",
            Picker::Panes | Picker::TabPanes => "pane",
            Picker::Sessions => "session",
            Picker::Tasks | Picker::Agents => "ai",
            Picker::Projects | Picker::Changes | Picker::Repos => "git",
            Picker::Inbox => "pane",
            Picker::Status => "ai",
        },
        kind: CommandKind::Pick(*picker),
    }));
    commands.push(Command {
        name: "New AI task",
        category: "ai",
        kind: CommandKind::NewTask,
    });
    commands.push(Command {
        name: "Show AI task board (to do, running, review)",
        category: "ai",
        kind: CommandKind::TaskBoard,
    });
    commands.push(Command {
        name: "Show Claude usage",
        category: "ai",
        kind: CommandKind::ShowClaudeUsage,
    });
    for (name, command) in [
        (
            "Zellij Remote: Set up (pair a device)",
            RemoteCommand::Setup,
        ),
        ("Zellij Remote: Pair a device", RemoteCommand::Pair),
        (
            "Zellij Remote: Bridge, devices and settings",
            RemoteCommand::Status,
        ),
        ("Zellij Remote: Start bridge", RemoteCommand::Start),
        ("Zellij Remote: Stop bridge", RemoteCommand::Stop),
    ] {
        commands.push(Command {
            name,
            category: "remote",
            kind: CommandKind::Remote(command),
        });
    }
    for setting in RemoteSetting::ALL {
        commands.push(Command {
            name: setting.name(),
            category: "remote",
            kind: CommandKind::RemoteSetting(*setting),
        });
    }
    commands.push(Command {
        name: "Rename session",
        category: "session",
        kind: CommandKind::RenameSession,
    });
    commands.push(Command {
        name: "Show CPU",
        category: "system",
        kind: CommandKind::ShowMonitor(SHOW_CPU_MESSAGE),
    });
    commands.push(Command {
        name: "Show memory",
        category: "system",
        kind: CommandKind::ShowMonitor(SHOW_MEMORY_MESSAGE),
    });
    commands.push(Command {
        name: "Open files in current directory",
        category: "system",
        kind: CommandKind::OpenFiles,
    });
    commands.push(Command {
        name: "Launch task manager",
        category: "system",
        kind: CommandKind::LaunchTaskManager,
    });
    commands.push(Command {
        name: "Open yazi in current directory",
        category: "system",
        kind: CommandKind::OpenYazi,
    });
    commands.push(Command {
        name: "Open lazygit in current directory",
        category: "system",
        kind: CommandKind::OpenLazygit,
    });
    commands.extend(
        SETTINGS
            .iter()
            .enumerate()
            // these are set on the "Configure system meters" screen
            .filter(|(_, setting)| !setting.key.starts_with("system_meters"))
            .map(|(index, setting)| Command {
                name: setting.label,
                category: "setting",
                kind: CommandKind::EditSetting(index),
            }),
    );
    commands.extend(TOGGLED_SETTINGS.iter().map(|(name, _, key)| Command {
        name,
        category: "setting",
        kind: CommandKind::ToggleSetting(key),
    }));
    commands.push(Command {
        name: "Configure system meters",
        category: "meters",
        kind: CommandKind::ConfigureMeters,
    });
    commands.extend(SystemMeter::ALL.iter().map(|meter| Command {
        name: match meter {
            SystemMeter::Cpu => "Toggle CPU meter",
            SystemMeter::Ram => "Toggle RAM meter",
            SystemMeter::Disk => "Toggle disk meter",
            SystemMeter::Net => "Toggle network meter",
            SystemMeter::Git => "Toggle git changes meter",
            SystemMeter::ClaudeSession => "Toggle Claude session usage meter (AI)",
            SystemMeter::ClaudeWeekly => "Toggle Claude weekly usage meter (AI7)",
        },
        category: "meters",
        kind: CommandKind::ToggleMeter(*meter),
    }));
    commands.extend(KEYBIND_PRESETS.iter().map(|(name, preset)| Command {
        name,
        category: "setting",
        kind: CommandKind::KeybindPreset(preset),
    }));
    commands.push(Command {
        name: "Change command palette hotkey",
        category: "setting",
        kind: CommandKind::ChangePaletteHotkey,
    });
    commands.push(Command {
        name: "Show keybindings",
        category: "help",
        kind: CommandKind::ShowKeybindings,
    });
    commands.push(Command {
        name: "Show startup profile",
        category: "help",
        kind: CommandKind::ShowStartupProfile,
    });
    commands
}

fn parse_actions(kdl: &str) -> Result<Vec<Action>, String> {
    let document: KdlDocument = kdl.parse().map_err(|e| format!("{:?}", e))?;
    let options = Options::default();
    document
        .nodes()
        .iter()
        .map(|node| Action::try_from((node, &options)).map_err(|e| format!("{:?}", e)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_commands_parse() {
        for (name, _, kdl) in COMMANDS {
            assert!(parse_actions(kdl).is_ok(), "failed to parse '{}'", name);
        }
        assert_eq!(open_palette_actions().len(), 1);
        assert_eq!(
            open_palette_actions()
                .iter()
                .map(palette_message)
                .collect::<Vec<_>>(),
            vec![Some(OPEN_MESSAGE)]
        );
        for picker in Picker::ALL {
            let actions = picker_actions(picker);
            assert_eq!(actions.len(), 1);
            assert_eq!(palette_message(&actions[0]), Some(picker.message()));
        }
        for message in [
            NEW_TASK_MESSAGE,
            TASK_BOARD_MESSAGE,
            SHOW_CLAUDE_USAGE_MESSAGE,
            OPEN_YAZI_MESSAGE,
            OPEN_LAZYGIT_MESSAGE,
            OPEN_FILES_MESSAGE,
            SHOW_CPU_MESSAGE,
            SHOW_MEMORY_MESSAGE,
            TOGGLE_BOTTOM_BAR_MESSAGE,
            TOGGLE_COMPACT_TABS_MESSAGE,
        ] {
            assert_eq!(palette_message(&message_actions(message)[0]), Some(message));
        }
    }
}
