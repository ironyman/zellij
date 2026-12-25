//! Reviewing an agent's changes (as herdr-reviewr does): the diff of every changed file of a
//! repository (`git diff HEAD`, and the untracked files), a cursor on its lines, comments on a
//! line or on lines selected (`v`), and "send" (`s`): the comments go to the agent working there,
//! as one message (see `message`). Never sent on their own.
//!
//! The comments are kept (`/cache/review_comments.json`, by repository) until they are sent: a
//! comment stays on its line as the diff changes (found again by the line's text), and is marked
//! outdated when the line is gone, rather than dropped.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zellij_tile::prelude::*;

use crate::changes::{self, DiffLine};
use crate::text_edit::TextEdit;

/// The key of the context of the git commands run here (its value: which one), and the
/// repository's folder (or the folder it was asked for, before it is known).
const CONTEXT_KEY: &str = "review";
const ROOT_KEY: &str = "review_root";
const PATH_KEY: &str = "review_path";
/// Where the comments are kept.
const COMMENTS_FILE: &str = "/cache/review_comments.json";
/// The most untracked files whose content is shown.
const MAX_UNTRACKED: usize = 40;
/// How often, at most, the diff is read again while it is shown (seconds).
pub const REFRESH_EVERY: f64 = 3.0;
/// What the message to the agent starts with.
pub const MESSAGE_START: &str = "Review comments on your uncommitted changes (git diff HEAD). \
Please address each one:";

/// The side of a diff a line is on: the old file (a removed line) or the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Side {
    Old,
    New,
}

/// A line of the diff a comment is on: its side and number there, and its text then (to find it
/// again when the diff changes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRef {
    pub side: Side,
    pub number: u32,
    // '+', '-' or ' '
    pub sign: char,
    pub text: String,
}

impl LineRef {
    pub fn of(line: &DiffLine) -> Option<LineRef> {
        let (side, number, sign, text) = match line {
            DiffLine::Added { new, text } => (Side::New, *new, '+', text),
            DiffLine::Removed { old, text } => (Side::Old, *old, '-', text),
            DiffLine::Context { new, text } => (Side::New, *new, ' ', text),
            _ => return None,
        };
        Some(LineRef {
            side,
            number,
            sign,
            text: text.clone(),
        })
    }
    fn same_line(&self, other: &LineRef) -> bool {
        self.side == other.side && self.sign == other.sign && self.text == other.text
    }
}

/// A comment on lines of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: u64,
    pub path: String,
    // the lines, in order (at least one)
    pub lines: Vec<LineRef>,
    pub body: String,
    // its lines are no longer in the diff
    #[serde(default)]
    pub outdated: bool,
}

impl Comment {
    /// Where it is, eg. "src/main.rs:12", "src/main.rs:12-14", "src/main.rs (removed line 7)".
    pub fn place(&self) -> String {
        let first = &self.lines[0];
        let last = &self.lines[self.lines.len() - 1];
        let all_old = self.lines.iter().all(|line| line.side == Side::Old);
        let numbers = |side: Side| -> Vec<u32> {
            self.lines
                .iter()
                .filter(|line| line.side == side)
                .map(|line| line.number)
                .collect()
        };
        if all_old {
            return if first.number == last.number {
                format!("{} (removed line {})", self.path, first.number)
            } else {
                format!(
                    "{} (removed lines {}-{})",
                    self.path, first.number, last.number
                )
            };
        }
        let new = numbers(Side::New);
        let (from, to) = (new[0], new[new.len() - 1]);
        if from == to {
            format!("{}:{}", self.path, from)
        } else {
            format!("{}:{}-{}", self.path, from, to)
        }
    }
}

/// The comments of a repository: those still to send, and the last ones sent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoComments {
    pub drafts: Vec<Comment>,
    #[serde(default)]
    pub sent: Vec<Comment>,
}

/// The comments, by repository (its folder), kept in `COMMENTS_FILE`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comments {
    pub by_root: BTreeMap<String, RepoComments>,
}

impl Comments {
    pub fn load() -> Comments {
        std::fs::read_to_string(COMMENTS_FILE)
            .ok()
            .and_then(|contents| serde_json::from_str(&contents).ok())
            .unwrap_or_default()
    }
    pub fn save(&mut self) {
        self.by_root
            .retain(|_, repo| !repo.drafts.is_empty() || !repo.sent.is_empty());
        if let Ok(contents) = serde_json::to_string_pretty(self) {
            if let Err(e) = crate::tasks::save_replacing(COMMENTS_FILE, &contents) {
                eprintln!("Failed to save the review comments: {}", e);
            }
        }
    }
    pub fn drafts(&self, root: &str) -> &[Comment] {
        self.by_root
            .get(root)
            .map_or(&[], |repo| repo.drafts.as_slice())
    }
    pub fn repo_mut(&mut self, root: &str) -> &mut RepoComments {
        self.by_root.entry(root.to_owned()).or_default()
    }
    /// Takes the comments to send (they become the last ones sent): none if there are none.
    pub fn take_drafts(&mut self, root: &str) -> Vec<Comment> {
        let repo = self.repo_mut(root);
        let drafts = std::mem::take(&mut repo.drafts);
        if !drafts.is_empty() {
            repo.sent = drafts.clone();
        }
        drafts
    }
}

/// The message to the agent with `comments`: what they are about, then each with its place, the
/// lines it is on (quoted) and what it says.
pub fn message(comments: &[Comment]) -> String {
    let mut message = String::from(MESSAGE_START);
    for (index, comment) in comments.iter().enumerate() {
        message.push_str(&format!("\n\n{}. {}", index + 1, comment.place()));
        if comment.outdated {
            message.push_str(" (these lines changed since)");
        }
        // (a few lines: enough to find them)
        const MAX_QUOTED: usize = 6;
        for line in comment.lines.iter().take(MAX_QUOTED) {
            message.push_str(&format!("\n   > {}{}", line.sign, line.text.trim_end()));
        }
        if comment.lines.len() > MAX_QUOTED {
            message.push_str(&format!(
                "\n   > … ({} lines more)",
                comment.lines.len() - MAX_QUOTED
            ));
        }
        for line in comment.body.lines() {
            message.push_str(&format!("\n   {}", line));
        }
    }
    message
}

/// A changed file and its diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub path: String,
    pub untracked: bool,
    pub lines: Vec<DiffLine>,
}

/// The diff of a repository, as last read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoDiff {
    pub files: Vec<FileDiff>,
    pub error: Option<String>,
    pub read: bool,
    // being read again: the tracked files' diff, and the untracked files still to read
    building: Option<Building>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Building {
    tracked: Option<Vec<FileDiff>>,
    untracked: Vec<FileDiff>,
    waiting: usize,
    listed: bool,
}

/// Starts reading the diff of the repository `cwd` is in (its folder first, see `handle_result`).
pub fn start(cwd: &str) {
    run(
        cwd,
        "root",
        &["git", "rev-parse", "--show-toplevel"],
        cwd,
        None,
    );
}

/// Reads the diff of the repository at `root` again.
pub fn refresh(root: &str, diff: &mut RepoDiff) {
    if diff.building.is_some() {
        return;
    }
    diff.building = Some(Building::default());
    run(
        root,
        "diff",
        &[
            "git",
            "-c",
            "core.quotepath=false",
            "diff",
            "HEAD",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
        ],
        root,
        None,
    );
    run(
        root,
        "untracked",
        &[
            "git",
            "-c",
            "core.quotepath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
        ],
        root,
        None,
    );
}

fn run(folder: &str, part: &str, args: &[&str], root: &str, path: Option<&str>) {
    let mut context = BTreeMap::from([
        (CONTEXT_KEY.to_owned(), part.to_owned()),
        (ROOT_KEY.to_owned(), root.to_owned()),
    ]);
    if let Some(path) = path {
        context.insert(PATH_KEY.to_owned(), path.to_owned());
    }
    let mut full = vec!["git", "-C", folder];
    full.extend(args.iter().skip(1));
    run_command(&full, context);
}

/// What a result of a command run here comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// the repository of the folder asked for (the first, then the second): read its diff
    Root { asked: String, root: String },
    /// the folder asked for isn't in a repository
    NotARepository { asked: String, error: String },
    /// the diff of the repository at this folder was read (or is still being read)
    Read { root: String, done: bool },
}

/// Takes the result of a command run here, if `context` is one of theirs.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
    diffs: &mut BTreeMap<String, RepoDiff>,
) -> Option<Outcome> {
    let part = context.get(CONTEXT_KEY)?;
    let root = context.get(ROOT_KEY)?.clone();
    let stdout = String::from_utf8_lossy(stdout);
    let error = || {
        String::from_utf8_lossy(stderr)
            .lines()
            .last()
            .unwrap_or("git failed")
            .trim_start_matches("fatal: ")
            .to_owned()
    };
    if part == "root" {
        return Some(match exit_code {
            Some(0) => Outcome::Root {
                asked: root,
                root: stdout.trim().replace('\\', "/"),
            },
            _ => Outcome::NotARepository {
                asked: root,
                error: error(),
            },
        });
    }
    let diff = diffs.entry(root.clone()).or_default();
    let Some(building) = diff.building.as_mut() else {
        return Some(Outcome::Read { root, done: false });
    };
    match part.as_str() {
        "diff" => {
            if exit_code == Some(0) {
                building.tracked = Some(split_diff(&stdout, false));
            } else {
                diff.error = Some(error());
                building.tracked = Some(vec![]);
            }
        },
        "untracked" => {
            building.listed = true;
            if exit_code == Some(0) {
                for path in stdout
                    .lines()
                    .filter(|line| !line.is_empty())
                    .take(MAX_UNTRACKED)
                {
                    building.waiting += 1;
                    run(
                        &root,
                        "new_file",
                        &[
                            "git",
                            "diff",
                            "--no-index",
                            "--no-color",
                            "--no-ext-diff",
                            "--",
                            "/dev/null",
                            path,
                        ],
                        &root,
                        Some(path),
                    );
                }
            }
        },
        "new_file" => {
            building.waiting = building.waiting.saturating_sub(1);
            // (exits with 1: there are differences)
            if let Some(path) = context.get(PATH_KEY) {
                let mut lines = changes::parse_diff(&stdout);
                if lines.is_empty() {
                    lines.push(DiffLine::Note("(empty, or not text)".to_owned()));
                }
                building.untracked.push(FileDiff {
                    path: path.clone(),
                    untracked: true,
                    lines,
                });
            }
        },
        _ => return None,
    }
    let done = building.listed && building.waiting == 0 && building.tracked.is_some();
    if done {
        let mut building = diff.building.take().unwrap_or_default();
        let mut files = building.tracked.take().unwrap_or_default();
        building.untracked.sort_by(|a, b| a.path.cmp(&b.path));
        files.extend(building.untracked);
        diff.files = files;
        diff.read = true;
        if exit_code == Some(0) || part != "diff" {
            if part == "diff" {
                diff.error = None;
            }
        }
    }
    Some(Outcome::Read { root, done })
}

/// The files of `git diff` output, each with its lines.
pub fn split_diff(output: &str, untracked: bool) -> Vec<FileDiff> {
    let mut files: Vec<(String, String)> = vec![];
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            // "a/<path> b/<path>": the second (until "+++" says better)
            let path = rest
                .rsplit_once(" b/")
                .map(|(_, path)| path.to_owned())
                .unwrap_or_else(|| rest.to_owned());
            files.push((path, String::new()));
            continue;
        }
        let Some((path, body)) = files.last_mut() else {
            continue;
        };
        if let Some(new) = line.strip_prefix("+++ b/") {
            *path = new.trim_end().to_owned();
        } else if let Some(old) = line.strip_prefix("--- a/") {
            // (a deleted file: "+++ /dev/null" follows)
            *path = old.trim_end().to_owned();
        }
        body.push_str(line);
        body.push('\n');
    }
    files
        .into_iter()
        .map(|(path, body)| FileDiff {
            path,
            untracked,
            lines: {
                let lines = changes::parse_diff(&body);
                if lines.is_empty() {
                    vec![DiffLine::Note("(no text changes: eg. its mode)".to_owned())]
                } else {
                    lines
                }
            },
        })
        .collect()
}

/// Finds the comments' lines again in `files` (the diff read again): a comment moves with its
/// lines, and is outdated when they are gone.
pub fn reanchor(comments: &mut [Comment], files: &[FileDiff]) -> bool {
    let mut changed = false;
    for comment in comments.iter_mut() {
        let found = files
            .iter()
            .find(|file| file.path == comment.path)
            .and_then(|file| find_lines(&file.lines, &comment.lines));
        match found {
            Some(lines) => {
                if lines != comment.lines || comment.outdated {
                    comment.lines = lines;
                    comment.outdated = false;
                    changed = true;
                }
            },
            None => {
                if !comment.outdated {
                    comment.outdated = true;
                    changed = true;
                }
            },
        }
    }
    changed
}

/// Where `wanted` (lines that followed each other) are in `lines` now: at their numbers if they
/// are still there, else wherever their text is, the nearest to where they were.
fn find_lines(lines: &[DiffLine], wanted: &[LineRef]) -> Option<Vec<LineRef>> {
    let refs: Vec<Option<LineRef>> = lines.iter().map(LineRef::of).collect();
    let matches_at = |start: usize| -> Option<Vec<LineRef>> {
        let mut found = vec![];
        let mut index = start;
        for line in wanted {
            // (the lines of a comment are numbered lines that follow each other)
            let here = loop {
                match refs.get(index)? {
                    Some(here) => break here,
                    None => index += 1,
                }
            };
            if !here.same_line(line) {
                return None;
            }
            found.push(here.clone());
            index += 1;
        }
        Some(found)
    };
    let first = &wanted[0];
    let mut best: Option<(u32, Vec<LineRef>)> = None;
    for (start, here) in refs.iter().enumerate() {
        let Some(here) = here else {
            continue;
        };
        if !here.same_line(first) {
            continue;
        }
        if let Some(found) = matches_at(start) {
            let distance = here.number.abs_diff(first.number);
            if best.as_ref().map_or(true, |(best, _)| distance < *best) {
                best = Some((distance, found));
            }
        }
    }
    best.map(|(_, found)| found)
}

/// A row of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// a file's name
    File(usize),
    /// a line of a file's diff
    Line { file: usize, line: usize },
    /// a row of a comment (`part` 0 is its first)
    Comment { index: usize, part: usize },
}

/// Where the cursor is, kept across reading the diff again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    Line { path: String, line: LineRef },
    Comment(u64),
    File(String),
}

/// The page of a repository's review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewView {
    /// the folder asked for, then the repository's (once known)
    pub root: String,
    pub root_known: bool,
    pub cursor: Option<Cursor>,
    /// `v`: the other end of the lines selected
    pub anchor: Option<Cursor>,
    pub scroll: usize,
    /// the comment written (its id: none for a new one), and its lines
    pub editing: Option<Editing>,
    /// choosing the agent to send them to (the one selected)
    pub picking: Option<usize>,
    pub status: Option<Result<String, String>>,
    /// the rows of the page as last drawn
    pub rows_shown: usize,
    pub list_top: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editing {
    pub id: Option<u64>,
    pub path: String,
    pub lines: Vec<LineRef>,
    pub text: TextEdit,
    pub width: usize,
}

/// An agent the comments can go to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub pane_id: u32,
    pub label: String,
    pub cwd: String,
}

/// What a key or a click comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Changed,
    /// the comments changed (to save)
    CommentsChanged,
    /// send the comments to the agent working in the repository (or to this one)
    Send(Option<u32>),
    Close,
    Unhandled,
}

impl ReviewView {
    pub fn new(cwd: &str) -> Self {
        ReviewView {
            root: cwd.replace('\\', "/"),
            root_known: false,
            cursor: None,
            anchor: None,
            scroll: 0,
            editing: None,
            picking: None,
            status: None,
            rows_shown: 10,
            list_top: 2,
        }
    }

    /// The rows of the page: each file's name, its lines, and the comments under the lines they
    /// end on (the outdated ones under the file's name).
    pub fn rows(diff: &RepoDiff, comments: &[Comment]) -> Vec<Row> {
        let mut rows = vec![];
        let push_comment = |rows: &mut Vec<Row>, index: usize| {
            let parts = comments[index].body.lines().count().max(1) + 1;
            for part in 0..parts {
                rows.push(Row::Comment { index, part });
            }
        };
        for (file_index, file) in diff.files.iter().enumerate() {
            rows.push(Row::File(file_index));
            for (index, comment) in comments.iter().enumerate() {
                if comment.outdated && comment.path == file.path {
                    push_comment(&mut rows, index);
                }
            }
            for (line_index, line) in file.lines.iter().enumerate() {
                rows.push(Row::Line {
                    file: file_index,
                    line: line_index,
                });
                if let Some(here) = LineRef::of(line) {
                    for (index, comment) in comments.iter().enumerate() {
                        if !comment.outdated
                            && comment.path == file.path
                            && comment.lines.last() == Some(&here)
                        {
                            push_comment(&mut rows, index);
                        }
                    }
                }
            }
        }
        // (the comments on files no longer changed)
        for (index, comment) in comments.iter().enumerate() {
            if !diff.files.iter().any(|file| file.path == comment.path) {
                push_comment(&mut rows, index);
            }
        }
        rows
    }

    /// The cursor of a row (where the cursor may be: a numbered line, a comment's first row, a
    /// file's name).
    fn cursor_of(row: Row, diff: &RepoDiff, comments: &[Comment]) -> Option<Cursor> {
        match row {
            Row::File(file) => Some(Cursor::File(diff.files[file].path.clone())),
            Row::Line { file, line } => {
                LineRef::of(&diff.files[file].lines[line]).map(|line| Cursor::Line {
                    path: diff.files[file].path.clone(),
                    line,
                })
            },
            Row::Comment { index, part: 0 } => Some(Cursor::Comment(comments[index].id)),
            Row::Comment { .. } => None,
        }
    }

    fn row_of(
        cursor: &Cursor,
        rows: &[Row],
        diff: &RepoDiff,
        comments: &[Comment],
    ) -> Option<usize> {
        rows.iter()
            .position(|row| Self::cursor_of(*row, diff, comments).as_ref() == Some(cursor))
    }

    /// The row of the cursor (the first place there is, if it is nowhere).
    pub fn cursor_row(&self, rows: &[Row], diff: &RepoDiff, comments: &[Comment]) -> usize {
        self.cursor
            .as_ref()
            .and_then(|cursor| Self::row_of(cursor, rows, diff, comments))
            .or_else(|| {
                rows.iter().position(|row| {
                    matches!(row, Row::Line { .. })
                        && Self::cursor_of(*row, diff, comments).is_some()
                })
            })
            .unwrap_or(0)
    }

    /// Moves the cursor `step` places (only to lines while selecting).
    fn move_cursor(&mut self, step: isize, rows: &[Row], diff: &RepoDiff, comments: &[Comment]) {
        if rows.is_empty() {
            return;
        }
        let selecting = self.anchor.is_some();
        let stop = |row: Row| -> bool {
            match Self::cursor_of(row, diff, comments) {
                Some(Cursor::Line { .. }) => true,
                Some(_) => !selecting,
                None => false,
            }
        };
        let mut row = self.cursor_row(rows, diff, comments) as isize;
        let mut left = step.abs();
        let direction = step.signum();
        let mut last_stop = row;
        while left > 0 {
            row += direction;
            if row < 0 || row >= rows.len() as isize {
                break;
            }
            if stop(rows[row as usize]) {
                // (a selection stays in one file)
                if let (
                    Some(Cursor::Line {
                        path: anchor_path, ..
                    }),
                    Row::Line { file, .. },
                ) = (&self.anchor, rows[row as usize])
                {
                    if diff.files[file].path != *anchor_path {
                        break;
                    }
                }
                last_stop = row;
                left -= 1;
            }
        }
        self.cursor = Self::cursor_of(rows[last_stop as usize], diff, comments);
    }

    /// The lines selected (or the line of the cursor): their file and lines.
    fn selected_lines(
        &self,
        rows: &[Row],
        diff: &RepoDiff,
        comments: &[Comment],
    ) -> Option<(String, Vec<LineRef>)> {
        let cursor_row = self.cursor_row(rows, diff, comments);
        let anchor_row = self
            .anchor
            .as_ref()
            .and_then(|anchor| Self::row_of(anchor, rows, diff, comments))
            .unwrap_or(cursor_row);
        let (from, to) = (cursor_row.min(anchor_row), cursor_row.max(anchor_row));
        let mut path = None;
        let mut lines = vec![];
        for row in &rows[from..=to.min(rows.len().saturating_sub(1))] {
            if let Row::Line { file, line } = row {
                if let Some(here) = LineRef::of(&diff.files[*file].lines[*line]) {
                    let file_path = &diff.files[*file].path;
                    if path.get_or_insert_with(|| file_path.clone()) == file_path {
                        lines.push(here);
                    }
                }
            }
        }
        Some((path?, lines))
    }

    /// The rows selected (from, to), when lines are.
    fn selection_rows(
        &self,
        rows: &[Row],
        diff: &RepoDiff,
        comments: &[Comment],
    ) -> Option<(usize, usize)> {
        let anchor = Self::row_of(self.anchor.as_ref()?, rows, diff, comments)?;
        let cursor = self.cursor_row(rows, diff, comments);
        Some((anchor.min(cursor), anchor.max(cursor)))
    }

    pub fn handle_key(
        &mut self,
        key: &KeyWithModifier,
        diff: &RepoDiff,
        comments: &mut Comments,
        agents: &[Agent],
    ) -> Action {
        if self.editing.is_some() {
            return self.handle_editing_key(key, comments);
        }
        if let Some(selected) = self.picking {
            return match key.bare_key {
                BareKey::Up | BareKey::Char('k') => {
                    self.picking = Some(selected.saturating_sub(1));
                    Action::Changed
                },
                BareKey::Down | BareKey::Char('j') => {
                    self.picking = Some((selected + 1).min(agents.len().saturating_sub(1)));
                    Action::Changed
                },
                BareKey::Enter => {
                    self.picking = None;
                    match agents.get(selected) {
                        Some(agent) => Action::Send(Some(agent.pane_id)),
                        None => Action::Changed,
                    }
                },
                BareKey::Esc | BareKey::Char('q') => {
                    self.picking = None;
                    Action::Changed
                },
                _ => Action::Nothing,
            };
        }
        let drafts = comments.drafts(&self.root).to_vec();
        let rows = Self::rows(diff, &drafts);
        let plain = key.has_no_modifiers();
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        let page = self.rows_shown.max(2) as isize - 1;
        match key.bare_key {
            BareKey::Down | BareKey::Char('j') if plain => {
                self.move_cursor(1, &rows, diff, &drafts)
            },
            BareKey::Up | BareKey::Char('k') if plain => self.move_cursor(-1, &rows, diff, &drafts),
            BareKey::Down if shift => self.extend_selection(1, &rows, diff, &drafts),
            BareKey::Up if shift => self.extend_selection(-1, &rows, diff, &drafts),
            BareKey::Char('J') => self.extend_selection(1, &rows, diff, &drafts),
            BareKey::Char('K') => self.extend_selection(-1, &rows, diff, &drafts),
            BareKey::PageDown if plain => self.move_cursor(page, &rows, diff, &drafts),
            BareKey::PageUp if plain => self.move_cursor(-page, &rows, diff, &drafts),
            BareKey::Char('d') if key.has_modifiers(&[KeyModifier::Ctrl]) => {
                self.move_cursor(page / 2, &rows, diff, &drafts)
            },
            BareKey::Char('u') if key.has_modifiers(&[KeyModifier::Ctrl]) => {
                self.move_cursor(-page / 2, &rows, diff, &drafts)
            },
            BareKey::Home | BareKey::Char('g') if plain => {
                self.cursor = None;
                self.anchor = None;
            },
            BareKey::End | BareKey::Char('G') => {
                self.move_cursor(rows.len() as isize, &rows, diff, &drafts)
            },
            // the next file, the one before
            BareKey::Char('n') | BareKey::Char(']') | BareKey::Tab if plain => {
                self.jump_file(1, &rows, diff, &drafts)
            },
            BareKey::Char('p') | BareKey::Char('[') if plain => {
                self.jump_file(-1, &rows, diff, &drafts)
            },
            BareKey::Tab if shift => self.jump_file(-1, &rows, diff, &drafts),
            BareKey::Char('v') | BareKey::Char('V') => {
                self.anchor = match self.anchor {
                    Some(_) => None,
                    None => match &self.cursor {
                        Some(cursor @ Cursor::Line { .. }) => Some(cursor.clone()),
                        _ => {
                            self.status = Some(Err("select lines of a diff".to_owned()));
                            None
                        },
                    },
                };
            },
            BareKey::Char('c') | BareKey::Enter if plain => {
                if let Some(Cursor::Comment(id)) = self.cursor.clone() {
                    self.edit_comment(id, &drafts);
                } else if let Some((path, lines)) = self.selected_lines(&rows, diff, &drafts) {
                    if !lines.is_empty() {
                        // (a comment on these lines already: edited)
                        let existing = drafts
                            .iter()
                            .find(|comment| comment.path == path && comment.lines == lines);
                        match existing {
                            Some(comment) => self.edit_comment(comment.id, &drafts),
                            None => {
                                self.editing = Some(Editing {
                                    id: None,
                                    path,
                                    lines,
                                    text: TextEdit::new(""),
                                    width: 40,
                                })
                            },
                        }
                    }
                }
            },
            BareKey::Char('x') | BareKey::Delete if plain => {
                let id = match &self.cursor {
                    Some(Cursor::Comment(id)) => Some(*id),
                    Some(Cursor::Line { path, line }) => drafts
                        .iter()
                        .find(|comment| comment.path == *path && comment.lines.last() == Some(line))
                        .map(|comment| comment.id),
                    _ => None,
                };
                if let Some(id) = id {
                    let index = rows
                        .iter()
                        .position(|row| matches!(row, Row::Comment { index, part: 0 } if drafts[*index].id == id));
                    comments
                        .repo_mut(&self.root)
                        .drafts
                        .retain(|comment| comment.id != id);
                    // (the cursor goes to the line before the comment)
                    if let Some(index) = index {
                        self.cursor = rows[..index]
                            .iter()
                            .rev()
                            .find_map(|row| Self::cursor_of(*row, diff, &drafts));
                    }
                    self.status = Some(Ok("comment deleted".to_owned()));
                    return Action::CommentsChanged;
                }
            },
            BareKey::Char('s') if plain => return self.send(None, comments),
            BareKey::Char('S') => {
                if agents.is_empty() {
                    self.status = Some(Err("no agent is running".to_owned()));
                } else {
                    self.picking = Some(0);
                }
            },
            BareKey::Char('r') if plain => {
                self.status = Some(Ok("reading the diff again…".to_owned()));
            },
            BareKey::Esc => {
                if self.anchor.is_some() {
                    self.anchor = None;
                } else {
                    return Action::Close;
                }
            },
            BareKey::Char('q') if plain => return Action::Close,
            _ => return Action::Unhandled,
        }
        Action::Changed
    }

    fn send(&mut self, pane_id: Option<u32>, comments: &Comments) -> Action {
        if comments.drafts(&self.root).is_empty() {
            self.status = Some(Err("no comments to send yet (<c> writes one)".to_owned()));
            return Action::Changed;
        }
        Action::Send(pane_id)
    }

    fn extend_selection(
        &mut self,
        step: isize,
        rows: &[Row],
        diff: &RepoDiff,
        comments: &[Comment],
    ) {
        if self.anchor.is_none() {
            if let Some(cursor @ Cursor::Line { .. }) = &self.cursor {
                self.anchor = Some(cursor.clone());
            } else {
                return;
            }
        }
        self.move_cursor(step, rows, diff, comments);
    }

    fn jump_file(&mut self, step: isize, rows: &[Row], diff: &RepoDiff, comments: &[Comment]) {
        self.anchor = None;
        let current = self.cursor_row(rows, diff, comments);
        let file_rows: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, Row::File(_)))
            .map(|(index, _)| index)
            .collect();
        let target = if step > 0 {
            file_rows.iter().find(|row| **row > current)
        } else {
            // (the file the cursor is in, from inside it; the one before, from its name)
            file_rows.iter().rev().find(|row| **row < current)
        };
        if let Some(target) = target {
            // (its first line)
            self.cursor = rows[*target..]
                .iter()
                .find_map(|row| match row {
                    Row::Line { .. } => Self::cursor_of(*row, diff, comments),
                    _ => None,
                })
                .or_else(|| Self::cursor_of(rows[*target], diff, comments));
        }
    }

    fn edit_comment(&mut self, id: u64, drafts: &[Comment]) {
        if let Some(comment) = drafts.iter().find(|comment| comment.id == id) {
            self.editing = Some(Editing {
                id: Some(id),
                path: comment.path.clone(),
                lines: comment.lines.clone(),
                text: TextEdit::new(&comment.body),
                width: 40,
            });
        }
    }

    fn handle_editing_key(&mut self, key: &KeyWithModifier, comments: &mut Comments) -> Action {
        let Some(editing) = self.editing.as_mut() else {
            return Action::Nothing;
        };
        match key.bare_key {
            BareKey::Esc => {
                self.editing = None;
                Action::Changed
            },
            // (Enter saves; Alt Enter adds a line)
            BareKey::Enter if key.has_no_modifiers() => {
                let body = editing.text.text().trim().to_owned();
                let editing = self.editing.take().unwrap();
                let drafts = &mut comments.repo_mut(&self.root).drafts;
                match editing.id {
                    Some(id) => {
                        if body.is_empty() {
                            drafts.retain(|comment| comment.id != id);
                        } else if let Some(comment) =
                            drafts.iter_mut().find(|comment| comment.id == id)
                        {
                            comment.body = body;
                        }
                    },
                    None if body.is_empty() => return Action::Changed,
                    None => {
                        let id = crate::tasks::new_id();
                        drafts.push(Comment {
                            id,
                            path: editing.path,
                            lines: editing.lines,
                            body,
                            outdated: false,
                        });
                        self.cursor = Some(Cursor::Comment(id));
                    },
                }
                self.anchor = None;
                Action::CommentsChanged
            },
            _ => {
                let width = editing.width;
                if crate::multiline::edit_key(&mut editing.text, width, key, false) {
                    Action::Changed
                } else {
                    Action::Unhandled
                }
            },
        }
    }

    /// A click on the page (`line` from its top): the cursor goes there; a drag (`extend`)
    /// selects the lines from where it was.
    pub fn click(
        &mut self,
        line: usize,
        extend: bool,
        diff: &RepoDiff,
        comments: &Comments,
    ) -> bool {
        if self.editing.is_some() || self.picking.is_some() || line < self.list_top {
            return false;
        }
        let drafts = comments.drafts(&self.root);
        let rows = Self::rows(diff, drafts);
        let index = self.scroll + line - self.list_top;
        let Some(row) = rows.get(index) else {
            return false;
        };
        let cursor = match row {
            Row::Comment { index, .. } => Some(Cursor::Comment(drafts[*index].id)),
            _ => Self::cursor_of(*row, diff, drafts),
        };
        let Some(cursor) = cursor else {
            return false;
        };
        if extend && matches!(cursor, Cursor::Line { .. }) {
            if self.anchor.is_none() {
                self.anchor = self
                    .cursor
                    .clone()
                    .filter(|c| matches!(c, Cursor::Line { .. }));
            }
            // (in the anchor's file only)
            if let (Some(Cursor::Line { path: a, .. }), Cursor::Line { path: b, .. }) =
                (&self.anchor, &cursor)
            {
                if a != b {
                    return false;
                }
            }
        } else {
            self.anchor = None;
        }
        self.cursor = Some(cursor);
        true
    }

    /// Whether line `line` of the page is one of the lines selected (from the anchor to the
    /// cursor).
    pub fn line_is_selected(&self, line: usize, diff: &RepoDiff, comments: &Comments) -> bool {
        if line < self.list_top {
            return false;
        }
        let drafts = comments.drafts(&self.root);
        let rows = Self::rows(diff, drafts);
        let cursor_of = |cursor: &Option<Cursor>| {
            rows.iter()
                .position(|row| Self::cursor_of(*row, diff, drafts).as_ref() == cursor.as_ref())
        };
        let (Some(a), Some(b)) = (cursor_of(&self.anchor), cursor_of(&self.cursor)) else {
            return false;
        };
        let index = self.scroll + line - self.list_top;
        a.min(b) <= index && index <= a.max(b)
    }

    /// The keys, for the footer.
    pub fn hints(&self) -> &'static str {
        if self.editing.is_some() {
            "<Enter> save  <Alt Enter> new line  <Esc> cancel"
        } else if self.picking.is_some() {
            "<↑↓> select  <Enter> send to it  <Esc> cancel"
        } else if self.anchor.is_some() {
            "<j k> extend  <c> comment on them  <Esc> cancel"
        } else {
            "<j k> move  <v> select  <c> comment  <x> delete  <n p> file  <s> send  <S> send to…"
        }
    }

    pub fn keys(&self) -> Vec<(&'static str, String)> {
        vec![
            (
                "<j k> <↑↓>",
                "move between the lines (and comments)".to_owned(),
            ),
            ("<n p> <] [>", "the next file, the one before".to_owned()),
            (
                "<PgDn PgUp>",
                "a page down, up (<Ctrl d> <Ctrl u>: half)".to_owned(),
            ),
            (
                "<v>",
                "select lines from here (<J K> or Shift ↑↓ extend)".to_owned(),
            ),
            (
                "<c> <Enter>",
                "comment on the line, or the lines selected (on a comment: edit it)".to_owned(),
            ),
            ("<x>", "delete the comment".to_owned()),
            (
                "<s>",
                "send the comments to the agent working in the repository".to_owned(),
            ),
            ("<S>", "send them to an agent you pick".to_owned()),
            ("click, drag", "move to a line, select lines".to_owned()),
            ("<Esc> <q>", "close (the comments are kept)".to_owned()),
        ]
    }

    pub fn render(
        &mut self,
        diff: Option<&RepoDiff>,
        comments: &Comments,
        agents: &[Agent],
        rows_available: usize,
        cols: usize,
    ) {
        let drafts = comments.drafts(&self.root);
        let name = self
            .root
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_owned();
        let outdated = drafts.iter().filter(|comment| comment.outdated).count();
        let counts = match (drafts.len(), outdated) {
            (0, _) => "no comments yet".to_owned(),
            (1, 0) => "1 comment".to_owned(),
            (n, 0) => format!("{} comments", n),
            (n, o) => format!("{} comments ({} outdated)", n, o),
        };
        let files = diff.map_or(0, |diff| diff.files.len());
        let header = format!(" Review {} · {} files · {}", name, files, counts);
        print_text_with_coordinates(
            Text::from(crate::truncate(&header, cols))
                .color_range(2, 1..8)
                .color_range(0, 8..8 + name.chars().count()),
            0,
            0,
            Some(cols),
            None,
        );
        let status = match &self.status {
            Some(Ok(message)) => {
                Text::from(crate::truncate(&format!(" {}", message), cols)).dim_all()
            },
            Some(Err(message)) => {
                Text::from(crate::truncate(&format!(" ✗ {}", message), cols)).error_color_all()
            },
            None => Text::from(""),
        };
        print_text_with_coordinates(status, 0, 1, Some(cols), None);
        if let Some(editing) = self.editing.as_mut() {
            render_editing(editing, rows_available, cols);
            return;
        }
        if let Some(selected) = self.picking {
            render_picking(agents, selected, cols);
            return;
        }
        let Some(diff) = diff.filter(|diff| diff.read) else {
            let text = Text::from(" reading the diff…").dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        };
        if let Some(error) = &diff.error {
            let text =
                Text::from(crate::truncate(&format!(" ✗ {}", error), cols)).error_color_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
        }
        let rows = Self::rows(diff, drafts);
        if rows.is_empty() {
            let text = Text::from(" No changes (the working tree is clean)").dim_all();
            print_text_with_coordinates(text, 0, 3, Some(cols), None);
            return;
        }
        let top = 2;
        let height = rows_available.saturating_sub(top + 1).max(1);
        self.rows_shown = height;
        self.list_top = top;
        let cursor_row = self.cursor_row(&rows, diff, drafts);
        // (the cursor kept in view, a few rows from the edges)
        let margin = 2.min(height / 4);
        if cursor_row < self.scroll + margin {
            self.scroll = cursor_row.saturating_sub(margin);
        } else if cursor_row + margin >= self.scroll + height {
            self.scroll = cursor_row + margin + 1 - height;
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(1));
        let selection = self.selection_rows(&rows, diff, drafts);
        let cursor_comment = match &self.cursor {
            Some(Cursor::Comment(id)) => Some(*id),
            _ => None,
        };
        for (screen_row, (index, row)) in rows
            .iter()
            .enumerate()
            .skip(self.scroll)
            .take(height)
            .enumerate()
        {
            let y = top + screen_row;
            let selected = selection.map_or(index == cursor_row, |(from, to)| {
                index >= from && index <= to
            });
            match row {
                Row::File(file) => {
                    let file = &diff.files[*file];
                    let count = drafts
                        .iter()
                        .filter(|comment| comment.path == file.path)
                        .count();
                    let mark = if file.untracked { "new " } else { "" };
                    let label = if count > 0 {
                        format!("── {}{}  ({}) ", mark, file.path, comments_count(count))
                    } else {
                        format!("── {}{} ", mark, file.path)
                    };
                    let fill = cols.saturating_sub(label.chars().count());
                    let line = format!("{}{}", label, "─".repeat(fill));
                    let mut text = Text::from(crate::truncate(&line, cols))
                        .color_range(2, 3..3 + mark.chars().count() + file.path.chars().count());
                    if selected {
                        text = text.selected();
                    }
                    print_text_with_coordinates(text, 0, y, Some(cols), None);
                },
                Row::Line { file, line } => {
                    let file_diff = &diff.files[*file];
                    let here = LineRef::of(&file_diff.lines[*line]);
                    let commented = here.as_ref().map_or(false, |here| {
                        drafts.iter().any(|comment| {
                            !comment.outdated
                                && comment.path == file_diff.path
                                && comment.lines.contains(here)
                        })
                    });
                    print_line(&file_diff.lines[*line], commented, selected, y, cols);
                },
                Row::Comment { index, part } => {
                    let comment = &drafts[*index];
                    let current = cursor_comment == Some(comment.id);
                    let line = if *part == 0 {
                        let what = if comment.outdated {
                            format!("✎ {} (outdated: its lines changed)", comment.place())
                        } else {
                            format!("✎ {}", comment.place())
                        };
                        format!("      ┃ {}", what)
                    } else {
                        format!(
                            "      ┃ {}",
                            comment.body.lines().nth(part - 1).unwrap_or_default()
                        )
                    };
                    let mut text = Text::from(crate::truncate(&line, cols)).color_range(3, 6..7);
                    text = if *part == 0 {
                        text.dim_range(8..)
                    } else {
                        text.color_range(3, 8..)
                    };
                    if current {
                        text = text.selected();
                    }
                    print_text_with_coordinates(text, 0, y, Some(cols), None);
                },
            }
        }
    }
}

fn print_line(line: &DiffLine, commented: bool, selected: bool, y: usize, cols: usize) {
    let mark = if commented { "●" } else { " " };
    let (number, sign, body) = match line {
        DiffLine::Hunk(text) | DiffLine::Note(text) => {
            let mut row = Text::from(crate::truncate(&format!("       {}", text), cols)).dim_all();
            if matches!(line, DiffLine::Hunk(_)) {
                row = row.color_range(1, 7..);
            }
            print_text_with_coordinates(row, 0, y, Some(cols), None);
            return;
        },
        DiffLine::Added { new, text } => (*new, '+', text),
        DiffLine::Removed { old, text } => (*old, '-', text),
        DiffLine::Context { new, text } => (*new, ' ', text),
    };
    let row = format!("{}{:>5} {} {}", mark, number, sign, body);
    let row = format!("{:<cols$}", crate::truncate(&row, cols));
    let len = row.chars().count();
    let mut text = Text::from(row.as_str())
        .dim_range(1..6)
        .color_range(3, 0..1);
    text = match sign {
        '+' => text.success_color_range(7..len),
        '-' => text.error_color_range(7..len),
        _ => text,
    };
    if selected {
        text = text.selected();
    }
    print_text_with_coordinates(text, 0, y, Some(cols), None);
}

fn render_editing(editing: &mut Editing, rows: usize, cols: usize) {
    let comment = Comment {
        id: 0,
        path: editing.path.clone(),
        lines: editing.lines.clone(),
        body: String::new(),
        outdated: false,
    };
    let title = format!(" Comment on {}", comment.place());
    print_text_with_coordinates(
        Text::from(crate::truncate(&title, cols)).color_range(2, ..),
        0,
        2,
        Some(cols),
        None,
    );
    // (the lines it is on: a few)
    let quoted = editing.lines.len().min(5);
    for (index, line) in editing.lines.iter().take(quoted).enumerate() {
        let row = format!("   {}{:>5} {} {}", "", line.number, line.sign, line.text);
        let mut text = Text::from(crate::truncate(&row, cols)).dim_range(3..9);
        text = match line.sign {
            '+' => text.success_color_range(10..),
            '-' => text.error_color_range(10..),
            _ => text,
        };
        print_text_with_coordinates(text, 0, 3 + index, Some(cols), None);
    }
    let y = 4 + quoted;
    let x = 3;
    let width = cols.saturating_sub(x + 1).max(1);
    editing.width = width;
    let height = rows.saturating_sub(y + 1).max(1);
    crate::multiline::render(
        &editing.text,
        x,
        y,
        width,
        height,
        "what to change, for the agent (<Enter> saves, <Alt Enter> adds a line)",
    );
}

fn render_picking(agents: &[Agent], selected: usize, cols: usize) {
    let title = " Send the comments to:";
    print_text_with_coordinates(Text::from(title).color_range(2, ..), 0, 2, Some(cols), None);
    for (index, agent) in agents.iter().enumerate() {
        let line = format!("   {}  {}", agent.label, agent.cwd);
        let mut text =
            Text::from(crate::truncate(&line, cols)).dim_range(5 + agent.label.chars().count()..);
        if index == selected {
            text = text.selected();
        }
        print_text_with_coordinates(text, 0, 4 + index, Some(cols), None);
    }
}

/// "1 comment", "3 comments".
pub fn comments_count(count: usize) -> String {
    if count == 1 {
        "1 comment".to_owned()
    } else {
        format!("{} comments", count)
    }
}

/// Whether `folder` is `root` or in it (Windows: any case, either slash).
pub fn is_in(folder: &str, root: &str) -> bool {
    // (eg. "\\?\C:\repo", "C:\repo\" and "c:/repo" are one folder)
    let normal = |path: &str| {
        let path = path.replace('\\', "/");
        let path = path.strip_prefix("//?/").unwrap_or(&path);
        path.trim_end_matches('/').to_lowercase()
    };
    let (folder, root) = (normal(folder), normal(root));
    !root.is_empty() && (folder == root || folder.starts_with(&format!("{}/", root)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs
index 1..2 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,4 @@
 fn main() {
-    old();
+    new();
+    more();
 }
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
";

    fn key(bare_key: BareKey) -> KeyWithModifier {
        KeyWithModifier::new(bare_key)
    }

    fn repo() -> RepoDiff {
        RepoDiff {
            files: split_diff(DIFF, false),
            error: None,
            read: true,
            building: None,
        }
    }

    #[test]
    fn a_folder_is_in_its_repository_however_it_is_written() {
        assert!(is_in("\\\\?\\C:\\Repo\\src", "c:/repo"));
        assert!(is_in("C:\\repo\\", "C:/Repo"));
        assert!(!is_in("C:/repository", "C:/repo"));
    }

    #[test]
    fn a_diff_is_split_by_file() {
        let files = split_diff(DIFF, false);
        let paths: Vec<&str> = files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["src/a.rs", "gone.txt"]);
        assert_eq!(
            LineRef::of(&files[0].lines[4]),
            Some(LineRef {
                side: Side::New,
                number: 3,
                sign: '+',
                text: "    more();".to_owned()
            })
        );
    }

    #[test]
    fn lines_are_selected_and_commented_then_sent_as_one_message() {
        let diff = repo();
        let mut comments = Comments::default();
        let mut view = ReviewView::new("/tmp/repo");
        let agents = [];
        // the first line: " fn main() {"; down to "-    old();", then select down to "+ more();"
        view.handle_key(&key(BareKey::Char('j')), &diff, &mut comments, &agents);
        view.handle_key(&key(BareKey::Char('v')), &diff, &mut comments, &agents);
        view.handle_key(&key(BareKey::Char('j')), &diff, &mut comments, &agents);
        view.handle_key(&key(BareKey::Char('j')), &diff, &mut comments, &agents);
        view.handle_key(&key(BareKey::Char('c')), &diff, &mut comments, &agents);
        for c in "use the new API".chars() {
            view.handle_key(&key(BareKey::Char(c)), &diff, &mut comments, &agents);
        }
        assert_eq!(
            view.handle_key(&key(BareKey::Enter), &diff, &mut comments, &agents),
            Action::CommentsChanged
        );
        let drafts = comments.drafts("/tmp/repo").to_vec();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].lines.len(), 3);
        assert_eq!(drafts[0].place(), "src/a.rs:2-3");
        // a removed line alone
        let mut view = ReviewView::new("/tmp/repo");
        view.jump_file(1, &ReviewView::rows(&diff, &drafts), &diff, &drafts);
        view.jump_file(1, &ReviewView::rows(&diff, &drafts), &diff, &drafts);
        view.handle_key(&key(BareKey::Char('c')), &diff, &mut comments, &agents);
        for c in "why?".chars() {
            view.handle_key(&key(BareKey::Char(c)), &diff, &mut comments, &agents);
        }
        view.handle_key(&key(BareKey::Enter), &diff, &mut comments, &agents);
        assert_eq!(
            view.handle_key(&key(BareKey::Char('s')), &diff, &mut comments, &agents),
            Action::Send(None)
        );
        let sent = comments.take_drafts("/tmp/repo");
        assert_eq!(
            message(&sent),
            format!(
                "{}\n\n1. src/a.rs:2-3\n   > -    old();\n   > +    new();\n   > +    more();\n   \
                 use the new API\n\n2. gone.txt (removed line 1)\n   > -bye\n   why?",
                MESSAGE_START
            )
        );
        assert!(comments.drafts("/tmp/repo").is_empty());
        assert_eq!(comments.by_root["/tmp/repo"].sent.len(), 2);
    }

    #[test]
    fn a_comment_follows_its_lines_or_becomes_outdated() {
        let diff = repo();
        let line = |index: usize| LineRef::of(&diff.files[0].lines[index]).unwrap();
        let mut comments = vec![Comment {
            id: 1,
            path: "src/a.rs".to_owned(),
            lines: vec![line(4)],
            body: "hm".to_owned(),
            outdated: false,
        }];
        // two lines more at the top: "more();" is line 5 now
        let moved = DIFF.replace(
            "@@ -1,3 +1,4 @@\n fn main() {",
            "@@ -1,3 +1,6 @@\n+// a\n+// b\n fn main() {",
        );
        let files = split_diff(&moved, false);
        assert!(reanchor(&mut comments, &files));
        assert_eq!(comments[0].lines[0].number, 5);
        assert!(!comments[0].outdated);
        // the line is gone
        let files = split_diff(&DIFF.replace("+    more();\n", ""), false);
        assert!(reanchor(&mut comments, &files));
        assert!(comments[0].outdated);
        // (still shown, under the file's name, and sent)
        let rows = ReviewView::rows(
            &RepoDiff {
                files,
                read: true,
                ..Default::default()
            },
            &comments,
        );
        assert_eq!(rows[1], Row::Comment { index: 0, part: 0 });
    }

    #[test]
    fn folders_in_a_repository() {
        assert!(is_in("C:\\work\\Repo\\.wt\\x", "c:/work/repo"));
        assert!(is_in("/tmp/repo", "/tmp/repo/"));
        assert!(!is_in("/tmp/repo2", "/tmp/repo"));
    }
}
