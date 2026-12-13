//! Detects the paths of files and folders that exist in the text of terminal panes (the
//! `path_detection` option), so that the `DetectedPath` action can jump to them, open them, `cd`
//! into them, copy them or type them into the command line.
//!
//! Only the lines that are looked at are scanned: the visible ones when a pane renders, and the
//! ones a jump scrolls past. A logical line (a line of output and the rows it wraps into) is
//! scanned again only when its text or the folders its relative paths are looked up in change,
//! and a candidate is looked up on the file system once until the caches expire (so that files
//! created or deleted later are noticed).
//!
//! A relative path is looked up in the folders it may be relative to, the most likely first (see
//! `LineOrigin`): the folder of the header above it in the output of `ls -R`, `Get-ChildItem` or
//! `dir`, the folders in the command line that printed it, the working directory of the shell
//! when that command ran (from the OSC 133 markers around the output, which carry the working
//! directory reported with OSC 7) and the working directory of the shell now. A `file://` OSC 8
//! hyperlink is the path it links to.

use crate::os_input_output::{resolve_command, separate_command_arguments};
use crate::output::{CharacterChunk, HighlightSelection};
use crate::panes::grid::{parse_osc7_path, Osc133MarkerKind};
use crate::panes::link_handler::LinkHandler;
use crate::panes::selection::Selection;
use crate::panes::terminal_character::{AnsiCode, LinkAnchor, TerminalCharacter};
use crate::panes::{Grid, Row};

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use zellij_utils::data::{
    BareKey, ClientId, HighlightLayer, InputMode, KeyModifier, KeyWithModifier, PaletteColor, Style,
};
use zellij_utils::input::actions::SearchDirection;
use zellij_utils::input::command::RunCommand;
use zellij_utils::input::options::PATH_EDITORS;
use zellij_utils::position::Position;

/// How long what was found on the file system is trusted.
const CACHE_LIFETIME: Duration = Duration::from_secs(10);
const MAX_CACHED_LINES: usize = 4096;
const MAX_CACHED_CANDIDATES: usize = 16384;
/// Longer "paths" are not looked up.
const MAX_PATH_LENGTH: usize = 1024;
/// How many rows up from a line the command that printed it (and the folder headers above it)
/// are looked for.
const MAX_ORIGIN_ROWS: usize = 2000;
/// How many folder headers above a line are looked up, the nearest first.
const MAX_HEADERS: usize = 8;
/// How many words of a command line are looked up as folders, and how many of them are kept.
const MAX_COMMAND_WORDS: usize = 64;
const MAX_COMMAND_FOLDERS: usize = 8;
/// Editors that open a window of their own rather than run in a pane.
const GUI_EDITORS: &[&str] = &[
    "code",
    "code-insiders",
    "codium",
    "cursor",
    "windsurf",
    "zed",
    "zeditor",
    "subl",
    "sublime_text",
    "gvim",
    "notepad",
    "notepad++",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathDetectionMode {
    Off,
    /// while the pane is scrolled back or the client is in scroll mode
    Scroll,
    /// always
    Buffer,
}

/// Mirrors the `path_detection` option. Set from the server thread.
static MODE: AtomicU8 = AtomicU8::new(1);
/// Mirrors the `path_editor` option. Set from the server thread.
static EDITOR: Mutex<Option<String>> = Mutex::new(None);
/// The clients choosing a path by its tag (see `Grid::start_path_hints`), and the terminal pane
/// they choose in: their keys go to that pane rather than to their keybindings.
static HINTING: Mutex<BTreeMap<ClientId, u32>> = Mutex::new(BTreeMap::new());
/// What tags are made of, the easiest to type first.
const HINT_CHARACTERS: &str = "asdfghjklqwertyuiopzxcvbnm1234567890";
/// The clients whose mouse pointer was turned into a hand (with OSC 22) over a detected path.
static POINTING: Mutex<BTreeSet<ClientId>> = Mutex::new(BTreeSet::new());
/// OSC 22: the hand pointer, and back to the terminal's own one.
const POINTER_HAND: &str = "\u{1b}]22;pointer\u{1b}\\";
const POINTER_RESET: &str = "\u{1b}]22;\u{1b}\\";
/// The working directory of the shell of each terminal pane, kept by the pty thread.
static CWDS: OnceLock<Mutex<HashMap<u32, PathBuf>>> = OnceLock::new();

pub fn configure(path_detection: Option<&str>, path_editor: Option<String>) {
    let mode = match path_detection {
        Some("off") => 0,
        Some("buffer") => 2,
        // "scroll" is the default
        _ => 1,
    };
    MODE.store(mode, Ordering::Relaxed);
    if let Ok(mut editor) = EDITOR.lock() {
        *editor = path_editor;
    }
}

/// The OSC 22 sequence to send `client_id` for its pointer to be a hand (`over_path`) or not, if
/// that is not what it already is.
pub fn pointer_change(client_id: ClientId, over_path: bool) -> Option<&'static str> {
    let mut pointing = POINTING.lock().ok()?;
    let was_over_path = pointing.contains(&client_id);
    if over_path == was_over_path {
        return None;
    }
    if over_path {
        pointing.insert(client_id);
        Some(POINTER_HAND)
    } else {
        pointing.remove(&client_id);
        Some(POINTER_RESET)
    }
}

pub fn mode() -> PathDetectionMode {
    match MODE.load(Ordering::Relaxed) {
        1 => PathDetectionMode::Scroll,
        2 => PathDetectionMode::Buffer,
        _ => PathDetectionMode::Off,
    }
}

fn cwds() -> &'static Mutex<HashMap<u32, PathBuf>> {
    CWDS.get_or_init(Default::default)
}

/// The working directory of the shell of the terminal pane `terminal_id` is `cwd`.
pub fn cwd_changed(terminal_id: u32, cwd: PathBuf) {
    if let Ok(mut cwds) = cwds().lock() {
        cwds.insert(terminal_id, cwd);
    }
}

pub fn terminal_closed(terminal_id: u32) {
    if let Ok(mut cwds) = cwds().lock() {
        cwds.remove(&terminal_id);
    }
}

pub fn terminal_cwd(terminal_id: u32) -> Option<PathBuf> {
    cwds().lock().ok()?.get(&terminal_id).cloned()
}

/// `client_id` chooses a path by its tag in the terminal pane `terminal_id` (or not anymore,
/// with None).
pub fn set_hinting(client_id: ClientId, terminal_id: Option<u32>) {
    if let Ok(mut hinting) = HINTING.lock() {
        match terminal_id {
            Some(terminal_id) => hinting.insert(client_id, terminal_id),
            None => hinting.remove(&client_id),
        };
    }
}

/// The terminal pane `client_id` chooses a path in by its tag, if it does.
pub fn hinting_in(client_id: ClientId) -> Option<u32> {
    HINTING.lock().ok()?.get(&client_id).copied()
}

/// What a key did while choosing a path by its tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintOutcome {
    /// still choosing
    Hinting,
    /// the path whose tag was typed is selected
    Chosen,
    /// the tags are gone
    Cancelled,
}

/// The tags of `count` paths: as short as they can be, all of the same length (so that none is
/// the start of another), and starting with different characters as far as they go.
fn hint_tags(count: usize) -> Vec<String> {
    let symbols: Vec<char> = HINT_CHARACTERS.chars().collect();
    let mut length = 1;
    let mut capacity = symbols.len();
    while capacity < count {
        length += 1;
        capacity *= symbols.len();
    }
    (0..count)
        .map(|index| {
            let mut rest = index;
            (0..length)
                .map(|_| {
                    let symbol = symbols[rest % symbols.len()];
                    rest /= symbols.len();
                    symbol
                })
                .collect()
        })
        .collect()
}

/// Puts `tag` over the characters of `chunk` (part of a row of a pane) from the column (of the
/// whole screen) `column` on, keeping their styles. A wide character it covers part of is
/// replaced by spaces, so that the rest of the row stays where it is.
pub(crate) fn overlay_tag(chunk: &mut CharacterChunk, column: usize, tag: &str) {
    let tag: Vec<char> = tag.chars().collect();
    let (start, end) = (column, column + tag.len());
    let mut x = chunk.x;
    let mut characters = Vec::with_capacity(chunk.terminal_characters.len() + tag.len());
    for character in chunk.terminal_characters.drain(..) {
        let width = character.width();
        if width == 0 {
            // (a combining character, of the one before it)
            if !(start <= x && x < end) {
                characters.push(character);
            }
            continue;
        }
        if x < end && start < x + width {
            for column in x..x + width {
                let c = if start <= column && column < end {
                    tag[column - start]
                } else {
                    ' '
                };
                characters.push(TerminalCharacter::new_singlewidth_styled(
                    c,
                    character.styles.clone(),
                ));
            }
        } else {
            characters.push(character);
        }
        x += width;
    }
    chunk.terminal_characters = characters;
}

/// A file or folder that exists, found in the text of a pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedPath {
    /// absolute, without `.` and `..`
    pub path: PathBuf,
    pub is_dir: bool,
    /// from a `path:line:column` (or `path(line,column)`) suffix
    pub line: Option<usize>,
    pub column: Option<usize>,
}

/// Choosing a path by its tag: the paths in the viewport with their tags, and what was typed of
/// a tag so far.
#[derive(Clone, Debug)]
struct Hints {
    paths: Vec<(String, Selection, DetectedPath)>,
    typed: String,
}

/// A detected path in the text of a logical line, by byte offsets (the end is exclusive).
#[derive(Clone, Debug)]
struct Hit {
    start: usize,
    end: usize,
    path: DetectedPath,
}

#[derive(Clone, Debug)]
pub struct PathDetector {
    /// the working directory of the pane's shell now (see `terminal_cwd`)
    cwd: Option<Rc<PathBuf>>,
    /// the last working directory the shell reported with OSC 7, which the OSC 133 markers
    /// written after it carry
    reported_cwd: Option<Rc<PathBuf>>,
    /// absolute path -> whether it is a folder, None if it does not exist
    candidates: HashMap<PathBuf, Option<bool>>,
    /// the folders relative paths are looked up in -> the text of a logical line -> the paths in
    /// it
    lines: HashMap<Rc<[PathBuf]>, HashMap<String, Rc<Vec<Hit>>>>,
    /// how many logical lines `lines` has
    cached_lines: usize,
    caches_created_at: Instant,
    in_scroll_mode: bool,
    /// the path jumped to, in viewport coordinates
    selected: Option<(Selection, DetectedPath)>,
    hints: Option<Hints>,
}

impl Default for PathDetector {
    fn default() -> Self {
        PathDetector {
            cwd: None,
            reported_cwd: None,
            candidates: HashMap::new(),
            lines: HashMap::new(),
            cached_lines: 0,
            caches_created_at: Instant::now(),
            in_scroll_mode: false,
            selected: None,
            hints: None,
        }
    }
}

impl PathDetector {
    fn expire_caches(&mut self) {
        if self.caches_created_at.elapsed() > CACHE_LIFETIME {
            self.candidates.clear();
            self.lines.clear();
            self.cached_lines = 0;
            self.caches_created_at = Instant::now();
        }
    }
    /// The paths in `text`, relative ones looked up in `bases`.
    fn hits_in(&mut self, text: &str, bases: &[PathBuf]) -> Rc<Vec<Hit>> {
        self.expire_caches();
        if let Some(hits) = self.lines.get(bases).and_then(|lines| lines.get(text)) {
            return hits.clone();
        }
        let hits = Rc::new(scan_line(text, bases, &mut self.candidates));
        if self.cached_lines >= MAX_CACHED_LINES {
            self.lines.clear();
            self.cached_lines = 0;
        }
        self.lines
            .entry(Rc::from(bases))
            .or_default()
            .insert(text.to_owned(), hits.clone());
        self.cached_lines += 1;
        hits
    }
    /// The shell reported its working directory with OSC 7.
    pub(crate) fn shell_reported_cwd(&mut self, cwd: &Path) {
        // (eg. /c/Users from Git Bash)
        if let Some(cwd) = resolve(&cwd.to_string_lossy(), None) {
            self.reported_cwd = Some(Rc::new(cwd));
        }
    }
    /// The working directory of the shell, for an OSC 133 marker written now.
    pub(crate) fn shell_cwd(&self) -> Option<Rc<PathBuf>> {
        self.reported_cwd.clone().or_else(|| self.cwd.clone())
    }
    /// The viewport moved `lines` rows down (eg. scrolling up).
    pub fn move_down(&mut self, lines: usize) {
        let hints = self
            .hints
            .iter_mut()
            .flat_map(|hints| hints.paths.iter_mut());
        for selection in self
            .selected
            .iter_mut()
            .map(|(selection, _)| selection)
            .chain(hints.map(|(_, selection, _)| selection))
        {
            selection.move_down(lines);
        }
    }
    /// The viewport moved `lines` rows up (eg. scrolling down).
    pub fn move_up(&mut self, lines: usize) {
        let hints = self
            .hints
            .iter_mut()
            .flat_map(|hints| hints.paths.iter_mut());
        for selection in self
            .selected
            .iter_mut()
            .map(|(selection, _)| selection)
            .chain(hints.map(|(_, selection, _)| selection))
        {
            selection.move_up(lines);
        }
    }
}

impl Grid {
    /// Whether the detected paths are highlighted in this pane right now.
    pub fn path_detection_is_active(&self) -> bool {
        let scrolling = self.is_scrolled
            || self.detected_paths.in_scroll_mode
            || self.detected_paths.selected.is_some()
            || self.detected_paths.hints.is_some();
        match mode() {
            PathDetectionMode::Off => false,
            PathDetectionMode::Scroll => scrolling,
            // (the app in the alternate screen draws its own paths)
            PathDetectionMode::Buffer => scrolling || !self.is_alternate_mode_active(),
        }
    }
    pub fn set_path_detection_cwd(&mut self, cwd: Option<PathBuf>) {
        if self.detected_paths.cwd.as_deref() != cwd.as_ref() {
            self.detected_paths.cwd = cwd.map(Rc::new);
            // relative paths can now be other files
            if self.path_detection_is_active() {
                self.output_buffer.update_all_lines();
            }
        }
    }
    pub fn set_in_scroll_mode(&mut self, in_scroll_mode: bool) {
        if mode() == PathDetectionMode::Off || self.detected_paths.in_scroll_mode == in_scroll_mode
        {
            return;
        }
        self.detected_paths.in_scroll_mode = in_scroll_mode;
        self.output_buffer.update_all_lines();
    }
    /// Forgets the path jumped to, the tags of the paths, and that the client is in scroll mode.
    pub fn clear_detected_paths(&mut self) {
        let had_selection = self.detected_paths.selected.take().is_some();
        let had_hints = self.detected_paths.hints.take().is_some();
        let was_in_scroll_mode = std::mem::take(&mut self.detected_paths.in_scroll_mode);
        if had_selection || had_hints || was_in_scroll_mode {
            self.output_buffer.update_all_lines();
        }
    }
    /// How the detected paths in the viewport are highlighted: the selected one like the active
    /// search result, the others underlined.
    pub(crate) fn detected_path_highlights(&mut self, style: &Style) -> Vec<HighlightSelection> {
        if !self.path_detection_is_active() {
            return vec![];
        }
        let visible = self.visible_detected_paths();
        self.unselect_detected_path_if_gone(&visible);
        let selected = self.detected_paths.selected.as_ref().map(|(s, _)| *s);
        let ansi = |color: PaletteColor| match color {
            PaletteColor::Rgb(rgb) => AnsiCode::RgbCode(rgb),
            PaletteColor::EightBit(col) => AnsiCode::ColorIndex(col),
        };
        visible
            .into_iter()
            .map(|(selection, _)| {
                if Some(selection) == selected {
                    HighlightSelection {
                        selection,
                        bg: Some(ansi(style.colors.text_unselected.emphasis_0)),
                        fg: Some(ansi(style.colors.text_unselected.background)),
                        bold: false,
                        italic: false,
                        underline: false,
                        layer: HighlightLayer::ActionFeedback,
                    }
                } else {
                    HighlightSelection {
                        selection,
                        bg: None,
                        fg: None,
                        bold: false,
                        italic: false,
                        underline: true,
                        layer: HighlightLayer::Hint,
                    }
                }
            })
            .collect()
    }
    /// The path jumped to, or else the last one in the viewport above the prompt (the most
    /// recent output).
    pub fn detected_path(&mut self) -> Option<DetectedPath> {
        if mode() == PathDetectionMode::Off {
            return None;
        }
        let visible = self.visible_detected_paths();
        self.unselect_detected_path_if_gone(&visible);
        self.detected_paths
            .selected
            .as_ref()
            .map(|(_, path)| path.clone())
            .or_else(|| {
                visible
                    .iter()
                    .rev()
                    .find(|(selection, _)| !self.is_on_prompt_line(selection))
                    .map(|(_, path)| path.clone())
            })
    }
    /// The path jumped to (with `move_to_detected_path` or a tag), if it is still in the
    /// viewport.
    pub fn selected_detected_path(&mut self) -> Option<DetectedPath> {
        if mode() == PathDetectionMode::Off {
            return None;
        }
        let visible = self.visible_detected_paths();
        self.unselect_detected_path_if_gone(&visible);
        self.detected_paths
            .selected
            .as_ref()
            .map(|(_, path)| path.clone())
    }
    /// Shows a tag on each path in the viewport, to choose one by typing its tag (see
    /// `path_hint_key`). Returns whether there are any.
    pub fn start_path_hints(&mut self) -> bool {
        if mode() == PathDetectionMode::Off {
            return false;
        }
        let visible = self.visible_detected_paths();
        self.detected_paths.hints = None;
        if visible.is_empty() {
            self.output_buffer.update_all_lines();
            return false;
        }
        let tags = hint_tags(visible.len());
        self.detected_paths.selected = None;
        self.detected_paths.hints = Some(Hints {
            paths: tags
                .into_iter()
                .zip(visible)
                .map(|(tag, (selection, path))| (tag, selection, path))
                .collect(),
            typed: String::new(),
        });
        self.output_buffer.update_all_lines();
        true
    }
    pub fn is_hinting(&self) -> bool {
        self.detected_paths.hints.is_some()
    }
    pub fn cancel_path_hints(&mut self) {
        if self.detected_paths.hints.take().is_some() {
            self.output_buffer.update_all_lines();
        }
    }
    /// A key typed while choosing a path by its tag: a character of a tag (others are ignored),
    /// Backspace, Enter (the first path whose tag starts with what was typed) or anything else,
    /// which cancels.
    pub fn path_hint_key(&mut self, key: &KeyWithModifier) -> HintOutcome {
        let Some(hints) = self.detected_paths.hints.as_mut() else {
            return HintOutcome::Cancelled;
        };
        let is_plain = key.has_no_modifiers() || key.has_modifiers(&[KeyModifier::Shift]);
        let chosen = match key.bare_key {
            BareKey::Backspace if key.has_no_modifiers() => {
                hints.typed.pop();
                None
            },
            BareKey::Char(c) if is_plain => {
                let typed = format!("{}{}", hints.typed, c.to_ascii_lowercase());
                if hints
                    .paths
                    .iter()
                    .any(|(tag, _, _)| tag.starts_with(&typed))
                {
                    hints.typed = typed;
                }
                hints.paths.iter().find(|(tag, _, _)| *tag == hints.typed)
            },
            BareKey::Enter if key.has_no_modifiers() => hints
                .paths
                .iter()
                .find(|(tag, _, _)| tag.starts_with(&hints.typed)),
            _ => {
                self.cancel_path_hints();
                return HintOutcome::Cancelled;
            },
        };
        let outcome = match chosen {
            Some((_, selection, path)) => {
                self.detected_paths.selected = Some((*selection, path.clone()));
                self.detected_paths.hints = None;
                HintOutcome::Chosen
            },
            None => HintOutcome::Hinting,
        };
        self.output_buffer.update_all_lines();
        outcome
    }
    /// The tags to show while choosing a path by its tag: the rest of the ones that start with
    /// what was typed, where their paths start.
    pub(crate) fn path_hint_tags(&self) -> Vec<(Position, String)> {
        let Some(hints) = &self.detected_paths.hints else {
            return vec![];
        };
        hints
            .paths
            .iter()
            .filter(|(tag, _, _)| tag.starts_with(&hints.typed))
            .map(|(tag, selection, _)| (selection.start, tag[hints.typed.len()..].to_owned()))
            .collect()
    }
    /// The detected path at `position` (in the viewport), if there is one there.
    pub fn detected_path_at(&mut self, position: &Position) -> Option<DetectedPath> {
        if mode() == PathDetectionMode::Off || position.line() < 0 {
            return None;
        }
        let row = position.line() as usize;
        let column = position.column();
        self.detected_paths_in_logical_line(row)
            .into_iter()
            .find(|(selection, _)| selection.contains(row, column))
            .map(|(_, path)| path)
    }
    /// Selects the next detected path in `direction` from the selected one (or from the bottom
    /// of the viewport going up, and its top going down), scrolling until one is found. Returns
    /// whether one was.
    pub fn move_to_detected_path(&mut self, direction: SearchDirection) -> bool {
        if mode() == PathDetectionMode::Off {
            return false;
        }
        let visible = self.visible_detected_paths();
        self.unselect_detected_path_if_gone(&visible);
        let next = match direction {
            SearchDirection::Up => visible
                .into_iter()
                .rev()
                .find(|(selection, _)| self.is_before_selected(selection)),
            SearchDirection::Down => visible
                .into_iter()
                .find(|(selection, _)| self.is_after_selected(selection)),
        };
        if let Some(next) = next {
            let end_line = next.0.end.line();
            self.select_detected_path(next);
            self.scroll_to_show_rows_until(end_line);
            return true;
        }
        // scroll one row at a time, scanning the line that comes into view
        let mut rows_scrolled = 0;
        let next = loop {
            match direction {
                SearchDirection::Up => {
                    if self.lines_above.is_empty() {
                        break None;
                    }
                    self.scroll_up_one_line();
                    rows_scrolled += 1;
                    // the rows below the top one were scanned already: wait for the line to
                    // start (its first rows were cut off until now)
                    if !self.viewport.front().map_or(false, |row| row.is_canonical) {
                        continue;
                    }
                    let next = self
                        .detected_paths_in_logical_line(0)
                        .into_iter()
                        .rev()
                        .find(|(selection, _)| self.is_before_selected(selection));
                    if next.is_some() {
                        break next;
                    }
                },
                SearchDirection::Down => {
                    if self.lines_below.is_empty() || self.viewport.is_empty() {
                        break None;
                    }
                    self.scroll_down_one_line();
                    rows_scrolled += 1;
                    let last_row = self.viewport.len().saturating_sub(1);
                    let next = self
                        .detected_paths_in_logical_line(last_row)
                        .into_iter()
                        .find(|(selection, _)| {
                            selection.start.line() == last_row as isize
                                && self.is_after_selected(selection)
                        });
                    if next.is_some() {
                        break next;
                    }
                },
            }
        };
        match next {
            Some(next) => {
                let end_line = next.0.end.line();
                self.select_detected_path(next);
                self.scroll_to_show_rows_until(end_line);
                true
            },
            None => {
                // nothing more that way, go back to where we were
                for _ in 0..rows_scrolled {
                    match direction {
                        SearchDirection::Up => self.scroll_down_one_line(),
                        SearchDirection::Down => self.scroll_up_one_line(),
                    };
                }
                false
            },
        }
    }
    /// Scrolls down so that viewport row `end_line` (the last row of the selected path, which
    /// may wrap below the viewport) is shown with a row below it: the bottom row of the pane can
    /// be covered by the bar shown in scroll mode.
    fn scroll_to_show_rows_until(&mut self, end_line: isize) {
        let last_row = self.viewport.len() as isize - 1;
        let rows = end_line - last_row + 1;
        if rows > 0 && (rows as usize) < self.height {
            for _ in 0..rows {
                if self.lines_below.is_empty() {
                    break;
                }
                self.scroll_down_one_line();
            }
        }
        self.output_buffer.update_all_lines();
    }
    fn select_detected_path(&mut self, path: (Selection, DetectedPath)) {
        self.detected_paths.selected = Some(path);
        self.output_buffer.update_all_lines();
    }
    fn is_before_selected(&self, selection: &Selection) -> bool {
        match &self.detected_paths.selected {
            Some((selected, _)) => selection.start < selected.start,
            // going up from the bottom starts above the prompt
            None => !self.is_on_prompt_line(selection),
        }
    }
    /// Whether `selection` is on the line of the cursor (usually the shell's prompt, with the
    /// working directory in it) or below it, while not scrolled back.
    fn is_on_prompt_line(&self, selection: &Selection) -> bool {
        if self.is_scrolled || self.is_alternate_mode_active() {
            return false;
        }
        match self.cursor_coordinates() {
            Some((_, cursor_y, _)) => selection.start.line() >= cursor_y as isize,
            None => false,
        }
    }
    fn is_after_selected(&self, selection: &Selection) -> bool {
        match &self.detected_paths.selected {
            Some((selected, _)) => selection.start > selected.start,
            None => true,
        }
    }
    /// The selected path scrolled out of view, or its line changed.
    fn unselect_detected_path_if_gone(&mut self, visible: &[(Selection, DetectedPath)]) {
        if let Some(selected) = &self.detected_paths.selected {
            if !visible.contains(selected) {
                self.detected_paths.selected = None;
                self.output_buffer.update_all_lines();
            }
        }
    }
    /// The detected paths that start in the viewport, top to bottom.
    fn visible_detected_paths(&mut self) -> Vec<(Selection, DetectedPath)> {
        let mut paths = vec![];
        let mut row = 0;
        while row < self.viewport.len() {
            let Some((first_row, row_count, line_paths)) = self.detected_paths_in_line_of(row)
            else {
                break;
            };
            paths.extend(line_paths);
            row = first_row + row_count;
        }
        paths
    }
    /// The detected paths that start in the viewport, in the logical line `row` is part of.
    fn detected_paths_in_logical_line(&mut self, row: usize) -> Vec<(Selection, DetectedPath)> {
        self.detected_paths_in_line_of(row)
            .map(|(_, _, paths)| paths)
            .unwrap_or_default()
    }
    /// The first viewport row of the logical line `row` is part of, how many rows it has, and
    /// the detected paths that start in the viewport in it.
    fn detected_paths_in_line_of(
        &mut self,
        row: usize,
    ) -> Option<(usize, usize, Vec<(Selection, DetectedPath)>)> {
        let (first_row, row_count) = logical_line_rows(&self.viewport, &self.lines_below, row)
            .map(|(first_row, rows)| (first_row, rows.len()))?;
        let bases = self.path_bases(first_row, row_count);
        let (_, rows) = logical_line_rows(&self.viewport, &self.lines_below, row)?;
        let paths = detected_paths_in(
            &mut self.detected_paths,
            &self.link_handler.borrow(),
            &bases,
            first_row,
            &rows,
            self.viewport.len(),
        );
        Some((first_row, row_count, paths))
    }
    /// The folders relative paths in the logical line that starts at viewport row `first_row`
    /// (and has `row_count` rows) are looked up in, the most likely first.
    fn path_bases(&mut self, first_row: usize, row_count: usize) -> Vec<PathBuf> {
        let origin = self.line_origin(first_row as isize, row_count);
        let cwd = self.detected_paths.cwd.clone();
        self.detected_paths.expire_caches();
        origin.bases(cwd.as_deref(), &mut self.detected_paths.candidates)
    }
    /// What is known of where the logical line that starts at `first_line` (and has
    /// `row_count` rows) came from, found by going up from it to the OSC 133 markers of the
    /// command that printed it (past the folder headers on the way).
    fn line_origin(&self, first_line: isize, row_count: usize) -> LineOrigin {
        let mut origin = LineOrigin::default();
        let last_line = first_line + row_count.max(1) as isize - 1;
        let top_line = -(self.lines_above.len() as isize);
        let lowest_line = (last_line - MAX_ORIGIN_ROWS as isize).max(top_line);
        // the line can start above the viewport: its rows there are its own too
        let mut in_own_line_above = self
            .row_at(first_line)
            .map_or(false, |row| !row.is_canonical);
        // where the output of the command starts (its OSC 133 C marker)
        let mut output_start: Option<(isize, usize)> = None;
        let mut line = last_line;
        while line >= lowest_line {
            let Some(row) = self.row_at(line) else {
                line -= 1;
                continue;
            };
            let is_own_line = line >= first_line || in_own_line_above;
            if line < first_line && in_own_line_above && row.is_canonical {
                in_own_line_above = false;
            }
            if !is_own_line && output_start.is_none() && row.is_canonical {
                if origin.headers.len() < MAX_HEADERS && may_be_directory_header(row) {
                    if let Some(header) = directory_header(&self.logical_line_text(line)) {
                        origin.headers.push(header.to_owned());
                    }
                }
                if !self.osc133_markers_seen && origin.headers.len() >= MAX_HEADERS {
                    break;
                }
            }
            for marker in row.osc133_markers().iter().rev() {
                match (output_start, marker.kind) {
                    (None, Osc133MarkerKind::Output) => {
                        output_start = Some((line, marker.column));
                        origin.cwd = marker.cwd.clone();
                    },
                    (None, Osc133MarkerKind::Input) => {
                        origin.cwd = marker.cwd.clone();
                        if is_own_line {
                            // the line is the command line: it was typed in the cwd only
                            origin.headers.clear();
                        } else {
                            // the output of a shell that does not mark where it starts
                            let end_line = self.last_line_of_logical_line(line);
                            origin.command = Some(
                                self.text_between((line, marker.column), (end_line, usize::MAX)),
                            );
                        }
                        return origin;
                    },
                    (None, _) => {
                        origin.cwd = marker.cwd.clone();
                        return origin;
                    },
                    (Some(output_start), Osc133MarkerKind::Input) => {
                        origin.command =
                            Some(self.text_between((line, marker.column), output_start));
                        return origin;
                    },
                    // a command line that was not marked
                    (Some(_), _) => return origin,
                }
            }
            line -= 1;
        }
        origin
    }
    /// The text of the logical line that starts at `line`.
    fn logical_line_text(&self, line: isize) -> String {
        self.text_between(
            (line, 0),
            (self.last_line_of_logical_line(line), usize::MAX),
        )
    }
    fn last_line_of_logical_line(&self, line: isize) -> isize {
        let mut last_line = line;
        while self
            .row_at(last_line + 1)
            .map_or(false, |row| !row.is_canonical)
        {
            last_line += 1;
        }
        last_line
    }
    /// The text from `from` to `to` (line and column, the end excluded), with a newline
    /// between logical lines.
    fn text_between(&self, from: (isize, usize), to: (isize, usize)) -> String {
        let mut text = String::new();
        for line in from.0..=to.0 {
            let Some(row) = self.row_at(line) else {
                continue;
            };
            if line > from.0 && row.is_canonical {
                text.push('\n');
            }
            let mut column = 0;
            for character in row.columns.iter() {
                let after_start = line > from.0 || column >= from.1;
                let before_end = line < to.0 || column < to.1;
                if after_start && before_end {
                    text.push(character.character);
                }
                column += character.width();
            }
        }
        text
    }
}

/// What is known of where a line of a pane came from, to look up the relative paths in it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LineOrigin {
    /// the working directory of the shell when the command that printed the line ran
    cwd: Option<Rc<PathBuf>>,
    /// that command line
    command: Option<String>,
    /// the folders of the headers above the line in the output of the command, the nearest
    /// first: `src:` (`ls -R`, or `ls` of several folders), `Directory: C:\src`
    /// (`Get-ChildItem`) or `Directory of C:\src` (`dir`)
    headers: Vec<String>,
}

impl LineOrigin {
    /// The folders relative paths in the line are looked up in, the most likely first: the
    /// folder of the nearest header, the folders in the command line, the working directory
    /// of the command and the working directory `cwd` of the shell now.
    fn bases(
        &self,
        cwd: Option<&PathBuf>,
        candidates: &mut HashMap<PathBuf, Option<bool>>,
    ) -> Vec<PathBuf> {
        let command_cwd = self.cwd.as_deref().or(cwd).map(PathBuf::as_path);
        let mut bases: Vec<PathBuf> = vec![];
        if let Some(header) = self
            .headers
            .iter()
            .find_map(|header| existing_folder(header, command_cwd, candidates))
        {
            bases.push(header);
        }
        if let Some(command) = &self.command {
            let folders = command_words(command)
                .iter()
                .take(MAX_COMMAND_WORDS)
                .filter_map(|word| existing_folder(word, command_cwd, candidates))
                .take(MAX_COMMAND_FOLDERS)
                .collect::<Vec<_>>();
            bases.extend(folders);
        }
        bases.extend(command_cwd.map(Path::to_path_buf));
        bases.extend(cwd.cloned());
        let mut seen = Vec::with_capacity(bases.len());
        bases.retain(|base| {
            let is_new = !seen.contains(base);
            seen.push(base.clone());
            is_new
        });
        bases
    }
}

/// The folder `text` is in `cwd`, if it is one that exists.
fn existing_folder(
    text: &str,
    cwd: Option<&Path>,
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Option<PathBuf> {
    // (network paths can take long to look up)
    if text.is_empty()
        || text.len() > MAX_PATH_LENGTH
        || text.contains("://")
        || text.starts_with("\\\\")
        || text.starts_with("//")
    {
        return None;
    }
    let folder = resolve(text, cwd)?;
    (exists(&folder, candidates) == Some(true)).then_some(folder)
}

/// The words of a command line that can be folders: its words without their quotes, the
/// value of `--option=value`, and the folder of a glob (`src/` of `src/*.rs`), but no options.
fn command_words(command: &str) -> Vec<String> {
    let mut words = vec![];
    let mut word = String::new();
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '<' | '>') => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            },
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
        .into_iter()
        .filter_map(|word| {
            let word = match word.split_once('=') {
                Some((_, value)) => value.to_owned(),
                None => word,
            };
            if word.starts_with('-') {
                return None;
            }
            match word.find(['*', '?', '[', '{']) {
                Some(glob) => {
                    let folder_end = word[..glob].rfind(['/', '\\'])? + 1;
                    Some(word[..folder_end].to_owned())
                },
                None => Some(word),
            }
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether `row` can be a folder header (see `directory_header`), without reading all of it.
fn may_be_directory_header(row: &Row) -> bool {
    let is_blank = |c: &&TerminalCharacter| c.character == ' ';
    let last = row.columns.iter().rev().find(|c| !is_blank(c));
    let first = row.columns.iter().find(|c| !is_blank(c));
    last.map_or(false, |c| c.character == ':') || first.map_or(false, |c| c.character == 'D')
}

/// The folder of a header line in the output of `ls -R` (or `ls` of several folders):
/// `src/foo:`, `Get-ChildItem`: `Directory: C:\src`, or `dir`: `Directory of C:\src`.
fn directory_header(text: &str) -> Option<&str> {
    let text = text.trim();
    if let Some(folder) = text
        .strip_prefix("Directory:")
        .or_else(|| text.strip_prefix("Directory of "))
    {
        return Some(folder.trim()).filter(|folder| !folder.is_empty());
    }
    let folder = text.strip_suffix(':')?;
    // not eg. "error: expected one of:"
    (!folder.is_empty() && !folder.contains(": ") && !folder.ends_with(':')).then_some(folder)
}

/// The rows of the logical line that viewport row `row` is part of, and the index of the first
/// one in the viewport. Its rows above the viewport are left out, the ones below it are not (so
/// that a path wrapping past the bottom of the viewport is found whole).
fn logical_line_rows<'a>(
    viewport: &'a VecDeque<Row>,
    lines_below: &'a VecDeque<Row>,
    row: usize,
) -> Option<(usize, Vec<&'a Row>)> {
    if row >= viewport.len() {
        return None;
    }
    let mut first_row = row;
    while first_row > 0 && !viewport[first_row].is_canonical {
        first_row -= 1;
    }
    let mut rows = vec![&viewport[first_row]];
    let mut next = first_row + 1;
    loop {
        let next_row = if next < viewport.len() {
            viewport.get(next)
        } else {
            lines_below.get(next - viewport.len())
        };
        match next_row {
            Some(next_row) if !next_row.is_canonical => {
                rows.push(next_row);
                next += 1;
            },
            _ => break,
        }
    }
    Some((first_row, rows))
}

/// The detected paths in the logical line made of `rows` (the first of which is viewport row
/// `first_row`) that start in the viewport, relative ones looked up in `bases`.
fn detected_paths_in(
    detector: &mut PathDetector,
    links: &LinkHandler,
    bases: &[PathBuf],
    first_row: usize,
    rows: &[&Row],
    viewport_height: usize,
) -> Vec<(Selection, DetectedPath)> {
    let mut text = String::new();
    let mut row_starts = Vec::with_capacity(rows.len());
    // the byte ranges of the text of OSC 8 hyperlinks, and their indices in `links`
    let mut link_spans: Vec<(usize, usize, u16)> = vec![];
    for row in rows {
        row_starts.push(text.len());
        for character in row.columns.iter() {
            let start = text.len();
            text.push(character.character);
            if let Some(LinkAnchor::Start(index)) = character.styles.link_anchor {
                match link_spans.last_mut() {
                    Some((_, end, last_index)) if *end == start && *last_index == index => {
                        *end = text.len();
                    },
                    _ => link_spans.push((start, text.len(), index)),
                }
            }
        }
    }
    let mut hits = detector.hits_in(&text, bases);
    if !link_spans.is_empty() {
        let link_hits: Vec<Hit> = link_spans
            .into_iter()
            .filter_map(|(start, end, index)| {
                file_link_hit(
                    &text,
                    start,
                    end,
                    links.uri(Some(LinkAnchor::Start(index)))?,
                    &mut detector.candidates,
                )
            })
            .collect();
        if !link_hits.is_empty() {
            // a link is the path it links to, whatever its text is
            let mut merged: Vec<Hit> = hits
                .iter()
                .filter(|hit| {
                    !link_hits
                        .iter()
                        .any(|link| hit.start < link.end && link.start < hit.end)
                })
                .cloned()
                .collect();
            merged.extend(link_hits);
            merged.sort_by_key(|hit| hit.start);
            hits = Rc::new(merged);
        }
    }
    hits.iter()
        .filter_map(|hit| {
            let start = position_of_byte(hit.start, first_row, rows, &row_starts);
            if start.line() >= viewport_height as isize {
                return None;
            }
            let end = position_of_byte(hit.end, first_row, rows, &row_starts);
            let mut selection = Selection::default();
            selection.start(start);
            selection.end(end);
            Some((selection, hit.path.clone()))
        })
        .collect()
}

/// The viewport position of the character at byte `offset` of the text of a logical line.
fn position_of_byte(
    offset: usize,
    first_row: usize,
    rows: &[&Row],
    row_starts: &[usize],
) -> Position {
    let index = row_starts
        .partition_point(|start| *start <= offset)
        .saturating_sub(1);
    let mut column = 0;
    let mut byte = row_starts.get(index).copied().unwrap_or(0);
    if let Some(row) = rows.get(index) {
        for character in row.columns.iter() {
            if byte >= offset {
                break;
            }
            byte += character.character.len_utf8();
            column += character.width();
        }
    }
    Position::new((first_row + index) as i32, column as u16)
}

/// The text between bytes `start` and `end` of `text` is an OSC 8 hyperlink to `uri`: the file
/// or folder it links to, if it is a `file://` one that exists.
fn file_link_hit(
    text: &str,
    start: usize,
    end: usize,
    uri: &str,
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Option<Hit> {
    let path = parse_osc7_path(uri.as_bytes())?;
    let path = resolve(&path.to_string_lossy(), None)?;
    let is_dir = exists(&path, candidates)?;
    // (the link usually covers just the name, but leave out the blanks around it)
    let linked = &text[start..end];
    let start = start + (linked.len() - linked.trim_start().len());
    let end = end - (linked.len() - linked.trim_end().len());
    if start >= end {
        return None;
    }
    let (_, line, column, _) = split_location(&text[start..end]);
    Some(Hit {
        start,
        end,
        path: DetectedPath {
            path,
            is_dir,
            line,
            column,
        },
    })
}

/// The paths of the files and folders that exist in `text`, relative ones in the first of
/// `bases` they exist in.
fn scan_line(
    text: &str,
    bases: &[PathBuf],
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Vec<Hit> {
    let mut hits: Vec<Hit> = vec![];
    // a path in quotes can have spaces in it
    for (start, end) in quoted_spans(text) {
        if text[start..end].contains(char::is_whitespace) {
            hits.extend(check_candidate(text, start, end, bases, candidates));
        }
    }
    for (start, end) in tokens(text) {
        if hits.iter().any(|hit| start < hit.end && hit.start < end) {
            continue;
        }
        hits.extend(check_candidate(text, start, end, bases, candidates));
    }
    hits.sort_by_key(|hit| hit.start);
    hits
}

fn is_token_separator(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '=' | '\u{0}')
}

/// The byte ranges of the runs of characters that can be part of a path.
fn tokens(text: &str) -> Vec<(usize, usize)> {
    let mut tokens = vec![];
    let mut start = None;
    for (i, c) in text.char_indices() {
        if is_token_separator(c) {
            if let Some(start) = start.take() {
                tokens.push((start, i));
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    if let Some(start) = start {
        tokens.push((start, text.len()));
    }
    tokens
}

/// The byte ranges of what is between quotes.
fn quoted_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = vec![];
    let mut open: Option<(char, usize)> = None;
    for (i, c) in text.char_indices() {
        match open {
            Some((quote, start)) if c == quote => {
                if i > start {
                    spans.push((start, i));
                }
                open = None;
            },
            None if matches!(c, '"' | '\'' | '`') => open = Some((c, i + c.len_utf8())),
            _ => {},
        }
    }
    spans
}

fn check_candidate(
    text: &str,
    start: usize,
    end: usize,
    bases: &[PathBuf],
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Option<Hit> {
    let (start, end) = trim_token(text, start, end)?;
    let token = &text[start..end];
    let (path_length, line, column, suffix_length) = split_location(token);
    let path_text = &token[..path_length];
    if !looks_like_path(path_text) {
        return None;
    }
    let (path, is_dir) = find(path_text, bases, candidates)?;
    Some(Hit {
        start,
        end: start + path_length + suffix_length,
        path: DetectedPath {
            path,
            is_dir,
            line,
            column,
        },
    })
}

/// Leaves out the punctuation around a path, eg. in "(see src/main.rs:12:5)."
fn trim_token(text: &str, mut start: usize, mut end: usize) -> Option<(usize, usize)> {
    loop {
        let token = &text[start..end];
        let first = token.chars().next()?;
        if matches!(first, '(' | '[' | '{') {
            start += first.len_utf8();
            continue;
        }
        let last = token.chars().last()?;
        let unbalanced_paren = last == ')' && !token.contains('(');
        if unbalanced_paren || matches!(last, ',' | ';' | '!' | '?' | '.' | ':' | ']' | '}') {
            end -= last.len_utf8();
            continue;
        }
        return Some((start, end));
    }
}

/// Splits a `path:line:column` or `path(line,column)` location: returns the length of the path,
/// the line and column, and the length of the suffix they were in. Anything after another colon
/// (eg. the matching text in the output of `grep -n`) is left out.
fn split_location(token: &str) -> (usize, Option<usize>, Option<usize>, usize) {
    // path(line) and path(line,column), as compilers on Windows print them
    if let Some(inner) = token.strip_suffix(')') {
        if let Some(open) = inner.rfind('(') {
            let mut numbers = inner[open + 1..].splitn(2, ',');
            if let Some(Ok(line)) = numbers.next().map(|n| n.trim().parse::<usize>()) {
                let column = numbers.next().and_then(|n| n.trim().parse().ok());
                return (open, Some(line), column, token.len() - open);
            }
        }
    }
    let after_drive = if has_drive_prefix(token) { 2 } else { 0 };
    let Some(colon) = token[after_drive..].find(':').map(|i| i + after_drive) else {
        return (token.len(), None, None, 0);
    };
    let leading_digits =
        |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let rest = &token[colon + 1..];
    let line_digits = leading_digits(rest);
    if line_digits == 0 {
        return (colon, None, None, 0);
    }
    let line = rest[..line_digits].parse().ok();
    let mut suffix_length = 1 + line_digits;
    let mut column = None;
    if let Some(after_line) = rest[line_digits..].strip_prefix(':') {
        let column_digits = leading_digits(after_line);
        if column_digits > 0 {
            column = after_line[..column_digits].parse().ok();
            suffix_length += 1 + column_digits;
        }
    }
    (colon, line, column, suffix_length)
}

/// Whether `token` starts with a Windows drive, eg. `C:\` or `C:/`.
fn has_drive_prefix(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes.get(2).map_or(true, |b| *b == b'\\' || *b == b'/')
}

fn looks_like_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_LENGTH
        && !path.contains("://")
        // options, eg. --manifest-path, and diff lines
        && !path.starts_with('-')
        && !path.starts_with('+')
        // not numbers or versions, eg. 1.2.3
        && path.chars().any(char::is_alphabetic)
        && !path.contains(['*', '?'])
        // network paths can take long to look up
        && !path.starts_with("\\\\")
        && !path.starts_with("//")
        && !is_windows_device_name(path)
}

/// Words like "con" and "nul" are devices that exist in every folder, on Windows.
fn is_windows_device_name(path: &str) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = file_name.split('.').next().unwrap_or(file_name);
    let stem = stem.to_ascii_lowercase();
    let is_numbered_port = |prefix: &str| {
        stem.strip_prefix(prefix)
            .map_or(false, |n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    matches!(
        stem.as_str(),
        "con" | "prn" | "aux" | "nul" | "conin$" | "conout$"
    ) || is_numbered_port("com")
        || is_numbered_port("lpt")
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// The file or folder `path` is, a relative one in the first of `bases` it exists in, and
/// whether it is a folder.
fn find(
    path: &str,
    bases: &[PathBuf],
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Option<(PathBuf, bool)> {
    let expanded = expand(path)?;
    if expanded.is_absolute() {
        let path = normalize(&expanded);
        let is_dir = exists(&path, candidates)?;
        return Some((path, is_dir));
    }
    bases.iter().find_map(|base| {
        let path = normalize(&base.join(&expanded));
        let is_dir = exists(&path, candidates)?;
        Some((path, is_dir))
    })
}

/// `path` with `~/` (the home folder) and MSYS paths (`/c/...`) expanded.
fn expand(path: &str) -> Option<PathBuf> {
    Some(
        if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            home_dir()?.join(rest)
        } else if let Some(msys_path) = msys_path_to_windows(path) {
            msys_path
        } else {
            PathBuf::from(path)
        },
    )
}

/// The absolute path `path` is in `cwd`, without `.` and `..`.
fn resolve(path: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let expanded = expand(path)?;
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        cwd?.join(expanded)
    };
    Some(normalize(&absolute))
}

/// `absolute` without `.` and `..`.
fn normalize(absolute: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {},
            Component::ParentDir => {
                normalized.pop();
            },
            component => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

/// `/c/Users` -> `C:/Users` (as Git Bash and MSYS2 print paths), on Windows.
fn msys_path_to_windows(path: &str) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let bytes = path.as_bytes();
    let is_msys_path =
        bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b'/';
    is_msys_path.then(|| {
        PathBuf::from(format!(
            "{}:/{}",
            (bytes[1] as char).to_ascii_uppercase(),
            &path[3..]
        ))
    })
}

/// Whether `path` is a folder, None if it does not exist.
fn exists(path: &Path, candidates: &mut HashMap<PathBuf, Option<bool>>) -> Option<bool> {
    if let Some(known) = candidates.get(path) {
        return *known;
    }
    if candidates.len() >= MAX_CACHED_CANDIDATES {
        candidates.clear();
    }
    let is_dir = std::fs::metadata(path)
        .ok()
        .map(|metadata| metadata.is_dir());
    candidates.insert(path.to_path_buf(), is_dir);
    is_dir
}

fn is_installed(command: &str) -> bool {
    resolve_command(
        &RunCommand {
            command: PathBuf::from(command),
            ..Default::default()
        },
        // (the server's own environment)
        &Default::default(),
    )
    .is_some()
}

/// The `path_editor`, or with "auto" (the default) the first one installed of nvim, edit and
/// code.
fn editor() -> String {
    let editor = EDITOR.lock().ok().and_then(|editor| editor.clone());
    match editor.as_deref().map(str::trim) {
        Some(editor) if !editor.is_empty() && editor != "auto" => editor.to_owned(),
        _ => PATH_EDITORS
            .iter()
            .find(|editor| is_installed(editor))
            .unwrap_or(&PATH_EDITORS[0])
            .to_string(),
    }
}

/// How a detected path opens.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenCommand {
    /// in a large floating pane with this title
    Pane(RunCommand, String),
    /// in a window of its own (a GUI editor)
    Detached(RunCommand),
}

impl OpenCommand {
    fn run_command(&self) -> &RunCommand {
        match self {
            OpenCommand::Pane(run_command, _) | OpenCommand::Detached(run_command) => run_command,
        }
    }
    /// The program, eg. "nvim".
    fn program(&self) -> String {
        program_name(&self.run_command().command)
    }
}

fn program_name(command: &Path) -> String {
    command
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// What opens `path`: yazi for a folder (if installed), the `path_editor` otherwise, at the line
/// and column of the path if it had them.
pub fn open_command(path: &DetectedPath) -> OpenCommand {
    if path.is_dir && is_installed("yazi") {
        return open_command_with(path, "yazi");
    }
    open_command_with(path, &editor())
}

/// What opens the file `path` in the `path_editor` (never yazi).
pub fn open_file_command(path: &DetectedPath) -> OpenCommand {
    open_command_with(path, &editor())
}

/// What opens `path` with `program` (an editor command, or yazi), at the line and column of the
/// path if it had them.
pub fn open_command_with(path: &DetectedPath, program: &str) -> OpenCommand {
    let file = path.path.display().to_string();
    let title = path
        .path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| file.clone());
    let mut command = PathBuf::from(program);
    let mut args = vec![];
    separate_command_arguments(&mut command, &mut args);
    let name = program_name(&command);
    if name == "yazi" {
        // (given a file, yazi shows its folder with the file selected)
        args.push(file);
        let yazi = RunCommand {
            command,
            args,
            cwd: cd_folder(path),
            // quitting yazi closes its pane
            hold_on_close: false,
            ..Default::default()
        };
        return OpenCommand::Pane(yazi, title);
    }
    match path.line.filter(|_| !path.is_dir) {
        Some(line) => {
            let column = path.column.unwrap_or(1);
            match name.as_str() {
                "nvim" | "vim" | "vi" | "gvim" => {
                    args.push(format!("+call cursor({}, {})", line, column));
                    args.push(file);
                },
                "nano" => {
                    args.push(format!("+{},{}", line, column));
                    args.push(file);
                },
                "micro" | "kak" | "emacs" | "emacsclient" => {
                    args.push(format!("+{}:{}", line, column));
                    args.push(file);
                },
                "code" | "code-insiders" | "codium" | "cursor" | "windsurf" => {
                    args.push("--goto".to_owned());
                    args.push(format!("{}:{}:{}", file, line, column));
                },
                "hx" | "helix" | "zed" | "zeditor" | "subl" | "sublime_text" => {
                    args.push(format!("{}:{}:{}", file, line, column));
                },
                _ => args.push(file),
            }
        },
        None => args.push(file),
    }
    let run_command = RunCommand {
        command,
        args,
        cwd: cd_folder(path),
        // quitting the editor closes its pane
        hold_on_close: false,
        ..Default::default()
    };
    if GUI_EDITORS.contains(&name.as_str()) {
        OpenCommand::Detached(run_command)
    } else {
        OpenCommand::Pane(run_command, title)
    }
}

/// The ways `path` can be opened, each with what a menu calls it: the default one (see
/// `open_command`) first, then the installed ones of yazi and the usual editors.
pub fn openers(path: &DetectedPath) -> Vec<(String, OpenCommand)> {
    let default = open_command(path);
    let mut programs = vec![default.program()];
    let mut openers = vec![(opener_label(path, &programs[0]), default)];
    let others: &[&str] = if path.is_dir {
        &["yazi", "nvim", "code", "zed"]
    } else {
        &["nvim", "edit", "code", "zed", "hx", "yazi"]
    };
    for program in others {
        if programs.iter().any(|p| p == program) || !is_installed(program) {
            continue;
        }
        programs.push(program.to_string());
        openers.push((
            opener_label(path, program),
            open_command_with(path, program),
        ));
    }
    openers
}

fn opener_label(path: &DetectedPath, program: &str) -> String {
    let name = match program {
        "code" => "VS Code",
        "code-insiders" => "VS Code Insiders",
        "zed" | "zeditor" => "Zed",
        "hx" | "helix" => "Helix",
        "subl" | "sublime_text" => "Sublime Text",
        program => program,
    };
    if program == "yazi" && !path.is_dir {
        format!("Show in {}", name)
    } else {
        format!("Open in {}", name)
    }
}

/// The message to the command palette that shows the menu of a detected path.
pub const MENU_MESSAGE: &str = "detected_path_menu";
pub const PALETTE_URL: &str = "zellij:command-palette";
/// Separates the arguments of a command line in `menu_args`.
pub const ARGUMENT_SEPARATOR: char = '\u{1f}';

/// What the command palette needs to show the menu of `path`, which is in the terminal pane
/// `terminal_id`: the path, the text that `cd`s into it and the text that types it, the ways to
/// open it, and the input mode to go back to when the menu is left without doing anything.
pub fn menu_args(
    path: &DetectedPath,
    terminal_id: u32,
    return_mode: Option<InputMode>,
) -> BTreeMap<String, String> {
    let mut args = BTreeMap::new();
    let mut set = |key: String, value: String| {
        args.insert(key, value);
    };
    set("path".into(), path.path.display().to_string());
    let location = match (path.line, path.column) {
        (Some(line), Some(column)) => format!(":{}:{}", line, column),
        (Some(line), None) => format!(":{}", line),
        _ => String::new(),
    };
    set("location".into(), location);
    set("is_dir".into(), path.is_dir.to_string());
    set("pane_id".into(), terminal_id.to_string());
    if let Some(folder) = cd_folder(path) {
        set("cd_folder".into(), folder.display().to_string());
        set(
            "cd_text".into(),
            format!("cd {}\r", shell_argument(&folder)),
        );
    }
    set("insert_text".into(), shell_argument(&path.path));
    if let Some(mode) = return_mode {
        set("return_mode".into(), format!("{:?}", mode));
    }
    let openers = openers(path);
    set("openers".into(), openers.len().to_string());
    for (index, (label, open_command)) in openers.iter().enumerate() {
        let run_command = open_command.run_command();
        let mut command_line = vec![run_command.command.display().to_string()];
        command_line.extend(run_command.args.iter().cloned());
        set(format!("opener_{}_label", index), label.clone());
        set(
            format!("opener_{}_command", index),
            command_line.join(&ARGUMENT_SEPARATOR.to_string()),
        );
        if let Some(cwd) = &run_command.cwd {
            set(format!("opener_{}_cwd", index), cwd.display().to_string());
        }
        match open_command {
            OpenCommand::Pane(_, title) => set(format!("opener_{}_title", index), title.clone()),
            OpenCommand::Detached(_) => set(format!("opener_{}_detached", index), "true".into()),
        }
    }
    args
}

/// The folder `Cd` goes to for `path`: the path itself if it is a folder, or else the folder it
/// is in.
pub fn cd_folder(path: &DetectedPath) -> Option<PathBuf> {
    if path.is_dir {
        Some(path.path.clone())
    } else {
        path.path.parent().map(Path::to_path_buf)
    }
}

/// Starts a GUI editor in the background.
pub fn spawn_detached(run_command: &RunCommand) {
    use std::process::{Command, Stdio};
    let program = resolve_command(run_command, &Default::default())
        .unwrap_or_else(|| run_command.command.clone());
    let mut command = Command::new(program);
    command
        .args(&run_command.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(cwd) = &run_command.cwd {
        command.current_dir(cwd);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // editors started through a .cmd script would otherwise flash a console window
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    match command.spawn() {
        Ok(mut child) => {
            // reap it when it exits
            let _ = std::thread::Builder::new()
                .name("detached_editor".to_owned())
                .spawn(move || {
                    let _ = child.wait();
                });
        },
        Err(e) => log::error!("Failed to start {}: {}", run_command, e),
    }
}

/// `path` as a shell argument: quoted if it has characters a shell would act on (in single
/// quotes, which POSIX shells, fish and PowerShell all take literally).
pub fn shell_argument(path: &Path) -> String {
    let path = path.display().to_string();
    let is_plain = path.chars().all(|c| {
        c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | ':' | '+' | '@' | ',')
    });
    if is_plain {
        path
    } else if !path.contains('\'') {
        format!("'{}'", path)
    } else {
        format!("\"{}\"", path.replace('"', "\\\""))
    }
}

#[cfg(test)]
#[path = "./unit/detected_paths_tests.rs"]
mod detected_paths_tests;
