use kdl::KdlDocument;
use zellij_tile::prelude::actions::Action;
use zellij_utils::input::options::Options;

use crate::settings::SETTINGS;

#[derive(Debug)]
pub enum CommandKind {
    Actions(Vec<Action>),
    ShowKeybindings,
    // index into `settings::SETTINGS`
    EditSetting(usize),
    ChangePaletteHotkey,
}

/// What the keybinding that opens the palette runs (see the default config).
const OPEN_PALETTE: &str =
    r#"LaunchOrFocusPlugin "command-palette" { floating true; move_to_focused_tab true; }"#;

pub fn open_palette_actions() -> Vec<Action> {
    parse_actions(OPEN_PALETTE).unwrap_or_default()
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
        "Search scrollback",
        "pane",
        r#"SwitchToMode "EnterSearch"; SearchInput 0"#,
    ),
    ("Clear screen", "pane", "Clear"),
    ("Toggle pane in group", "pane", "TogglePaneInGroup"),
    ("New tab", "tab", "NewTab"),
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
        "Configuration",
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
    commands.extend(SETTINGS.iter().enumerate().map(|(index, setting)| Command {
        name: setting.label,
        category: "setting",
        kind: CommandKind::EditSetting(index),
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
    }
}
