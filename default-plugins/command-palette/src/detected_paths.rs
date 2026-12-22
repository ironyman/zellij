//! The menu of a path detected in a terminal pane (see the `path_detection` option): the server
//! sends what it takes with `DETECTED_PATH_MENU_MESSAGE`, on `DetectedPath "Menu"` (Ctrl k in
//! scroll mode), the "More path options" item of the context menu opened on the path, or a
//! right click on the path when the context menu is off.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;
use zellij_utils::input::command::RunCommandAction;

/// Separates the arguments of the command line of an opener (as in zellij-server).
const ARGUMENT_SEPARATOR: char = '\u{1f}';
/// The keys of the openers on the menu, in order.
const OPENER_KEYS: &[&str] = &["o", "2", "3", "4", "5", "6", "7", "8", "9"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMenu {
    pub path: String,
    // where in the file the path pointed, eg. ":12:5" (or nothing)
    pub location: String,
    pub is_dir: bool,
    // the terminal pane it is in
    pub pane_id: u32,
    // the folder `cd` goes to (the path itself, or the folder of a file), and the text that does
    // it in the pane's shell
    pub cd_folder: Option<String>,
    pub cd_text: Option<String>,
    // the path as typed into the pane's shell (quoted if need be)
    pub insert_text: String,
    // the default one first
    pub openers: Vec<Opener>,
}

/// A way to open the path: an editor or yazi, in a pane or a window of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opener {
    pub label: String,
    pub command: Vec<String>,
    pub cwd: Option<String>,
    // the title of its pane
    pub title: Option<String>,
    // opens a window of its own (eg. VS Code) rather than run in a pane
    pub detached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAction {
    // with the opener at this index
    Open(usize),
    Cd,
    Copy,
    CopyWithLocation,
    Insert,
}

impl PathMenu {
    /// The menu the message with these arguments asks for.
    pub fn from_args(args: &BTreeMap<String, String>) -> Option<PathMenu> {
        let get = |key: &str| args.get(key).cloned();
        let opener_count: usize = get("openers")?.parse().ok()?;
        let openers = (0..opener_count)
            .filter_map(|index| {
                let get = |key: &str| args.get(&format!("opener_{}_{}", index, key)).cloned();
                Some(Opener {
                    label: get("label")?,
                    command: get("command")?
                        .split(ARGUMENT_SEPARATOR)
                        .map(str::to_owned)
                        .collect(),
                    cwd: get("cwd"),
                    title: get("title"),
                    detached: get("detached").as_deref() == Some("true"),
                })
            })
            .collect();
        Some(PathMenu {
            path: get("path")?,
            location: get("location").unwrap_or_default(),
            is_dir: get("is_dir").as_deref() == Some("true"),
            pane_id: get("pane_id")?.parse().ok()?,
            cd_folder: get("cd_folder"),
            cd_text: get("cd_text"),
            insert_text: get("insert_text")?,
            openers,
        })
    }
    /// The path as it was in the pane, with where in the file it pointed.
    pub fn name(&self) -> String {
        format!("{}{}", self.path, self.location)
    }
    /// What the menu has: (what it does, its key, the action).
    pub fn entries(&self) -> Vec<(String, &'static str, PathAction)> {
        let mut entries = vec![];
        for (index, opener) in self.openers.iter().enumerate() {
            let key = OPENER_KEYS.get(index).copied().unwrap_or("");
            entries.push((opener.label.clone(), key, PathAction::Open(index)));
        }
        if self.cd_text.is_some() {
            let label = match &self.cd_folder {
                Some(_) if self.is_dir => "Cd into it".to_owned(),
                Some(folder) => format!("Cd into its folder ({})", folder),
                None => "Cd".to_owned(),
            };
            entries.push((label, "g", PathAction::Cd));
        }
        entries.push(("Copy the path".to_owned(), "y", PathAction::Copy));
        if !self.location.is_empty() {
            entries.push((
                format!("Copy the path with {}", self.location),
                "l",
                PathAction::CopyWithLocation,
            ));
        }
        entries.push((
            "Type it into the command line".to_owned(),
            "i",
            PathAction::Insert,
        ));
        entries
    }
    /// Does `action`, opening panes at `coordinates`.
    pub fn run(&self, action: PathAction, coordinates: Option<FloatingPaneCoordinates>) {
        let pane_id = PaneId::Terminal(self.pane_id);
        match action {
            PathAction::Open(index) => {
                if let Some(opener) = self.openers.get(index) {
                    opener.open(coordinates);
                }
            },
            PathAction::Cd => {
                if let Some(text) = &self.cd_text {
                    type_into(pane_id, text);
                }
            },
            PathAction::Copy => copy_to_clipboard(self.path.clone()),
            PathAction::CopyWithLocation => copy_to_clipboard(self.name()),
            PathAction::Insert => type_into(pane_id, &self.insert_text),
        }
    }
}

impl Opener {
    fn open(&self, coordinates: Option<FloatingPaneCoordinates>) {
        let Some((program, args)) = self.command.split_first() else {
            return;
        };
        let cwd = self.cwd.as_ref().map(PathBuf::from);
        if self.detached {
            // eg. `code` is a batch file on Windows, which only cmd runs
            let mut command_line: Vec<&str> = vec![];
            if self.cwd.as_deref().map_or(false, is_windows_path) {
                command_line.extend(["cmd", "/c"]);
            }
            command_line.push(program);
            command_line.extend(args.iter().map(String::as_str));
            run_command_with_env_variables_and_cwd(
                &command_line,
                BTreeMap::new(),
                cwd.unwrap_or_else(|| PathBuf::from(".")),
                BTreeMap::new(),
            );
            return;
        }
        let command = RunCommandAction {
            command: program.into(),
            args: args.to_vec(),
            cwd,
            // quitting it closes its pane
            hold_on_close: false,
            ..Default::default()
        };
        let action = Action::NewFloatingPane {
            command: Some(command),
            pane_name: self.title.clone(),
            coordinates,
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
    }
}

/// Types `text` into the command line of the shell in `pane_id`.
fn type_into(pane_id: PaneId, text: &str) {
    // the command line is at the bottom
    scroll_to_bottom_in_pane_id(pane_id);
    write_chars_to_pane_id(text, pane_id);
}

fn is_windows_path(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn the_menu_has_what_the_server_sends() {
        let menu = PathMenu::from_args(&args(&[
            ("path", "/src/main.rs"),
            ("location", ":12:5"),
            ("is_dir", "false"),
            ("pane_id", "3"),
            ("cd_folder", "/src"),
            ("cd_text", "cd /src\r"),
            ("insert_text", "/src/main.rs"),
            ("openers", "2"),
            ("opener_0_label", "Open in nvim"),
            (
                "opener_0_command",
                "nvim\u{1f}+call cursor(12, 5)\u{1f}/src/main.rs",
            ),
            ("opener_0_cwd", "/src"),
            ("opener_0_title", "main.rs"),
            ("opener_1_label", "Open in VS Code"),
            (
                "opener_1_command",
                "code\u{1f}--goto\u{1f}/src/main.rs:12:5",
            ),
            ("opener_1_detached", "true"),
        ]))
        .unwrap();
        assert_eq!(menu.pane_id, 3);
        assert_eq!(menu.name(), "/src/main.rs:12:5");
        assert_eq!(
            menu.openers[0].command,
            vec!["nvim", "+call cursor(12, 5)", "/src/main.rs"]
        );
        assert!(!menu.openers[0].detached);
        assert!(menu.openers[1].detached);
        let entries: Vec<(String, &str)> = menu
            .entries()
            .into_iter()
            .map(|(label, key, _)| (label, key))
            .collect();
        assert_eq!(
            entries,
            vec![
                ("Open in nvim".to_owned(), "o"),
                ("Open in VS Code".to_owned(), "2"),
                ("Cd into its folder (/src)".to_owned(), "g"),
                ("Copy the path".to_owned(), "y"),
                ("Copy the path with :12:5".to_owned(), "l"),
                ("Type it into the command line".to_owned(), "i"),
            ]
        );
    }

    #[test]
    fn a_message_without_a_path_is_no_menu() {
        assert_eq!(PathMenu::from_args(&args(&[("openers", "0")])), None);
    }
}
