//! Checkpoints of a repository's working tree at the start and end of each AI agent's turn (see
//! `zellij --agents <cache> checkpoint`, in Zellij's `checkpoints`): the timeline page (the files
//! each turn changed, undo to before a turn), and what the review asks of them (which turn, and
//! so which prompt, wrote a line).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use zellij_tile::prelude::*;

use crate::agents::{self, Conversation};
use crate::tasks::HostCacheDir;

pub const CONTEXT_KEY: &str = "checkpoint";
const REPO_KEY: &str = "checkpoint_repo";
const FILE_KEY: &str = "checkpoint_file";
const TO_KEY: &str = "checkpoint_to";
const MOVE_KEY: &str = "checkpoint_move_branch";
const TELL_KEY: &str = "checkpoint_tell";
const LABEL_KEY: &str = "checkpoint_label";
const DRY_RUN_KEY: &str = "checkpoint_dry_run";

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub status: String,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Checkpoint {
    pub sha: String,
    pub kind: String,
    pub agent: Option<String>,
    pub conversation: Option<String>,
    pub pane: Option<String>,
    pub turn_start: Option<u64>,
    pub created: Option<u64>,
    pub head: Option<String>,
    #[serde(default)]
    pub files: Vec<FileChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BlameRange {
    pub line: usize,
    pub count: usize,
    pub sha: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Plan {
    pub to: String,
    #[serde(default)]
    pub restore: Vec<String>,
    #[serde(default)]
    pub delete: Vec<String>,
    pub branch: Option<String>,
    #[serde(default)]
    pub commits_since: Vec<Commit>,
    #[serde(default)]
    pub can_move_branch: bool,
    pub why_not: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Restored {
    pub restored: usize,
    pub deleted: usize,
    pub branch_moved: bool,
    pub index_restored: bool,
    pub undo: String,
}

/// The turn a checkpoint is for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Turn {
    pub agent: String,
    pub conversation: Option<String>,
    pub pane: u32,
    pub turn_start: Option<u64>,
}

fn run(
    cache_dir: &HostCacheDir,
    command: &str,
    repo: &str,
    args: &[&str],
    mut context: BTreeMap<String, String>,
) {
    let mut words = vec![
        "zellij",
        "--agents",
        cache_dir.path.as_str(),
        "checkpoint",
        command,
        "--repo",
        repo,
    ];
    words.extend_from_slice(args);
    context.insert(CONTEXT_KEY.to_owned(), command.to_owned());
    context.insert(REPO_KEY.to_owned(), repo.to_owned());
    run_command_with_env_variables_and_cwd(
        &words,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

/// A checkpoint of `repo` (`kind`: "start" or "end" of `turn`).
pub fn save(cache_dir: &HostCacheDir, repo: &str, kind: &str, turn: &Turn) {
    let pane = turn.pane.to_string();
    let start = turn.turn_start.map(|t| t.to_string());
    let mut args = vec![
        "--kind",
        kind,
        "--agent",
        turn.agent.as_str(),
        "--pane",
        pane.as_str(),
    ];
    if let Some(conversation) = &turn.conversation {
        args.extend(["--conversation", conversation.as_str()]);
    }
    if let Some(start) = &start {
        args.extend(["--turn-start", start.as_str()]);
    }
    run(cache_dir, "save", repo, &args, BTreeMap::new());
}

pub fn log(cache_dir: &HostCacheDir, repo: &str) {
    run(cache_dir, "log", repo, &["--max", "300"], BTreeMap::new());
}

/// What changed from checkpoint `from` (none: what `to` itself brought) to `to`, in `path`
/// (relative to the repository's top) or everywhere: in a floating pane, paged by git.
pub fn open_diff(repo: &str, from: Option<&str>, to: &str, path: Option<&str>) {
    let mut args = match from {
        Some(from) => vec!["diff".to_owned(), from.to_owned(), to.to_owned()],
        None => vec!["show".to_owned(), "--format=".to_owned(), to.to_owned()],
    };
    if let Some(path) = path {
        args.push("--".to_owned());
        args.push(format!(":(top){}", path));
    }
    let command = CommandToRun {
        path: std::path::PathBuf::from("git"),
        args,
        cwd: Some(std::path::PathBuf::from(repo)),
        border_style: None,
    };
    open_command_pane_floating(command, None, BTreeMap::new());
}

/// Which checkpoint wrote each line of `file` (relative to `repo`, its root).
pub fn blame(cache_dir: &HostCacheDir, repo: &str, file: &str) {
    let context = BTreeMap::from([(FILE_KEY.to_owned(), file.to_owned())]);
    run(cache_dir, "blame", repo, &["--file", file], context);
}

/// What restoring checkpoint `to` would do (`label`: what it is to the timeline).
pub fn plan(cache_dir: &HostCacheDir, repo: &str, to: &str, label: &str) {
    let context = BTreeMap::from([
        (TO_KEY.to_owned(), to.to_owned()),
        (LABEL_KEY.to_owned(), label.to_owned()),
        (DRY_RUN_KEY.to_owned(), "true".to_owned()),
    ]);
    run(
        cache_dir,
        "restore",
        repo,
        &["--to", to, "--dry-run"],
        context,
    );
}

/// Restores checkpoint `to` (`tell`: then tell the agent in pane `tell` so).
pub fn restore(
    cache_dir: &HostCacheDir,
    repo: &str,
    to: &str,
    move_branch: bool,
    tell: Option<(u32, String)>,
) {
    let mut context = BTreeMap::from([(TO_KEY.to_owned(), to.to_owned())]);
    let mut args = vec!["--to", to];
    if move_branch {
        args.push("--move-branch");
        context.insert(MOVE_KEY.to_owned(), "true".to_owned());
    }
    if let Some((pane, label)) = tell {
        context.insert(TELL_KEY.to_owned(), pane.to_string());
        context.insert(LABEL_KEY.to_owned(), label);
    }
    run(cache_dir, "restore", repo, &args, context);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Saved {
        repo: String,
    },
    Log {
        repo: String,
        checkpoints: Vec<Checkpoint>,
    },
    Blame {
        repo: String,
        file: String,
        ranges: Vec<BlameRange>,
    },
    Plan {
        repo: String,
        plan: Plan,
        label: String,
    },
    Restored {
        repo: String,
        restored: Restored,
        branch_asked: bool,
        tell: Option<(u32, String)>,
    },
    /// (`not_a_repository`: it isn't one: not to ask again)
    Failed {
        repo: String,
        command: String,
        error: String,
        not_a_repository: bool,
    },
}

pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Outcome> {
    let command = context.get(CONTEXT_KEY)?.clone();
    let repo = context.get(REPO_KEY).cloned().unwrap_or_default();
    let stdout = String::from_utf8_lossy(stdout);
    if exit_code != Some(0) {
        let error = String::from_utf8_lossy(stderr).trim().to_owned();
        let error = if error.is_empty() {
            format!("exit code {:?}", exit_code)
        } else {
            error
        };
        return Some(Outcome::Failed {
            not_a_repository: error.contains("not in a git repository"),
            repo,
            command,
            error,
        });
    }
    let lines = || stdout.lines().filter(|l| !l.trim().is_empty());
    let parse_failed = |what: &str| Outcome::Failed {
        repo: repo.clone(),
        command: command.clone(),
        error: format!("couldn't read its {} (an older zellij?)", what),
        not_a_repository: false,
    };
    Some(match command.as_str() {
        "save" => Outcome::Saved { repo },
        "log" => Outcome::Log {
            checkpoints: lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
            repo,
        },
        "blame" => Outcome::Blame {
            file: context.get(FILE_KEY).cloned().unwrap_or_default(),
            ranges: lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect(),
            repo,
        },
        "restore" if context.contains_key(DRY_RUN_KEY) => {
            match lines().next().and_then(|l| serde_json::from_str(l).ok()) {
                Some(plan) => Outcome::Plan {
                    plan,
                    label: context.get(LABEL_KEY).cloned().unwrap_or_default(),
                    repo,
                },
                None => parse_failed("plan"),
            }
        },
        "restore" => match lines().next().and_then(|l| serde_json::from_str(l).ok()) {
            Some(restored) => Outcome::Restored {
                restored,
                branch_asked: context.contains_key(MOVE_KEY),
                tell: context
                    .get(TELL_KEY)
                    .and_then(|pane| pane.parse().ok())
                    .map(|pane| (pane, context.get(LABEL_KEY).cloned().unwrap_or_default())),
                repo,
            },
            None => parse_failed("result"),
        },
        _ => return None,
    })
}

/// The prompt that started a turn: the conversation's last message from the user before it
/// started working (`turn_start`), as the index has it: its line in the conversation's text (to
/// open it there) and what it says.
pub fn prompt_of(conversation: &Conversation, turn_start: u64) -> Option<(usize, String)> {
    prompt_in(&agents::load_messages(conversation), turn_start)
}

fn prompt_in(messages: &[agents::Message], turn_start: u64) -> Option<(usize, String)> {
    // (a few seconds' slack: the agent says it works a moment after the prompt was sent)
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.user && m.time <= turn_start + 5)
        .last()
        .map(|(line, m)| (line, m.text.clone()))
}

/// Which checkpoint wrote line `line` (from 1) of a file, from its blame: none if it changed
/// since the last checkpoint (or isn't known).
pub fn sha_of_line(ranges: &[BlameRange], line: usize) -> Option<&str> {
    ranges
        .iter()
        .find(|r| r.line <= line && line < r.line + r.count)
        .and_then(|r| r.sha.as_deref())
}

/// What a checkpoint is, to people: "Claude's turn", "Edited between turns", "Before an undo".
pub fn kind_label(checkpoint: &Checkpoint) -> String {
    match checkpoint.kind.as_str() {
        "end" => format!("{}'s turn", agent_label(checkpoint.agent.as_deref())),
        "start" => "Edited between turns".to_owned(),
        "undo" => "Before an undo".to_owned(),
        other => other.to_owned(),
    }
}

fn agent_label(agent: Option<&str>) -> String {
    agent
        .map(|a| {
            AiAgent::from_name(a)
                .map(|a| a.label().to_owned())
                .or_else(|| AiAgent::from_status_app(a).map(|a| a.label().to_owned()))
                .unwrap_or_else(|| a.to_owned())
        })
        .unwrap_or_else(|| "The agent".to_owned())
}

pub fn ago(now: u64, then: u64) -> String {
    let seconds = now.saturating_sub(then);
    match seconds {
        0..=59 => format!("{}s ago", seconds),
        60..=3599 => format!("{}m ago", seconds / 60),
        3600..=86399 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

/// A checkpoint as the timeline shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub checkpoint: Checkpoint,
    /// the checkpoint before it (undoing it restores that one), if it is known
    pub before: Option<String>,
    /// the prompt of its turn (its line in the conversation, what it says)
    pub prompt: Option<(usize, String)>,
}

/// Restoring a checkpoint: what it would do, to say yes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirm {
    pub plan: Plan,
    pub label: String,
    pub tell: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Changed,
    Unhandled,
    Close,
    Refresh,
    /// what restoring `to` would do (`label`: what it is)
    Plan {
        to: String,
        label: String,
    },
    Restore {
        to: String,
        move_branch: bool,
        tell: bool,
        label: String,
    },
    /// the conversation of a turn, at its prompt (`line`, if the index has it; else it is looked
    /// up by `turn_start`, once the conversation is indexed)
    OpenConversation {
        agent: String,
        id: String,
        turn_start: Option<u64>,
        line: Option<usize>,
    },
    /// what changed from checkpoint `from` (none: from nothing) to `to`, in `path` or all
    OpenDiff {
        from: Option<String>,
        to: String,
        path: Option<String>,
    },
}

/// What can be done to the selected row: by key, click or its menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// show or hide the files of its checkpoint
    Toggle,
    /// the diff of its checkpoint, or of its file
    Diff,
    Conversation,
    Undo,
}

impl Command {
    pub fn name(self) -> &'static str {
        match self {
            Command::Toggle => "toggle",
            Command::Diff => "diff",
            Command::Conversation => "conversation",
            Command::Undo => "undo",
        }
    }
    pub fn from_name(name: &str) -> Option<Command> {
        [
            Command::Toggle,
            Command::Diff,
            Command::Conversation,
            Command::Undo,
        ]
        .into_iter()
        .find(|command| command.name() == name)
    }
}

/// The page of a repository's checkpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineView {
    pub repo: String,
    /// the agent's pane it was opened from (its turns stand out; it can be told of an undo)
    pub pane: Option<u32>,
    pub entries: Option<Vec<Entry>>,
    pub error: Option<String>,
    pub selected: usize,
    pub expanded: BTreeSet<String>,
    scroll: usize,
    pub confirm: Option<Confirm>,
    /// waiting for git: what for
    pub busy: Option<String>,
    /// the checkpoint to select (and open) once the checkpoints are read
    pub select: Option<String>,
}

/// A row of the timeline: a checkpoint, or one of its files.
enum Row<'a> {
    Checkpoint(&'a Entry),
    File(&'a Entry, &'a FileChange),
}

impl TimelineView {
    pub fn new(repo: &str, pane: Option<u32>) -> Self {
        TimelineView {
            repo: repo.to_owned(),
            pane,
            entries: None,
            error: None,
            selected: 0,
            expanded: BTreeSet::new(),
            scroll: 0,
            confirm: None,
            busy: None,
            select: None,
        }
    }
    /// The checkpoints `log` gave (newest first), their prompts looked up in `conversations`.
    pub fn set_log(&mut self, checkpoints: &[Checkpoint], conversations: &[Conversation]) {
        let mut messages: BTreeMap<(String, String), Vec<agents::Message>> = BTreeMap::new();
        let entries: Vec<Entry> = checkpoints
            .iter()
            .enumerate()
            .map(|(index, checkpoint)| {
                let prompt = match (
                    &checkpoint.agent,
                    &checkpoint.conversation,
                    checkpoint.turn_start,
                ) {
                    (Some(agent), Some(id), Some(start)) if checkpoint.kind == "end" => {
                        let key = (agent.clone(), id.clone());
                        let loaded = messages.entry(key).or_insert_with(|| {
                            conversations
                                .iter()
                                .find(|c| &c.agent == agent && &c.id == id)
                                .map(agents::load_messages)
                                .unwrap_or_default()
                        });
                        prompt_in(loaded, start)
                    },
                    _ => None,
                };
                Entry {
                    checkpoint: checkpoint.clone(),
                    before: checkpoints.get(index + 1).map(|c| c.sha.clone()),
                    prompt,
                }
            })
            .collect();
        // (the first time, its newest turn is open)
        if self.entries.is_none() {
            if let Some(entry) = entries.iter().find(|e| e.checkpoint.kind == "end") {
                self.expanded.insert(entry.checkpoint.sha.clone());
            }
        }
        self.entries = Some(entries);
        self.error = None;
        if let Some(sha) = self.select.take() {
            if self.select_row(&sha, None) {
                self.expanded.insert(sha);
            } else {
                self.error = Some("that turn's checkpoint isn't among these".to_owned());
            }
        }
        let rows = self.rows().len();
        self.selected = self.selected.min(rows.saturating_sub(1));
    }
    fn rows(&self) -> Vec<Row<'_>> {
        let mut rows = vec![];
        for entry in self.entries.iter().flatten() {
            rows.push(Row::Checkpoint(entry));
            if self.expanded.contains(&entry.checkpoint.sha) {
                rows.extend(entry.checkpoint.files.iter().map(|f| Row::File(entry, f)));
            }
        }
        rows
    }
    fn selected_entry(&self) -> Option<&Entry> {
        match self.rows().get(self.selected)? {
            Row::Checkpoint(entry) | Row::File(entry, _) => Some(entry),
        }
    }
    pub fn handle_key(&mut self, key: &KeyWithModifier) -> Action {
        let plain = key.has_no_modifiers();
        if let Some(confirm) = &mut self.confirm {
            return match key.bare_key {
                BareKey::Esc | BareKey::Char('n') if plain => {
                    self.confirm = None;
                    Action::Changed
                },
                BareKey::Char('t') if plain => {
                    confirm.tell = !confirm.tell;
                    Action::Changed
                },
                BareKey::Char('y') | BareKey::Enter if plain => {
                    let action = Action::Restore {
                        to: confirm.plan.to.clone(),
                        move_branch: false,
                        tell: confirm.tell,
                        label: confirm.label.clone(),
                    };
                    self.confirm = None;
                    action
                },
                BareKey::Char('b') if plain && confirm.plan.can_move_branch => {
                    let action = Action::Restore {
                        to: confirm.plan.to.clone(),
                        move_branch: true,
                        tell: confirm.tell,
                        label: confirm.label.clone(),
                    };
                    self.confirm = None;
                    action
                },
                _ => Action::Changed,
            };
        }
        let rows = self.rows().len();
        match key.bare_key {
            BareKey::Esc | BareKey::Char('q') if plain => return Action::Close,
            BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => return Action::Close,
            BareKey::Down | BareKey::Char('j') if plain => {
                self.selected = (self.selected + 1).min(rows.saturating_sub(1))
            },
            BareKey::Up | BareKey::Char('k') if plain => {
                self.selected = self.selected.saturating_sub(1)
            },
            BareKey::PageDown => self.selected = (self.selected + 10).min(rows.saturating_sub(1)),
            BareKey::PageUp => self.selected = self.selected.saturating_sub(10),
            BareKey::Home | BareKey::Char('g') if plain => self.selected = 0,
            BareKey::End | BareKey::Char('G') => self.selected = rows.saturating_sub(1),
            BareKey::Char('r') if plain => return Action::Refresh,
            BareKey::Enter if plain => {
                let on_file = matches!(self.rows().get(self.selected), Some(Row::File(..)));
                return self.command(if on_file {
                    Command::Diff
                } else {
                    Command::Toggle
                });
            },
            BareKey::Char(' ') if plain => return self.command(Command::Toggle),
            BareKey::Right | BareKey::Char('l') if plain => self.set_open(true),
            BareKey::Left | BareKey::Char('h') if plain => self.set_open(false),
            BareKey::Char('d') if plain => return self.command(Command::Diff),
            BareKey::Char('o') if plain => return self.command(Command::Conversation),
            BareKey::Char('u') if plain => return self.command(Command::Undo),
            _ => return Action::Unhandled,
        }
        Action::Changed
    }
    /// Shows the files of the selected row's checkpoint (`open`), or hides them.
    fn set_open(&mut self, open: bool) {
        let Some(sha) = self.selected_entry().map(|e| e.checkpoint.sha.clone()) else {
            return;
        };
        if open {
            self.expanded.insert(sha.clone());
        } else {
            self.expanded.remove(&sha);
            // (back on its row when closed)
            if let Some(index) = self
                .rows()
                .iter()
                .position(|r| matches!(r, Row::Checkpoint(e) if e.checkpoint.sha == sha))
            {
                self.selected = index;
            }
        }
    }
    /// Does `command` to the selected row.
    pub fn command(&mut self, command: Command) -> Action {
        let Some(entry) = self.selected_entry().cloned() else {
            return Action::Changed;
        };
        let checkpoint = &entry.checkpoint;
        match command {
            Command::Toggle => {
                let open = self.expanded.contains(&checkpoint.sha);
                self.set_open(!open);
                Action::Changed
            },
            Command::Diff => {
                let path = match self.rows().get(self.selected) {
                    Some(Row::File(_, file)) => Some(file.path.clone()),
                    _ => None,
                };
                if path.is_none() && checkpoint.files.is_empty() {
                    self.error = Some("nothing changed in it".to_owned());
                    return Action::Changed;
                }
                Action::OpenDiff {
                    from: entry.before.clone(),
                    to: checkpoint.sha.clone(),
                    path,
                }
            },
            Command::Conversation => match (&checkpoint.agent, &checkpoint.conversation) {
                (Some(agent), Some(id)) => Action::OpenConversation {
                    agent: agent.clone(),
                    id: id.clone(),
                    turn_start: checkpoint.turn_start,
                    line: entry.prompt.as_ref().map(|(line, _)| *line),
                },
                (None, _) => {
                    self.error = Some("no agent's turn made it".to_owned());
                    Action::Changed
                },
                (Some(_), None) => {
                    self.error = Some("its agent didn't say which conversation it was".to_owned());
                    Action::Changed
                },
            },
            Command::Undo => {
                let now = crate::tasks::now();
                let when = checkpoint.created.map(|t| ago(now, t)).unwrap_or_default();
                // (an undo's checkpoint is restored itself: that undoes the undo)
                if checkpoint.kind == "undo" {
                    return Action::Plan {
                        to: checkpoint.sha.clone(),
                        label: format!("Back to how things were before the undo ({})", when),
                    };
                }
                match &entry.before {
                    Some(before) => Action::Plan {
                        to: before.clone(),
                        label: format!("Undo to before {} ({})", kind_label(checkpoint), when),
                    },
                    None => {
                        self.error = Some("there's no checkpoint from before it".to_owned());
                        Action::Changed
                    },
                }
            },
        }
    }
    /// The commands of the selected row's menu, and what they say.
    pub fn menu(&self) -> Vec<(String, Command)> {
        let Some(entry) = self.selected_entry() else {
            return vec![];
        };
        let checkpoint = &entry.checkpoint;
        let on_file = matches!(self.rows().get(self.selected), Some(Row::File(..)));
        let open = self.expanded.contains(&checkpoint.sha);
        let mut menu = vec![];
        if on_file {
            menu.push(("Show this file's change".to_owned(), Command::Diff));
            menu.push(("Hide the files of its turn".to_owned(), Command::Toggle));
        } else {
            if !checkpoint.files.is_empty() {
                menu.push((
                    if open {
                        "Hide its files"
                    } else {
                        "Show its files"
                    }
                    .to_owned(),
                    Command::Toggle,
                ));
            }
            menu.push(("Show its changes".to_owned(), Command::Diff));
        }
        if checkpoint.agent.is_some() && checkpoint.conversation.is_some() {
            menu.push((
                match &entry.prompt {
                    Some((_, prompt)) => format!(
                        "Open its conversation: “{}”",
                        crate::truncate(
                            &prompt.split_whitespace().collect::<Vec<_>>().join(" "),
                            40
                        )
                    ),
                    None => "Open its conversation".to_owned(),
                },
                Command::Conversation,
            ));
        }
        if checkpoint.kind == "undo" {
            menu.push(("Undo this undo…".to_owned(), Command::Undo));
        } else if entry.before.is_some() {
            menu.push((
                if on_file {
                    "Undo its whole turn…"
                } else {
                    "Undo to before it…"
                }
                .to_owned(),
                Command::Undo,
            ));
        }
        menu
    }
    /// The row at line `line` of the page, if any.
    pub fn row_at(&self, line: usize) -> Option<usize> {
        // (the list starts on the 3rd row)
        let index = self.scroll + line.checked_sub(2)?;
        (index < self.rows().len()).then_some(index)
    }
    /// The checkpoint and file (if one) of row `index`: to find it again.
    pub fn row_key(&self, index: usize) -> Option<(String, Option<String>)> {
        match self.rows().get(index)? {
            Row::Checkpoint(e) => Some((e.checkpoint.sha.clone(), None)),
            Row::File(e, f) => Some((e.checkpoint.sha.clone(), Some(f.path.clone()))),
        }
    }
    /// Selects the row of checkpoint `sha` (and file `path`): whether it is there.
    pub fn select_row(&mut self, sha: &str, path: Option<&str>) -> bool {
        let found = self.rows().iter().position(|row| match (row, path) {
            (Row::Checkpoint(e), None) => e.checkpoint.sha == sha,
            (Row::File(e, f), Some(path)) => e.checkpoint.sha == sha && f.path == path,
            _ => false,
        });
        if let Some(index) = found {
            self.selected = index;
        }
        found.is_some()
    }
    /// A click on line `line`: selects its row; on a checkpoint shows or hides its files, on a
    /// file shows its change.
    pub fn click(&mut self, line: usize) -> Action {
        let Some(index) = self.row_at(line) else {
            return Action::Unhandled;
        };
        self.selected = index;
        let on_file = matches!(self.rows().get(index), Some(Row::File(..)));
        self.command(if on_file {
            Command::Diff
        } else {
            Command::Toggle
        })
    }
    pub fn hints(&self) -> &'static str {
        if self.confirm.is_some() {
            return "<y> restore the files  <b> and move the branch back  <t> tell the agent  <Esc> cancel";
        }
        "<↑↓> select  <Enter> files / a file's change  <d> changes  <u> undo  <o> its conversation  right-click: more"
    }
    pub fn keys() -> Vec<(&'static str, String)> {
        vec![
            ("↑↓ / j k", "select".to_owned()),
            (
                "Enter / Space / → ←",
                "show or hide the files it changed (on a file, Enter shows its change)".to_owned(),
            ),
            ("d", "show its changes (on a file: that file's)".to_owned()),
            (
                "click",
                "show or hide its files; on a file, show its change".to_owned(),
            ),
            ("right-click", "what can be done to it".to_owned()),
            (
                "u",
                "undo to before it (on \"Before an undo\": undo that undo)".to_owned(),
            ),
            (
                "o",
                "open its conversation at the prompt of its turn".to_owned(),
            ),
            ("r", "read the checkpoints again".to_owned()),
            (
                "y / b / t",
                "when restoring: the files / and move the branch back / tell the agent".to_owned(),
            ),
            ("Esc", "close (or cancel)".to_owned()),
        ]
    }
    pub fn render(&mut self, rows: usize, cols: usize, now: u64) {
        let line = |text: Text, y: usize| print_text_with_coordinates(text, 0, y, Some(cols), None);
        let title = format!(" Checkpoints of {}", agents::home_as_tilde(&self.repo));
        line(
            Text::from(crate::truncate_start(&title, cols)).color_range(2, ..),
            0,
        );
        if let Some(confirm) = self.confirm.clone() {
            return self.render_confirm(&confirm, rows, cols);
        }
        let status = match (&self.busy, &self.error, &self.entries) {
            (Some(busy), _, _) => format!(" {}…", busy),
            (_, Some(error), _) => format!(" {}", error),
            (_, _, None) => " reading…".to_owned(),
            (_, _, Some(entries)) if entries.is_empty() => {
                " none yet: they're taken at the start and end of each turn of an agent working here".to_owned()
            },
            (_, _, Some(entries)) => format!(" {} checkpoints, newest first", entries.len()),
        };
        let status_text = Text::from(crate::truncate(&status, cols));
        line(
            if self.error.is_some() && self.busy.is_none() {
                status_text.error_color_all()
            } else {
                status_text.dim_all()
            },
            1,
        );
        let height = rows.saturating_sub(2);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + height {
            self.scroll = self.selected + 1 - height;
        }
        let all = self.rows();
        let pane = self.pane.map(|p| p.to_string());
        for (offset, row) in all.iter().skip(self.scroll).take(height).enumerate() {
            let index = self.scroll + offset;
            let selected = index == self.selected;
            let text = match row {
                Row::Checkpoint(entry) => {
                    let c = &entry.checkpoint;
                    let mark = if self.expanded.contains(&c.sha) {
                        "▾"
                    } else {
                        "▸"
                    };
                    let (added, removed) = c.files.iter().fold((0, 0), |(a, r), f| {
                        (a + f.added.unwrap_or(0), r + f.removed.unwrap_or(0))
                    });
                    let files = match c.files.len() {
                        1 => "1 file".to_owned(),
                        n => format!("{} files", n),
                    };
                    let when = c.created.map(|t| ago(now, t)).unwrap_or_default();
                    let prompt = entry
                        .prompt
                        .as_ref()
                        .map(|(_, p)| {
                            format!("  “{}”", p.split_whitespace().collect::<Vec<_>>().join(" "))
                        })
                        .unwrap_or_default();
                    let label = kind_label(c);
                    let text = format!(
                        " {} {:<22} {:>8}  {} +{} −{}{}",
                        mark, label, when, files, added, removed, prompt
                    );
                    let mut shown = Text::from(crate::truncate(&text, cols));
                    // (the turns of the agent it was opened from stand out)
                    let ours = pane.is_some() && c.pane == pane && c.kind == "end";
                    let label_end = 3 + label.chars().count().max(22);
                    shown = if c.kind == "end" {
                        shown.color_range(if ours { 3 } else { 2 }, 3..label_end.min(cols))
                    } else {
                        shown.dim_range(3..label_end.min(cols))
                    };
                    shown
                },
                Row::File(_, file) => {
                    let counts = match (file.added, file.removed) {
                        (Some(a), Some(r)) => format!("+{} −{}", a, r),
                        _ => "binary".to_owned(),
                    };
                    let text = format!("     {} {}  {}", file.status, file.path, counts);
                    let color = match file.status.as_str() {
                        "A" => 2,
                        "D" => 1,
                        _ => 0,
                    };
                    Text::from(crate::truncate(&text, cols)).color_range(color, 5..6)
                },
            };
            let text = if selected { text.selected() } else { text };
            line(text, 2 + offset);
        }
    }
    fn render_confirm(&self, confirm: &Confirm, rows: usize, cols: usize) {
        let mut y = 2;
        let line = |text: Text, y: &mut usize| {
            if *y + 1 < rows {
                print_text_with_coordinates(text, 0, *y, Some(cols), None);
            }
            *y += 1;
        };
        let plan = &confirm.plan;
        line(
            Text::from(crate::truncate(&format!(" {}", confirm.label), cols)).color_range(3, ..),
            &mut y,
        );
        y += 1;
        let summary = if plan.restore.is_empty() && plan.delete.is_empty() {
            " The files are already as they were then.".to_owned()
        } else {
            format!(
                " Restores {} {}, deletes {} made since. Ignored files are left alone.",
                plan.restore.len(),
                if plan.restore.len() == 1 {
                    "file"
                } else {
                    "files"
                },
                plan.delete.len()
            )
        };
        line(Text::from(crate::truncate(&summary, cols)), &mut y);
        let shown = 8;
        for path in plan.restore.iter().take(shown) {
            line(
                Text::from(crate::truncate(&format!("   restore  {}", path), cols)).dim_range(..10),
                &mut y,
            );
        }
        for path in plan.delete.iter().take(shown) {
            line(
                Text::from(crate::truncate(&format!("   delete   {}", path), cols))
                    .error_color_range(3..9),
                &mut y,
            );
        }
        let more =
            plan.restore.len().saturating_sub(shown) + plan.delete.len().saturating_sub(shown);
        if more > 0 {
            line(
                Text::from(format!("   … and {} more", more)).dim_all(),
                &mut y,
            );
        }
        y += 1;
        if !plan.commits_since.is_empty() {
            let branch = plan.branch.clone().unwrap_or_else(|| "HEAD".to_owned());
            let text = format!(
                " {} {} on {} since. The branch stays on them, unless you move it back:",
                plan.commits_since.len(),
                if plan.commits_since.len() == 1 {
                    "commit"
                } else {
                    "commits"
                },
                branch
            );
            line(Text::from(crate::truncate(&text, cols)), &mut y);
            for commit in plan.commits_since.iter().take(5) {
                let text = format!(
                    "   {} {}",
                    &commit.sha[..commit.sha.len().min(8)],
                    commit.subject
                );
                line(
                    Text::from(crate::truncate(&text, cols)).dim_range(..11),
                    &mut y,
                );
            }
            let text = if plan.can_move_branch {
                " <b> also moves it back (they're kept: undo this to get them back)".to_owned()
            } else {
                format!(
                    " It can't be moved back: {}",
                    plan.why_not.clone().unwrap_or_default()
                )
            };
            line(Text::from(crate::truncate(&text, cols)).dim_all(), &mut y);
            y += 1;
        }
        let tell = format!(
            " [{}] tell the agent its files were restored (<t>)",
            if confirm.tell { "x" } else { " " }
        );
        line(Text::from(crate::truncate(&tell, cols)), &mut y);
        line(
            Text::from(" A checkpoint of how things are now is taken first: this can be undone.")
                .dim_all(),
            &mut y,
        );
    }
}

/// What the agent is told after its files were restored.
pub fn told(label: &str, restored: &Restored) -> String {
    format!(
        "Note: I restored the files of this repository ({}): {} restored, {} deleted{}. Re-read \
         any file before you change it again.",
        label.to_lowercase(),
        restored.restored,
        restored.deleted,
        if restored.branch_moved {
            ", and the branch moved back"
        } else {
            ""
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(user: bool, time: u64, text: &str) -> agents::Message {
        agents::Message {
            user,
            time,
            text: text.to_owned(),
        }
    }

    #[test]
    fn a_turn_s_prompt_is_the_last_one_sent_before_it_started() {
        let messages = vec![
            message(true, 100, "first"),
            message(false, 110, "reply"),
            message(true, 200, "fix the bar"),
            message(false, 230, "done"),
            message(true, 300, "later"),
        ];
        assert_eq!(
            prompt_in(&messages, 202),
            Some((2, "fix the bar".to_owned()))
        );
        assert_eq!(prompt_in(&messages, 50), None);
    }

    #[test]
    fn blame_says_which_checkpoint_wrote_a_line() {
        let ranges = vec![
            BlameRange {
                line: 1,
                count: 2,
                sha: Some("a".to_owned()),
            },
            BlameRange {
                line: 3,
                count: 1,
                sha: None,
            },
        ];
        assert_eq!(sha_of_line(&ranges, 2), Some("a"));
        assert_eq!(sha_of_line(&ranges, 3), None);
        assert_eq!(sha_of_line(&ranges, 9), None);
    }

    #[test]
    fn undo_restores_the_checkpoint_before_a_turn_and_asks_first() {
        let checkpoint = |sha: &str, kind: &str| Checkpoint {
            sha: sha.to_owned(),
            kind: kind.to_owned(),
            agent: Some("claude".to_owned()),
            files: vec![FileChange {
                path: "a.rs".to_owned(),
                status: "M".to_owned(),
                added: Some(1),
                removed: Some(0),
            }],
            ..Default::default()
        };
        let mut view = TimelineView::new("/repo", None);
        view.set_log(
            &[checkpoint("end2", "end"), checkpoint("start1", "start")],
            &[],
        );
        // (the newest turn is open: its file is the second row)
        assert!(view.expanded.contains("end2"));
        let action = view.handle_key(&KeyWithModifier::new(BareKey::Char('u')));
        assert!(matches!(action, Action::Plan { ref to, .. } if to == "start1"));
        view.confirm = Some(Confirm {
            plan: Plan {
                to: "start1".to_owned(),
                ..Default::default()
            },
            label: "x".to_owned(),
            tell: true,
        });
        // (the branch can't be moved: b does nothing)
        assert_eq!(
            view.handle_key(&KeyWithModifier::new(BareKey::Char('b'))),
            Action::Changed
        );
        assert!(matches!(
            view.handle_key(&KeyWithModifier::new(BareKey::Char('y'))),
            Action::Restore { ref to, move_branch: false, tell: true, .. } if to == "start1"
        ));
        // the oldest has nothing before it
        view.selected = 2;
        assert_eq!(
            view.handle_key(&KeyWithModifier::new(BareKey::Char('u'))),
            Action::Changed
        );
        assert!(view.error.is_some());
    }

    #[test]
    fn a_click_opens_or_closes_a_turn_and_on_a_file_shows_its_change() {
        let checkpoint = |sha: &str, kind: &str| Checkpoint {
            sha: sha.to_owned(),
            kind: kind.to_owned(),
            agent: Some("claude".to_owned()),
            conversation: Some("c1".to_owned()),
            turn_start: Some(100),
            files: vec![FileChange {
                path: "a.rs".to_owned(),
                status: "M".to_owned(),
                added: Some(1),
                removed: Some(0),
            }],
            ..Default::default()
        };
        let mut view = TimelineView::new("/repo", None);
        view.set_log(
            &[checkpoint("end2", "end"), checkpoint("start1", "start")],
            &[],
        );
        // (rows from line 2: the turn, its file, the start)
        assert_eq!(
            view.click(3),
            Action::OpenDiff {
                from: Some("start1".to_owned()),
                to: "end2".to_owned(),
                path: Some("a.rs".to_owned()),
            }
        );
        assert_eq!(view.click(2), Action::Changed);
        assert!(!view.expanded.contains("end2"));
        assert_eq!(view.click(9), Action::Unhandled);
        // (Enter on a turn shows its files again; o opens its conversation, indexed or not)
        assert_eq!(
            view.handle_key(&KeyWithModifier::new(BareKey::Enter)),
            Action::Changed
        );
        assert!(view.expanded.contains("end2"));
        assert_eq!(
            view.handle_key(&KeyWithModifier::new(BareKey::Char('o'))),
            Action::OpenConversation {
                agent: "claude".to_owned(),
                id: "c1".to_owned(),
                turn_start: Some(100),
                line: None,
            }
        );
        let menu: Vec<Command> = view.menu().into_iter().map(|(_, c)| c).collect();
        assert_eq!(
            menu,
            vec![
                Command::Toggle,
                Command::Diff,
                Command::Conversation,
                Command::Undo
            ]
        );
        assert!(view.select_row("end2", Some("a.rs")));
        assert_eq!(
            view.row_key(view.selected),
            Some(("end2".to_owned(), Some("a.rs".to_owned())))
        );
        assert_eq!(view.menu()[0].1, Command::Diff);
    }
}
