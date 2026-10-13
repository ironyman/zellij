//! Detects the paths of files and folders that exist in the text of terminal panes (the
//! `path_detection` option), so that the `DetectedPath` action can jump to them, open them, `cd`
//! into them, copy them or type them into the command line.
//!
//! Only the lines that are looked at are scanned: the visible ones when a pane renders, and the
//! ones a jump scrolls past. A logical line (a line of output and the rows it wraps into) is
//! scanned again only when its text or the working directory of the pane's shell changes, and a
//! candidate is looked up on the file system once until the caches expire (so that files created
//! or deleted later are noticed).

use crate::os_input_output::{resolve_command, separate_command_arguments};
use crate::output::{CharacterChunk, HighlightSelection};
use crate::panes::selection::Selection;
use crate::panes::terminal_character::{AnsiCode, TerminalCharacter};
use crate::panes::{Grid, Row};

use std::collections::{BTreeMap, HashMap, VecDeque};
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
    cwd: Option<PathBuf>,
    /// absolute path -> whether it is a folder, None if it does not exist
    candidates: HashMap<PathBuf, Option<bool>>,
    /// the text of a logical line -> the paths in it
    lines: HashMap<String, Rc<Vec<Hit>>>,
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
            candidates: HashMap::new(),
            lines: HashMap::new(),
            caches_created_at: Instant::now(),
            in_scroll_mode: false,
            selected: None,
            hints: None,
        }
    }
}

impl PathDetector {
    fn hits_in(&mut self, text: &str) -> Rc<Vec<Hit>> {
        if self.caches_created_at.elapsed() > CACHE_LIFETIME {
            self.candidates.clear();
            self.lines.clear();
            self.caches_created_at = Instant::now();
        }
        if let Some(hits) = self.lines.get(text) {
            return hits.clone();
        }
        let hits = Rc::new(scan_line(text, self.cwd.as_deref(), &mut self.candidates));
        if self.lines.len() >= MAX_CACHED_LINES {
            self.lines.clear();
        }
        self.lines.insert(text.to_owned(), hits.clone());
        hits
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
        if self.detected_paths.cwd != cwd {
            self.detected_paths.cwd = cwd;
            // relative paths can now be other files
            self.detected_paths.lines.clear();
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
            self.select_detected_path(next);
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
                // show all of a path that wraps below the viewport
                let last_row = self.viewport.len() as isize - 1;
                if end_line > last_row && ((end_line - last_row) as usize) < self.height {
                    for _ in 0..(end_line - last_row) {
                        self.scroll_down_one_line();
                    }
                }
                self.output_buffer.update_all_lines();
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
            let Some((first_row, rows)) = logical_line_rows(&self.viewport, &self.lines_below, row)
            else {
                break;
            };
            let row_count = rows.len();
            paths.extend(detected_paths_in(
                &mut self.detected_paths,
                first_row,
                &rows,
                self.viewport.len(),
            ));
            row = first_row + row_count;
        }
        paths
    }
    /// The detected paths that start in the viewport, in the logical line `row` is part of.
    fn detected_paths_in_logical_line(&mut self, row: usize) -> Vec<(Selection, DetectedPath)> {
        match logical_line_rows(&self.viewport, &self.lines_below, row) {
            Some((first_row, rows)) => detected_paths_in(
                &mut self.detected_paths,
                first_row,
                &rows,
                self.viewport.len(),
            ),
            None => vec![],
        }
    }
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
/// `first_row`) that start in the viewport.
fn detected_paths_in(
    detector: &mut PathDetector,
    first_row: usize,
    rows: &[&Row],
    viewport_height: usize,
) -> Vec<(Selection, DetectedPath)> {
    let mut text = String::new();
    let mut row_starts = Vec::with_capacity(rows.len());
    for row in rows {
        row_starts.push(text.len());
        text.extend(row.columns.iter().map(|c| c.character));
    }
    let hits = detector.hits_in(&text);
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

/// The paths of the files and folders that exist in `text`, relative ones in `cwd`.
fn scan_line(
    text: &str,
    cwd: Option<&Path>,
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Vec<Hit> {
    let mut hits: Vec<Hit> = vec![];
    // a path in quotes can have spaces in it
    for (start, end) in quoted_spans(text) {
        if text[start..end].contains(char::is_whitespace) {
            hits.extend(check_candidate(text, start, end, cwd, candidates));
        }
    }
    for (start, end) in tokens(text) {
        if hits.iter().any(|hit| start < hit.end && hit.start < end) {
            continue;
        }
        hits.extend(check_candidate(text, start, end, cwd, candidates));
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
    cwd: Option<&Path>,
    candidates: &mut HashMap<PathBuf, Option<bool>>,
) -> Option<Hit> {
    let (start, end) = trim_token(text, start, end)?;
    let token = &text[start..end];
    let (path_length, line, column, suffix_length) = split_location(token);
    let path_text = &token[..path_length];
    if !looks_like_path(path_text) {
        return None;
    }
    let path = resolve(path_text, cwd)?;
    let is_dir = exists(&path, candidates)?;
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

/// The absolute path `path` is in `cwd`, without `.` and `..`.
fn resolve(path: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let expanded = if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"))
    {
        home_dir()?.join(rest)
    } else if let Some(msys_path) = msys_path_to_windows(path) {
        msys_path
    } else {
        PathBuf::from(path)
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        cwd?.join(expanded)
    };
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
    Some(normalized)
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
