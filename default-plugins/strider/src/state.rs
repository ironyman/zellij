//! The file manager, modeled on nnn: four contexts (each a folder with its own cursor and
//! filter), a selection that spans folders (to copy or move here, or delete), type-to-filter,
//! sorting, a detail mode, and opening files in the editor (in place of this pane: quitting the
//! editor comes back here) or with the system's default application.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use zellij_tile::prelude::*;

use crate::ops::{self, Op};
use crate::platform::Platform;

pub const CONTEXTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Name,
    Size,
    Time,
    Extension,
}

impl Sort {
    pub fn label(self) -> &'static str {
        match self {
            Sort::Name => "name",
            Sort::Size => "size",
            Sort::Time => "time",
            Sort::Extension => "ext",
        }
    }
    fn next(self) -> Sort {
        match self {
            Sort::Name => Sort::Size,
            Sort::Size => Sort::Time,
            Sort::Time => Sort::Extension,
            Sort::Extension => Sort::Name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub modified: Option<u64>,
}

impl Entry {
    pub fn is_hidden(&self) -> bool {
        self.name.starts_with('.')
    }
    fn extension(&self) -> String {
        match self.name.rfind('.') {
            Some(0) | None => String::new(),
            Some(dot) => self.name[dot + 1..].to_lowercase(),
        }
    }
}

/// A folder being browsed, with its cursor and filter.
#[derive(Debug, Clone, Default)]
pub struct Context {
    pub path: PathBuf,
    pub cursor: usize,
    pub scroll: usize,
    pub filter: String,
    // the folder before (`-` goes back to it)
    pub previous: Option<PathBuf>,
    // whether it was opened at all (the contexts but the first start empty, and open at the
    // folder of the one they are switched from)
    pub opened: bool,
}

/// What the keys do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Normal,
    // typing the filter
    Filter,
    // typing a name: of a new file (or folder, ending with a slash), or the new name of one
    Prompt { kind: PromptKind, input: String },
    // asking whether to do this
    Confirm { question: String, op: Op },
    Help { scroll: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    New,
    Rename,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Info(String),
    Error(String),
}

/// What the plugin does after a key, besides drawing again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Render,
    Nothing,
    Quit,
}

#[derive(Default)]
pub struct State {
    pub contexts: [Context; CONTEXTS],
    pub active: usize,
    pub platform: Platform,
    pub initial_cwd: PathBuf,
    // what the folder of the active context has, as last scanned
    pub entries: Vec<Entry>,
    pub loading: bool,
    pub show_hidden: bool,
    pub sort: Sort,
    pub reverse: bool,
    pub detail: bool,
    // absolute paths (forward slashes), from any folder
    pub selection: BTreeSet<PathBuf>,
    pub mode: Mode,
    pub status: Option<Status>,
    // the drives (and WSL distributions) on Windows, listed above the drives' roots
    pub in_drives: bool,
    pub drives: Vec<PathBuf>,
    // the entry to put the cursor on once the folder is scanned (eg. the folder just left)
    pub focus_after_scan: Option<String>,
    // the entry the cursor was on in each folder, to go back to it
    pub cursor_names: HashMap<PathBuf, String>,
    pub handling_filepick_request_from: Option<(PipeSource, BTreeMap<String, String>)>,
    pub close_on_selection: bool,
    /// Whether its pane is docked along an edge of the screen (see docs/DOCKS.md): a file tree
    /// kept in view, which opens files (and terminals) in floating panes and stays as it is,
    /// rather than in place of itself
    pub docked: bool,
    /// The `dock` configuration: the edge it docks itself along once its pane is there (once:
    /// undocking it afterwards is up to the user)
    pub dock_on_start: Option<DockSide>,
    // the size it was last drawn at
    pub rows: usize,
    pub cols: usize,
    // where the list was drawn: its first row and the rows it had
    pub list_top: usize,
    pub list_rows: usize,
    // the time (seconds since the Unix epoch) the listing was drawn at, for the ages
    pub now: u64,
    /// Whether the row of contexts and the folder is drawn on top (`b`); without it, the folder
    /// is in the pane's title
    pub contexts_row: bool,
    /// Whether it goes to the folder of the terminal pane last focused (`f`)
    pub follow_cwd: bool,
    // the terminal pane last focused (focusing this pane or another plugin leaves it be)
    pub followed_terminal: Option<u32>,
    // the focused tab's position and whether its floating panes are shown (see `TabUpdate`)
    pub active_tab: Option<usize>,
    pub floating_visible: bool,
    // the title last given to the pane
    pub title: Option<String>,
}

/// Where the settings changed with keys (`b`, `f`) are kept, in the plugin's cache folder.
const SETTINGS_FILE: &str = "/cache/settings";

impl Default for Mode {
    fn default() -> Self {
        Mode::Normal
    }
}

impl State {
    pub fn context(&self) -> &Context {
        &self.contexts[self.active]
    }
    fn context_mut(&mut self) -> &mut Context {
        &mut self.contexts[self.active]
    }
    pub fn path(&self) -> &Path {
        &self.context().path
    }
    pub fn host_path(&self, path: &Path) -> String {
        Platform::to_host_display(path, self.platform)
    }
    /// Whether it was opened to pick a file or folder for another plugin (or the CLI).
    pub fn is_picking(&self) -> bool {
        self.handling_filepick_request_from.is_some()
    }

    // ---- the listing ----

    /// The entries shown, in order: not hidden (unless shown), matching the filter.
    pub fn visible(&self) -> Vec<&Entry> {
        if self.in_drives {
            return vec![];
        }
        let filter = self.context().filter.to_lowercase();
        let mut entries: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|e| self.show_hidden || !e.is_hidden())
            .filter(|e| filter.is_empty() || e.name.to_lowercase().contains(&filter))
            .collect();
        let sort = self.sort;
        entries.sort_by(|a, b| {
            // folders first, whatever the order
            let order = b.is_dir.cmp(&a.is_dir).then_with(|| {
                let order = match sort {
                    Sort::Name => Ordering::Equal,
                    Sort::Size => b.size.cmp(&a.size),
                    Sort::Time => b.modified.cmp(&a.modified),
                    Sort::Extension => a.extension().cmp(&b.extension()),
                };
                order.then_with(|| natural_cmp(&a.name, &b.name))
            });
            order
        });
        if self.reverse {
            // (folders stay first)
            let dirs = entries.iter().take_while(|e| e.is_dir).count();
            entries[..dirs].reverse();
            entries[dirs..].reverse();
        }
        entries
    }
    /// How many rows the list has: the entries, and the folder itself first when picking.
    pub fn row_count(&self) -> usize {
        if self.in_drives {
            return self.drives.len();
        }
        self.visible().len() + usize::from(self.is_picking())
    }
    /// The entry under the cursor (None on the "this folder" row when picking).
    pub fn current(&self) -> Option<Entry> {
        if self.in_drives {
            return None;
        }
        let index = self
            .context()
            .cursor
            .checked_sub(usize::from(self.is_picking()))?;
        self.visible().get(index).map(|e| (*e).clone())
    }
    pub fn full_path(&self, entry: &Entry) -> PathBuf {
        self.path().join(&entry.name)
    }
    fn clamp_cursor(&mut self) {
        let count = self.row_count();
        let context = self.context_mut();
        context.cursor = context.cursor.min(count.saturating_sub(1));
    }
    fn remember_cursor(&mut self) {
        if let Some(entry) = self.current() {
            let path = self.path().to_path_buf();
            self.cursor_names.insert(path, entry.name);
        }
    }
    fn focus(&mut self, name: &str) {
        let offset = usize::from(self.is_picking());
        if let Some(index) = self.visible().iter().position(|e| e.name == name) {
            self.context_mut().cursor = index + offset;
        }
    }

    /// The folder was scanned (`/host` is it): the paths in it, with what is known about them.
    pub fn scanned(&mut self, paths: Vec<(PathBuf, Option<FileMetadata>)>) {
        if self.in_drives {
            let mut drives: Vec<PathBuf> = paths
                .into_iter()
                .map(|(path, _)| Platform::normalize(&path))
                .collect();
            // drive letters first (eg. "C:/"), then WSL distributions (eg. "//wsl.localhost/...")
            drives.sort_by(|a, b| {
                let a_is_drive = !a.to_string_lossy().starts_with("//");
                let b_is_drive = !b.to_string_lossy().starts_with("//");
                b_is_drive.cmp(&a_is_drive).then_with(|| a.cmp(b))
            });
            self.drives = drives;
            self.loading = false;
            // (the drive it came from)
            if let Some(from) = self.focus_after_scan.take() {
                let from = from.to_lowercase();
                if let Some(index) = self.drives.iter().position(|drive| {
                    let drive = drive.to_string_lossy().to_lowercase();
                    from.starts_with(drive.trim_end_matches('/'))
                }) {
                    self.context_mut().cursor = index;
                }
            }
            self.clamp_cursor();
            return;
        }
        // a change somewhere that the server noticed (without metadata), not a listing
        if !paths.is_empty() && paths.iter().all(|(_, metadata)| metadata.is_none()) {
            return;
        }
        self.entries = paths
            .into_iter()
            .filter_map(|(path, metadata)| {
                let path = Platform::normalize(&path);
                let name = path
                    .strip_prefix("/host")
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .trim_start_matches('/')
                    .to_owned();
                if name.is_empty() || name.contains('/') {
                    return None;
                }
                let metadata = metadata.unwrap_or_default();
                Some(Entry {
                    name,
                    is_dir: metadata.is_dir,
                    is_symlink: metadata.is_symlink,
                    size: if metadata.is_dir { 0 } else { metadata.len },
                    modified: metadata.modified,
                })
            })
            .collect();
        self.loading = false;
        let focus = self
            .focus_after_scan
            .take()
            .or_else(|| self.cursor_names.get(self.path()).cloned());
        match focus {
            Some(name) => self.focus(&name),
            None => self.clamp_cursor(),
        }
        self.clamp_cursor();
    }

    // ---- the settings ----

    /// Takes the settings kept from an earlier `b` or `f` (over those of the configuration).
    pub fn load_settings(&mut self) {
        let Ok(text) = std::fs::read_to_string(SETTINGS_FILE) else {
            return;
        };
        for line in text.lines() {
            match line.split_once('=') {
                Some(("contexts_row", value)) => self.contexts_row = value.trim() == "true",
                Some(("follow_cwd", value)) => self.follow_cwd = value.trim() == "true",
                _ => {},
            }
        }
    }
    fn save_settings(&self) {
        let text = format!(
            "contexts_row={}\nfollow_cwd={}\n",
            self.contexts_row, self.follow_cwd
        );
        if let Err(e) = std::fs::write(SETTINGS_FILE, text) {
            eprintln!("Failed to keep the settings: {}", e);
        }
    }
    /// The title its pane should have: the folder when the contexts row (which shows it) is
    /// hidden.
    pub fn wanted_title(&self) -> String {
        if self.contexts_row {
            return "Files".to_owned();
        }
        let folder = if self.in_drives {
            "Drives".to_owned()
        } else {
            self.host_path(self.path())
        };
        format!("Files: {}", folder)
    }

    // ---- following the focused terminal ----

    /// The panes or tabs changed: the terminal pane focused now, if another, is followed.
    pub fn focus_changed(&mut self, manifest: &PaneManifest) -> bool {
        let Some(panes) = self.active_tab.and_then(|tab| manifest.panes.get(&tab)) else {
            return false;
        };
        let focused = panes
            .iter()
            .filter(|pane| pane.is_focused && !pane.is_suppressed && pane.is_selectable)
            .find(|pane| pane.is_floating == self.floating_visible)
            .or_else(|| panes.iter().find(|p| p.is_focused && !p.is_floating));
        let Some(focused) = focused else {
            return false;
        };
        // (this pane or another plugin: the terminal followed stays)
        if focused.is_plugin || self.followed_terminal == Some(focused.id) {
            return false;
        }
        self.followed_terminal = Some(focused.id);
        self.follow_terminal(focused.id)
    }
    /// The working folder of a terminal pane changed: gone to if it is the one followed.
    pub fn terminal_cwd_changed(&mut self, terminal: u32, cwd: &Path) -> bool {
        if self.followed_terminal != Some(terminal) {
            return false;
        }
        self.follow_path(cwd)
    }
    fn follow_terminal(&mut self, terminal: u32) -> bool {
        if !self.may_follow() {
            return false;
        }
        match get_pane_cwd(PaneId::Terminal(terminal)) {
            Ok(cwd) => self.follow_path(&cwd),
            Err(_) => false,
        }
    }
    /// Not while something is typed or asked, or a file is picked for another plugin.
    fn may_follow(&self) -> bool {
        self.follow_cwd && self.mode == Mode::Normal && !self.is_picking()
    }
    fn follow_path(&mut self, cwd: &Path) -> bool {
        if !self.may_follow() {
            return false;
        }
        let path = trimmed(Platform::normalize(cwd));
        if !self.in_drives && path == self.path() {
            return false;
        }
        self.go_to(path, None);
        true
    }

    // ---- moving around ----

    /// Goes to the folder `path` in the active context.
    pub fn go_to(&mut self, path: PathBuf, focus: Option<String>) {
        let path = Platform::ensure_drive_root(path, self.platform);
        self.remember_cursor();
        let old = self.path().to_path_buf();
        self.in_drives = false;
        let context = self.context_mut();
        if context.path != path {
            context.previous = Some(old);
            context.filter.clear();
        }
        context.path = path.clone();
        context.cursor = 0;
        context.scroll = 0;
        context.opened = true;
        self.focus_after_scan = focus;
        self.reload();
    }
    /// Scans the folder of the active context again.
    pub fn reload(&mut self) {
        self.loading = true;
        self.entries.clear();
        change_host_folder(self.path().to_path_buf());
    }
    fn go_up(&mut self) {
        let path = self.path().to_path_buf();
        if Platform::is_root(&path, self.platform) {
            if self.platform == Platform::Windows {
                self.show_drives();
            }
            return;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        match path.parent() {
            Some(parent) => self.go_to(parent.to_path_buf(), name),
            None => {},
        }
    }
    fn show_drives(&mut self) {
        self.remember_cursor();
        self.in_drives = true;
        self.drives.clear();
        self.loading = true;
        let current = self.path().to_path_buf();
        let context = self.context_mut();
        context.cursor = 0;
        context.scroll = 0;
        // (the cursor goes to the drive it came from once listed)
        self.focus_after_scan = Some(current.to_string_lossy().into_owned());
        list_windows_volumes();
    }
    fn enter(&mut self) -> Outcome {
        if self.in_drives {
            if let Some(drive) = self.drives.get(self.context().cursor).cloned() {
                self.go_to(drive, None);
            }
            return Outcome::Render;
        }
        if self.is_picking() && self.context().cursor == 0 {
            // the "this folder" row
            let path = self.path().to_path_buf();
            self.send_filepick_response(&path);
            return Outcome::Render;
        }
        match self.current() {
            Some(entry) if entry.is_dir => {
                let path = self.full_path(&entry);
                self.go_to(path, None);
                Outcome::Render
            },
            Some(entry) => {
                let path = self.full_path(&entry);
                if self.is_picking() {
                    self.send_filepick_response(&path);
                } else {
                    self.edit(&path);
                }
                Outcome::Render
            },
            None => Outcome::Nothing,
        }
    }
    fn switch_context(&mut self, index: usize) {
        if index == self.active || index >= CONTEXTS {
            return;
        }
        self.remember_cursor();
        let from = self.path().to_path_buf();
        self.active = index;
        if !self.context().opened {
            self.contexts[index].path = from;
            self.contexts[index].opened = true;
        }
        self.in_drives = false;
        self.focus_after_scan = None;
        self.reload();
    }
    fn home(&self) -> Option<PathBuf> {
        let home = std::env::var("HOME")
            .ok()
            .or_else(|| std::env::var("USERPROFILE").ok())
            .filter(|home| !home.is_empty())?;
        Some(Platform::normalize(Path::new(&home)))
    }

    // ---- opening ----

    /// Opens a file in the editor (the `scrollback_editor` option, else `EDITOR` or `VISUAL`,
    /// else the first of nvim, vim, vi, edit and nano found): in place of this pane, which comes
    /// back when the editor quits - or, docked, in a floating pane.
    pub fn edit(&mut self, path: &Path) {
        let host_path = PathBuf::from(self.host_path(path));
        let mut file = FileToOpen::new(&host_path);
        if let Some(parent) = path.parent() {
            file = file.with_cwd(PathBuf::from(self.host_path(parent)));
        }
        if self.docked {
            open_file_floating_near_plugin(file, None, BTreeMap::new());
        } else {
            let close_plugin_after_replace = self.close_on_selection;
            open_file_in_place_of_plugin(file, close_plugin_after_replace, BTreeMap::new());
        }
    }
    /// A shell in the folder: in place of this pane, which comes back when it exits.
    fn open_shell(&mut self) {
        let path = PathBuf::from(self.host_path(self.path()));
        if self.docked {
            open_terminal_floating_near_plugin(&path, None);
        } else {
            open_terminal_in_place_of_plugin(&path, false);
        }
    }

    // ---- the selection ----

    fn toggle_selected(&mut self) {
        let Some(entry) = self.current() else {
            return;
        };
        let path = self.full_path(&entry);
        if !self.selection.remove(&path) {
            self.selection.insert(path);
        }
        let count = self.row_count();
        let context = self.context_mut();
        context.cursor = (context.cursor + 1).min(count.saturating_sub(1));
    }
    fn select_all(&mut self, invert: bool) {
        let paths: Vec<PathBuf> = self.visible().iter().map(|e| self.full_path(e)).collect();
        for path in paths {
            if invert && self.selection.contains(&path) {
                self.selection.remove(&path);
            } else {
                self.selection.insert(path);
            }
        }
    }
    /// What a command works on: the selection, or else the entry under the cursor.
    fn targets(&self) -> Vec<PathBuf> {
        if !self.selection.is_empty() {
            return self.selection.iter().cloned().collect();
        }
        self.current()
            .map(|entry| vec![self.full_path(&entry)])
            .unwrap_or_default()
    }
    /// Copies or moves the selection into this folder - asking first if that would replace
    /// something here.
    fn paste(&mut self, moving: bool) {
        if self.selection.is_empty() {
            self.status = Some(Status::Error(
                "nothing selected (<Space> selects)".to_owned(),
            ));
            return;
        }
        let here = self.path().to_path_buf();
        let sources: Vec<PathBuf> = self
            .selection
            .iter()
            .filter(|path| path.parent() != Some(here.as_path()))
            .cloned()
            .collect();
        if sources.is_empty() {
            self.status = Some(Status::Error("the selection is in this folder".to_owned()));
            return;
        }
        let names: BTreeSet<&str> = self.entries.iter().map(|e| e.name.as_str()).collect();
        let replaced = sources
            .iter()
            .filter(|path| {
                path.file_name().map_or(false, |name| {
                    names.contains(name.to_string_lossy().as_ref())
                })
            })
            .count();
        let to = self.host_path(&here);
        let sources: Vec<String> = sources.iter().map(|p| self.host_path(p)).collect();
        let op = if moving {
            Op::Move { sources, to }
        } else {
            Op::Copy { sources, to }
        };
        if replaced > 0 {
            self.mode = Mode::Confirm {
                question: format!(
                    "{} {} here already: replace {}?",
                    replaced,
                    if replaced == 1 { "exists" } else { "exist" },
                    if replaced == 1 { "it" } else { "them" },
                ),
                op,
            };
        } else {
            self.run(op);
        }
    }
    fn ask_to_delete(&mut self) {
        let targets = self.targets();
        if targets.is_empty() {
            return;
        }
        let question = match targets.as_slice() {
            [one] => format!(
                "delete {}?",
                one.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
            many => format!("delete the {} selected?", many.len()),
        };
        let op = Op::Delete(targets.iter().map(|p| self.host_path(p)).collect());
        self.mode = Mode::Confirm { question, op };
    }
    pub fn run(&mut self, op: Op) {
        self.status = Some(Status::Info("working…".to_owned()));
        ops::run(&op, self.platform);
        if matches!(op, Op::Copy { .. } | Op::Move { .. } | Op::Delete(_)) {
            // (nnn clears it once used)
            self.selection.clear();
        }
        if let Op::NewFile(path) | Op::NewFolder(path) | Op::Rename { to: path, .. } = &op {
            self.focus_after_scan = Some(
                Platform::normalize(Path::new(path))
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            );
        }
    }
    /// A command run on the host finished.
    pub fn ran(&mut self, exit_code: Option<i32>, stderr: &[u8], done: String) {
        self.status = Some(if exit_code == Some(0) {
            Status::Info(done)
        } else {
            Status::Error(ops::error_of(exit_code, stderr))
        });
        let focus = self.focus_after_scan.take();
        let cursor = self.context().cursor;
        self.reload();
        self.focus_after_scan = focus;
        self.context_mut().cursor = cursor;
    }
    fn submit_prompt(&mut self, kind: PromptKind, input: &str) {
        let name = input.trim();
        if name.is_empty() {
            return;
        }
        let is_folder = name.ends_with('/') || name.ends_with('\\');
        let name = name.trim_end_matches(['/', '\\']);
        if name.is_empty() || name.contains(['/', '\\']) && kind == PromptKind::Rename {
            self.status = Some(Status::Error("a name, without slashes".to_owned()));
            return;
        }
        let path = self.host_path(&self.path().join(name));
        match kind {
            PromptKind::New if is_folder => self.run(Op::NewFolder(path)),
            PromptKind::New => self.run(Op::NewFile(path)),
            PromptKind::Rename => {
                if let Some(entry) = self.current() {
                    if entry.name != name {
                        let from = self.host_path(&self.full_path(&entry));
                        self.run(Op::Rename { from, to: path });
                    }
                }
            },
        }
    }

    // ---- picking for another plugin ----

    pub fn send_filepick_response(&mut self, path: &Path) {
        let host_path = self.host_path(path);
        match &self.handling_filepick_request_from {
            Some((PipeSource::Plugin(plugin_id), args)) => {
                pipe_message_to_plugin(
                    MessageToPlugin::new("filepicker_result")
                        .with_destination_plugin_id(*plugin_id)
                        .with_args(args.clone())
                        .with_payload(host_path),
                );
                #[cfg(target_family = "wasm")]
                close_self();
            },
            #[allow(unused_variables)]
            Some((PipeSource::Cli(pipe_id), _args)) => {
                #[cfg(target_family = "wasm")]
                cli_pipe_output(pipe_id, &host_path);
                #[cfg(target_family = "wasm")]
                unblock_cli_pipe_input(pipe_id);
                #[cfg(target_family = "wasm")]
                close_self();
            },
            _ => {},
        }
    }

    // ---- keys and the mouse ----

    pub fn handle_key(&mut self, key: KeyWithModifier) -> Outcome {
        let plain = key.has_no_modifiers();
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let typed = |c: char| key.bare_key == BareKey::Char(c) && (plain || shift);
        match self.mode.clone() {
            Mode::Help { scroll } => {
                self.mode = match key.bare_key {
                    BareKey::Down | BareKey::Char('j') if plain => {
                        Mode::Help { scroll: scroll + 1 }
                    },
                    BareKey::Up | BareKey::Char('k') if plain => Mode::Help {
                        scroll: scroll.saturating_sub(1),
                    },
                    _ => Mode::Normal,
                };
                return Outcome::Render;
            },
            Mode::Confirm { op, .. } => {
                self.mode = Mode::Normal;
                if typed('y') || (key.bare_key == BareKey::Enter && plain) {
                    self.run(op);
                }
                return Outcome::Render;
            },
            Mode::Prompt { kind, mut input } => {
                match key.bare_key {
                    BareKey::Enter if plain => {
                        self.mode = Mode::Normal;
                        self.submit_prompt(kind, &input);
                        return Outcome::Render;
                    },
                    BareKey::Esc => self.mode = Mode::Normal,
                    BareKey::Backspace if plain => {
                        zellij_tile::graphemes::pop_cluster(&mut input);
                        self.mode = Mode::Prompt { kind, input };
                    },
                    BareKey::Char('u') if ctrl => {
                        self.mode = Mode::Prompt {
                            kind,
                            input: String::new(),
                        }
                    },
                    BareKey::Char(c) if plain || shift => {
                        input.push(c);
                        self.mode = Mode::Prompt { kind, input };
                    },
                    _ => return Outcome::Nothing,
                }
                return Outcome::Render;
            },
            Mode::Filter => {
                match key.bare_key {
                    BareKey::Enter if plain => {
                        self.mode = Mode::Normal;
                        // a single match: go into it (nnn's type-to-nav)
                        let visible = self.visible().len();
                        if visible == 1 && self.current().map_or(false, |e| e.is_dir) {
                            return self.enter();
                        }
                    },
                    BareKey::Esc => {
                        self.mode = Mode::Normal;
                        self.context_mut().filter.clear();
                    },
                    BareKey::Backspace if plain => {
                        if self.context().filter.is_empty() {
                            self.mode = Mode::Normal;
                        } else {
                            zellij_tile::graphemes::pop_cluster(&mut self.context_mut().filter);
                        }
                    },
                    BareKey::Char('u') if ctrl => self.context_mut().filter.clear(),
                    BareKey::Char(c) if plain || shift => self.context_mut().filter.push(c),
                    BareKey::Up | BareKey::Down | BareKey::Right | BareKey::Left => {
                        self.mode = Mode::Normal;
                        return self.handle_key(key);
                    },
                    _ => return Outcome::Nothing,
                }
                let offset = usize::from(self.is_picking());
                self.context_mut().cursor = offset;
                self.clamp_cursor();
                return Outcome::Render;
            },
            Mode::Normal => {},
        }
        self.status = None;
        let count = self.row_count();
        let last = count.saturating_sub(1);
        let page = self.list_rows.max(1);
        let cursor = self.context().cursor;
        let set_cursor = |state: &mut State, cursor: usize| state.context_mut().cursor = cursor;
        match key.bare_key {
            BareKey::Down if plain => set_cursor(self, (cursor + 1).min(last)),
            BareKey::Char('j') if plain => set_cursor(self, (cursor + 1).min(last)),
            BareKey::Char('n') if ctrl => set_cursor(self, (cursor + 1).min(last)),
            BareKey::Up if plain => set_cursor(self, cursor.saturating_sub(1)),
            BareKey::Char('k') if plain => set_cursor(self, cursor.saturating_sub(1)),
            BareKey::Char('p') if ctrl => set_cursor(self, cursor.saturating_sub(1)),
            BareKey::PageDown if plain => set_cursor(self, (cursor + page).min(last)),
            BareKey::Char('d') if ctrl => set_cursor(self, (cursor + page / 2).min(last)),
            BareKey::PageUp if plain => set_cursor(self, cursor.saturating_sub(page)),
            BareKey::Char('u') if ctrl => set_cursor(self, cursor.saturating_sub(page / 2)),
            BareKey::Home if plain => set_cursor(self, 0),
            BareKey::Char('g') if plain => set_cursor(self, 0),
            BareKey::End if plain => set_cursor(self, last),
            _ if typed('G') => set_cursor(self, last),
            BareKey::Enter | BareKey::Right if plain => return self.enter(),
            BareKey::Char('l') if plain => return self.enter(),
            BareKey::Left | BareKey::Backspace if plain => {
                if self.in_drives {
                    return Outcome::Nothing;
                }
                self.go_up();
            },
            BareKey::Char('h') if plain => {
                if !self.in_drives {
                    self.go_up();
                }
            },
            BareKey::Char('e') if plain => {
                if let Some(entry) = self.current().filter(|e| !e.is_dir) {
                    let path = self.full_path(&entry);
                    self.edit(&path);
                }
            },
            BareKey::Char('o') if plain => {
                let path = match self.current() {
                    Some(entry) => self.full_path(&entry),
                    None => self.path().to_path_buf(),
                };
                ops::open_with_default_app(&self.host_path(&path), self.platform);
            },
            BareKey::Char('!') | BareKey::Char('t') if plain || shift => self.open_shell(),
            BareKey::Char('/') if plain => self.mode = Mode::Filter,
            BareKey::Char('.') if plain => {
                self.remember_cursor();
                self.show_hidden = !self.show_hidden;
                if let Some(name) = self.cursor_names.get(self.path()).cloned() {
                    self.focus(&name);
                }
                self.clamp_cursor();
            },
            BareKey::Char('d') if plain => self.detail = !self.detail,
            BareKey::Char('b') if plain => {
                self.contexts_row = !self.contexts_row;
                self.save_settings();
                self.status = Some(Status::Info(
                    if self.contexts_row {
                        "contexts row shown"
                    } else {
                        "contexts row hidden: the folder is in the title"
                    }
                    .to_owned(),
                ));
            },
            BareKey::Char('f') if plain => {
                self.follow_cwd = !self.follow_cwd;
                self.save_settings();
                self.status = Some(Status::Info(
                    if self.follow_cwd {
                        "following the focused terminal's folder"
                    } else {
                        "not following the focused terminal's folder"
                    }
                    .to_owned(),
                ));
                if let Some(terminal) = self.followed_terminal.filter(|_| self.follow_cwd) {
                    self.follow_terminal(terminal);
                }
            },
            BareKey::Char('s') if plain => {
                self.remember_cursor();
                self.sort = self.sort.next();
                if let Some(name) = self.cursor_names.get(self.path()).cloned() {
                    self.focus(&name);
                }
            },
            _ if typed('S') => self.reverse = !self.reverse,
            BareKey::Char(' ') if plain => self.toggle_selected(),
            BareKey::Char('+') if plain || shift => self.toggle_selected(),
            BareKey::Char('a') if plain => self.select_all(false),
            _ if typed('A') => self.select_all(true),
            BareKey::Esc if !self.context().filter.is_empty() => {
                self.context_mut().filter.clear();
                self.clamp_cursor();
            },
            BareKey::Esc if !self.selection.is_empty() => self.selection.clear(),
            BareKey::Esc => return Outcome::Quit,
            BareKey::Char('q') if plain => return Outcome::Quit,
            BareKey::Char('p') if plain => self.paste(false),
            BareKey::Char('v') if plain => self.paste(true),
            BareKey::Char('x') | BareKey::Delete if plain => self.ask_to_delete(),
            BareKey::Char('n') if plain => {
                self.mode = Mode::Prompt {
                    kind: PromptKind::New,
                    input: String::new(),
                }
            },
            BareKey::Char('r') | BareKey::F(2) if plain => {
                if let Some(entry) = self.current() {
                    self.mode = Mode::Prompt {
                        kind: PromptKind::Rename,
                        input: entry.name,
                    };
                }
            },
            BareKey::Char('y') if plain => {
                let paths: Vec<String> = self.targets().iter().map(|p| self.host_path(p)).collect();
                if !paths.is_empty() {
                    copy_to_clipboard(paths.join("\n"));
                    self.status = Some(Status::Info(format!(
                        "copied {} to the clipboard",
                        if paths.len() == 1 {
                            "the path".to_owned()
                        } else {
                            format!("{} paths", paths.len())
                        }
                    )));
                }
            },
            BareKey::Char('~') if plain || shift => match self.home() {
                Some(home) => self.go_to(home, None),
                None => self.status = Some(Status::Error("no home folder known".to_owned())),
            },
            BareKey::Char('-') if plain => {
                if let Some(previous) = self.context().previous.clone() {
                    self.go_to(previous, None);
                }
            },
            BareKey::Char('`') if plain => {
                let root = if self.platform == Platform::Windows {
                    let path = self.path().to_string_lossy().into_owned();
                    PathBuf::from(path.chars().take(2).collect::<String>() + "/")
                } else {
                    PathBuf::from("/")
                };
                self.go_to(root, None);
            },
            BareKey::Char('@') if plain || shift => {
                let start = self.initial_cwd.clone();
                self.go_to(start, None);
            },
            BareKey::Char(c @ '1'..='4') if plain => {
                self.switch_context(c as usize - '1' as usize);
            },
            BareKey::F(5) if plain => self.reload(),
            BareKey::Char('?') | BareKey::F(1) if plain || shift => {
                self.mode = Mode::Help { scroll: 0 }
            },
            _ => return Outcome::Nothing,
        }
        Outcome::Render
    }

    pub fn handle_mouse(&mut self, mouse: Mouse) -> Outcome {
        match mouse {
            Mouse::ScrollDown(_) => self.handle_key(KeyWithModifier::new(BareKey::Down)),
            Mouse::ScrollUp(_) => self.handle_key(KeyWithModifier::new(BareKey::Up)),
            Mouse::LeftClick(line, column) => {
                let Ok(line) = usize::try_from(line) else {
                    return Outcome::Nothing;
                };
                if line == 0 && self.contexts_row {
                    // the contexts, drawn first: " 1  2  3  4 "
                    let index = column / 3;
                    if index < CONTEXTS && self.mode == Mode::Normal {
                        self.switch_context(index);
                        return Outcome::Render;
                    }
                    return Outcome::Nothing;
                }
                if self.mode != Mode::Normal
                    || line < self.list_top
                    || line >= self.list_top + self.list_rows
                {
                    return Outcome::Nothing;
                }
                let row = self.context().scroll + line - self.list_top;
                if row >= self.row_count() {
                    return Outcome::Nothing;
                }
                if row == self.context().cursor {
                    self.enter()
                } else {
                    self.context_mut().cursor = row;
                    Outcome::Render
                }
            },
            _ => Outcome::Nothing,
        }
    }
}

/// Compares names as people sort them: case aside, and numbers by their value ("file2" before
/// "file10").
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut x_digits = String::new();
                while let Some(c) = a.peek().copied().filter(char::is_ascii_digit) {
                    x_digits.push(c);
                    a.next();
                }
                let mut y_digits = String::new();
                while let Some(c) = b.peek().copied().filter(char::is_ascii_digit) {
                    y_digits.push(c);
                    b.next();
                }
                let x_trimmed = x_digits.trim_start_matches('0');
                let y_trimmed = y_digits.trim_start_matches('0');
                let order = x_trimmed
                    .len()
                    .cmp(&y_trimmed.len())
                    .then_with(|| x_trimmed.cmp(y_trimmed));
                if order != Ordering::Equal {
                    return order;
                }
            },
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            },
        }
    }
}


/// Without a trailing slash, but on a root (eg. "C:/" or "/").
pub fn trimmed(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.ends_with(':') {
        path.clone()
    } else {
        PathBuf::from(trimmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: u32, is_plugin: bool, is_focused: bool, is_floating: bool) -> PaneInfo {
        PaneInfo {
            id,
            is_plugin,
            is_focused,
            is_floating,
            is_selectable: true,
            ..Default::default()
        }
    }

    #[test]
    fn the_terminal_last_focused_is_followed_whatever_plugin_is_focused_after() {
        let mut state = State {
            active_tab: Some(0),
            // (not following, so that no folder is asked for in the tests)
            follow_cwd: false,
            ..Default::default()
        };
        let mut manifest = PaneManifest::default();
        manifest
            .panes
            .insert(0, vec![pane(1, false, true, false), pane(7, true, false, true)]);
        state.focus_changed(&manifest);
        assert_eq!(state.followed_terminal, Some(1));
        // this pane (a floating plugin) focused: still terminal 1
        state.floating_visible = true;
        manifest
            .panes
            .insert(0, vec![pane(1, false, true, false), pane(7, true, true, true)]);
        state.focus_changed(&manifest);
        assert_eq!(state.followed_terminal, Some(1));
        // another terminal focused
        state.floating_visible = false;
        manifest.panes.insert(
            0,
            vec![pane(1, false, false, false), pane(2, false, true, false)],
        );
        state.focus_changed(&manifest);
        assert_eq!(state.followed_terminal, Some(2));
        // its folder changes are followed, not those of the others (when following is off,
        // nothing moves)
        assert!(!state.terminal_cwd_changed(1, Path::new("/elsewhere")));
        assert!(!state.terminal_cwd_changed(2, Path::new("/elsewhere")));
    }

    #[test]
    fn the_title_has_the_folder_while_the_contexts_row_is_hidden() {
        let mut state = State::default();
        state.contexts[0].path = PathBuf::from("/home/me/src");
        assert_eq!(state.wanted_title(), "Files: /home/me/src");
        state.contexts_row = true;
        assert_eq!(state.wanted_title(), "Files");
    }

    fn entry(name: &str, is_dir: bool, size: u64) -> Entry {
        Entry {
            name: name.to_owned(),
            is_dir,
            is_symlink: false,
            size,
            modified: None,
        }
    }

    fn state_with(entries: Vec<Entry>) -> State {
        let mut state = State::default();
        state.contexts[0].path = PathBuf::from("/home/me");
        state.entries = entries;
        state
    }

    fn names(state: &State) -> Vec<String> {
        state.visible().iter().map(|e| e.name.clone()).collect()
    }

    #[test]
    fn numbers_sort_by_value() {
        let mut names = vec!["file10", "File2", "file1", "a"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(names, vec!["a", "file1", "File2", "file10"]);
    }

    #[test]
    fn folders_come_first_and_hidden_files_are_hidden() {
        let mut state = state_with(vec![
            entry("b.txt", false, 10),
            entry(".git", true, 0),
            entry("src", true, 0),
            entry("a.rs", false, 300),
        ]);
        assert_eq!(names(&state), vec!["src", "a.rs", "b.txt"]);
        state.show_hidden = true;
        assert_eq!(names(&state), vec![".git", "src", "a.rs", "b.txt"]);
        state.sort = Sort::Size;
        state.show_hidden = false;
        assert_eq!(names(&state), vec!["src", "a.rs", "b.txt"]);
        state.reverse = true;
        assert_eq!(names(&state), vec!["src", "b.txt", "a.rs"]);
    }

    #[test]
    fn the_filter_narrows_the_list() {
        let mut state = state_with(vec![
            entry("Cargo.toml", false, 1),
            entry("cargo.lock", false, 1),
            entry("src", true, 0),
        ]);
        state.handle_key(KeyWithModifier::new(BareKey::Char('/')));
        for c in "CARGO.T".chars() {
            state.handle_key(KeyWithModifier::new(BareKey::Char(c)));
        }
        assert_eq!(names(&state), vec!["Cargo.toml"]);
        state.handle_key(KeyWithModifier::new(BareKey::Esc));
        assert_eq!(names(&state).len(), 3);
    }

    #[test]
    fn the_selection_spans_folders_and_space_moves_down() {
        let mut state = state_with(vec![entry("a", false, 1), entry("b", false, 1)]);
        state.handle_key(KeyWithModifier::new(BareKey::Char(' ')));
        assert_eq!(state.context().cursor, 1);
        assert!(state.selection.contains(Path::new("/home/me/a")));
        state.contexts[0].path = PathBuf::from("/elsewhere");
        state.entries = vec![entry("c", false, 1)];
        state.context_mut().cursor = 0;
        state.handle_key(KeyWithModifier::new(BareKey::Char(' ')));
        assert_eq!(state.selection.len(), 2);
    }

    #[test]
    fn deleting_asks_first() {
        let mut state = state_with(vec![entry("a", false, 1)]);
        state.handle_key(KeyWithModifier::new(BareKey::Char('x')));
        match &state.mode {
            Mode::Confirm { question, op } => {
                assert_eq!(question, "delete a?");
                // (joined with a backslash when the tests run on Windows)
                let Op::Delete(paths) = op else {
                    panic!("expected a delete, got {:?}", op);
                };
                assert_eq!(paths.join("").replace('\\', "/"), "/home/me/a");
            },
            other => panic!("expected a question, got {:?}", other),
        }
        // anything but y keeps it
        state.handle_key(KeyWithModifier::new(BareKey::Char('n')));
        assert_eq!(state.mode, Mode::Normal);
    }

    #[test]
    fn pasting_over_what_is_here_asks_first() {
        let mut state = state_with(vec![entry("a", false, 1)]);
        state.selection.insert(PathBuf::from("/other/a"));
        state.handle_key(KeyWithModifier::new(BareKey::Char('p')));
        assert!(matches!(state.mode, Mode::Confirm { .. }));
    }

    #[test]
    fn a_listing_without_metadata_is_a_change_not_the_folder() {
        let mut state = state_with(vec![entry("a", false, 1)]);
        state.scanned(vec![(PathBuf::from("/host/x"), None)]);
        assert_eq!(names(&state), vec!["a"]);
        let metadata = FileMetadata {
            is_dir: true,
            ..Default::default()
        };
        state.scanned(vec![(PathBuf::from("/host/x"), Some(metadata))]);
        assert_eq!(names(&state), vec!["x"]);
        assert!(state.entries[0].is_dir);
    }

    #[test]
    fn picking_lists_the_folder_itself_first() {
        let mut state = state_with(vec![entry("a", false, 1)]);
        state.handling_filepick_request_from = Some((PipeSource::Keybind, BTreeMap::new()));
        assert_eq!(state.row_count(), 2);
        assert_eq!(state.current(), None);
        state.context_mut().cursor = 1;
        assert_eq!(state.current().map(|e| e.name), Some("a".to_owned()));
    }
}
