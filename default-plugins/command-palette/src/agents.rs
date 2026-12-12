//! The Agents page: every conversation with an AI agent on this machine (Claude Code and Codex),
//! the ones running now first, searched by what was said in them. It is apart from the AI tasks,
//! which are prompts to run.
//!
//! The palette cannot read the agents' files (it sees only its cache folder), so Zellij does:
//! `zellij --agents <cache folder> index` brings an index of them up to date in the cache folder
//! (see `agent_history` in Zellij), which the palette reads - `conversations.json` for the list,
//! a text file per conversation for its preview. `search` looks through the index and `live`
//! says which Claude Code processes run now. What runs where in Zellij comes from the hooks of
//! the Claude sessions (see `claude_sessions`).

use std::collections::BTreeMap;
use std::fs;

use serde::Deserialize;
use zellij_tile::prelude::run_command_with_env_variables_and_cwd;

use crate::claude_sessions::{Session, SessionState};
use crate::tasks::{self, HostCacheDir};

const INDEX_DIR: &str = "/cache/agent_index";
const CONVERSATIONS_FILE: &str = "/cache/agent_index/conversations.json";
const DENSITY_FILE: &str = "/cache/list_density";
const CONTEXT_KEY: &str = "command_palette_agents";
/// The index is brought up to date this often while the page is open.
pub const INDEX_INTERVAL: u64 = 60;

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Conversation {
    pub agent: String,
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub first_prompt: Option<String>,
    #[serde(default)]
    pub last_prompt: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub started: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub messages: u64,
    #[serde(default)]
    pub text: String,
}

/// A Claude Code process running now, as `zellij --agents live` says.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct LiveProcess {
    pub agent: String,
    pub id: String,
    pub pid: u32,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub started: u64,
    #[serde(default)]
    pub updated: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct SearchResult {
    pub agent: String,
    pub id: String,
    #[serde(default)]
    pub matches: usize,
    #[serde(default)]
    pub hits: Vec<Hit>,
}

/// A message of a conversation that matches a search.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Hit {
    // the message's line in the conversation's text file
    pub line: usize,
    pub role: String,
    pub time: u64,
    pub snippet: String,
}

/// A message, as the preview shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub user: bool,
    pub time: u64,
    pub text: String,
}

pub fn load_conversations() -> Vec<Conversation> {
    match fs::read(CONVERSATIONS_FILE) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            eprintln!("Failed to read {}: {}", CONVERSATIONS_FILE, e);
            vec![]
        }),
        Err(_) => vec![],
    }
}

/// The messages of a conversation, from its text file in the index.
pub fn load_messages(conversation: &Conversation) -> Vec<Message> {
    if conversation.text.is_empty() || conversation.text.contains(['/', '\\']) {
        return vec![];
    }
    let path = format!("{}/text/{}", INDEX_DIR, conversation.text);
    let Ok(text) = fs::read_to_string(path) else {
        return vec![];
    };
    text.lines().filter_map(parse_message).collect()
}

fn parse_message(line: &str) -> Option<Message> {
    let mut parts = line.splitn(3, '\t');
    let role = parts.next()?;
    let time = parts.next()?.parse().ok()?;
    let text = parts.next()?.trim_end_matches('\r');
    Some(Message {
        user: role == "user",
        time,
        text: unescape(text),
    })
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push_str("    "),
            Some(other) => out.push(other),
            None => {},
        }
    }
    out
}

/// Whether the lists are shown one row per entry (rather than with their details under them).
pub fn load_compact() -> bool {
    fs::read_to_string(DENSITY_FILE).map_or(false, |s| s.trim() == "compact")
}

pub fn save_compact(compact: bool) {
    let value = if compact { "compact" } else { "detailed" };
    if let Err(e) = fs::write(DENSITY_FILE, value) {
        eprintln!("Failed to save {}: {}", DENSITY_FILE, e);
    }
}

// Running Zellij for the index

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Index,
    Live,
    Search,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Job::Index => "index",
            Job::Live => "live",
            Job::Search => "search",
        }
    }
}

pub fn start(cache_dir: &HostCacheDir, job: Job, query: &str) {
    let mut command = vec!["zellij", "--agents", cache_dir.path.as_str(), job.name()];
    if job == Job::Search {
        command.extend(query.split_whitespace());
    }
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), job.name().to_owned());
    context.insert("query".to_owned(), query.to_owned());
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

#[derive(Debug)]
pub enum Outcome {
    Indexed(Result<(), String>),
    Live(Vec<LiveProcess>),
    Searched(String, Result<Vec<SearchResult>, String>),
}

/// What a command started by `start` came to, if this result is one's.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Outcome> {
    let job = context.get(CONTEXT_KEY)?;
    let error = || {
        let stderr = String::from_utf8_lossy(stderr);
        let line = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        if line.contains("--agents") || line.contains("Unrecognized") || line.contains("unexpected")
        {
            "this needs a newer zellij on the PATH".to_owned()
        } else if line.is_empty() {
            format!("zellij --agents failed ({:?})", exit_code)
        } else {
            line.to_owned()
        }
    };
    let lines = |stdout: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let ok = exit_code == Some(0);
    Some(match job.as_str() {
        "index" => Outcome::Indexed(if ok { Ok(()) } else { Err(error()) }),
        "live" => Outcome::Live(if ok {
            lines(stdout)
                .iter()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        } else {
            vec![]
        }),
        "search" => {
            let query = context.get("query").cloned().unwrap_or_default();
            let results = if ok {
                Ok(lines(stdout)
                    .iter()
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect())
            } else {
                Err(error())
            };
            Outcome::Searched(query, results)
        },
        _ => return None,
    })
}

// The entries of the page

/// Where a conversation that runs now is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LiveState {
    NeedsInput,
    Running,
    Idle,
}

impl LiveState {
    pub fn label(self) -> &'static str {
        match self {
            LiveState::NeedsInput => "needs input",
            LiveState::Running => "running",
            LiveState::Idle => "idle",
        }
    }
}

/// A conversation as the page lists it: from the index, what runs now, or both.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub agent: String,
    pub id: String,
    pub title: String,
    pub cwd: Option<String>,
    pub started: u64,
    pub updated: u64,
    pub messages: u64,
    pub last_prompt: Option<String>,
    // it runs now: how it is, and what it does (eg. the tool it runs)
    pub live: Option<(LiveState, Option<String>)>,
    // the Zellij session and pane it runs in, if it does
    pub zellij_session: Option<String>,
    pub pane: Option<u32>,
    // the messages that match the search
    pub hits: Vec<Hit>,
    // it is in the index (so it can be shown)
    pub indexed: bool,
    // the hooks of Claude sessions told where it runs (else that is not known)
    pub tracked: bool,
}

impl Entry {
    /// The state as a badge: "needs permission for Bash", "running Edit", "idle".
    pub fn badge(&self, now: u64) -> String {
        match &self.live {
            Some((LiveState::NeedsInput, Some(activity))) => format!("needs {}", activity),
            Some((LiveState::Running, Some(activity))) => format!("running {}", activity),
            Some((state, _)) => state.label().to_owned(),
            None => format!(
                "{} ago",
                tasks::format_duration(now.saturating_sub(self.updated))
            ),
        }
    }
    /// What the entry is, on one line: agent, folder, how many messages, where it runs.
    pub fn summary(&self, current_session: Option<&str>) -> String {
        let mut parts = vec![self.agent.clone()];
        // (where it runs first: the folder may be cut off)
        if self.live.is_some() {
            parts.push(match (&self.zellij_session, self.pane) {
                (Some(name), Some(_)) if Some(name.as_str()) == current_session => {
                    "in this session".to_owned()
                },
                (Some(name), _) => format!("in session {}", name),
                (None, _) if self.tracked => "outside Zellij".to_owned(),
                (None, _) => "running".to_owned(),
            });
        }
        if self.messages > 0 {
            parts.push(format!(
                "{} message{}",
                self.messages,
                if self.messages == 1 { "" } else { "s" }
            ));
        }
        if let Some(cwd) = &self.cwd {
            parts.push(home_as_tilde(cwd));
        }
        parts.join(" · ")
    }
    /// The agent and the folder's name, short.
    pub fn short_summary(&self) -> String {
        match self.cwd.as_deref().and_then(folder_name) {
            Some(folder) => format!("{} · {}", self.agent, folder),
            None => self.agent.clone(),
        }
    }
}

/// A path with the home folder as `~` (`C:\Users\<name>`, `/home/<name>`, `/Users/<name>`).
pub fn home_as_tilde(path: &str) -> String {
    for prefix in ["C:\\Users\\", "c:\\Users\\", "/home/", "/Users/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let (_user, after) = rest.split_at(rest.find(['/', '\\']).unwrap_or(rest.len()));
            return format!("~{}", after);
        }
    }
    path.to_owned()
}

fn folder_name(path: &str) -> Option<&str> {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
}

/// Which entries the page shows (<Tab> goes through them).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Live,
    Agent(String),
}

impl Filter {
    pub fn keeps(&self, entry: &Entry) -> bool {
        match self {
            Filter::All => true,
            Filter::Live => entry.live.is_some(),
            Filter::Agent(agent) => &entry.agent == agent,
        }
    }
    pub fn label(&self) -> String {
        match self {
            Filter::All => "All".to_owned(),
            Filter::Live => "Live".to_owned(),
            Filter::Agent(agent) => agent_label(agent).to_owned(),
        }
    }
}

pub fn agent_label(agent: &str) -> &str {
    match agent {
        "claude" => "Claude",
        "codex" => "Codex",
        other => other,
    }
}

/// The filters there are: all, live, then each agent that has conversations.
pub fn filters(entries: &[Entry]) -> Vec<(Filter, usize)> {
    let mut filters = vec![
        (Filter::All, entries.len()),
        (
            Filter::Live,
            entries.iter().filter(|e| e.live.is_some()).count(),
        ),
    ];
    let mut agents: Vec<&str> = entries.iter().map(|e| e.agent.as_str()).collect();
    agents.sort();
    agents.dedup();
    for agent in agents {
        let count = entries.iter().filter(|e| e.agent == agent).count();
        filters.push((Filter::Agent(agent.to_owned()), count));
    }
    filters
}

/// Every conversation: those in the index, with what runs now (from the hooks of Claude
/// sessions, else from Claude Code's process files), and those that run but are not in the index
/// yet. The ones that run come first (the ones that need input first of all), then the latest.
pub fn entries(
    conversations: &[Conversation],
    sessions: &[Session],
    processes: &[LiveProcess],
) -> Vec<Entry> {
    let mut entries: Vec<Entry> = conversations
        .iter()
        .map(|c| Entry {
            agent: c.agent.clone(),
            id: c.id.clone(),
            title: title_of(c.title.as_deref(), c.first_prompt.as_deref()),
            cwd: c.cwd.clone(),
            started: c.started,
            updated: c.updated,
            messages: c.messages,
            last_prompt: c
                .last_prompt
                .clone()
                .filter(|l| c.first_prompt.as_ref() != Some(l)),
            live: None,
            zellij_session: None,
            pane: None,
            hits: vec![],
            indexed: true,
            tracked: false,
        })
        .collect();
    let find = |entries: &mut Vec<Entry>, agent: &str, id: &str| {
        entries.iter().position(|e| e.agent == agent && e.id == id)
    };
    for process in processes {
        let live = Some((
            match process.status.as_deref() {
                Some("waiting") => LiveState::NeedsInput,
                Some("busy" | "shell") => LiveState::Running,
                _ => LiveState::Idle,
            },
            None,
        ));
        let index = match find(&mut entries, &process.agent, &process.id) {
            Some(index) => index,
            None => {
                entries.push(Entry {
                    agent: process.agent.clone(),
                    id: process.id.clone(),
                    title: title_of(process.name.as_deref(), None),
                    cwd: process.cwd.clone(),
                    started: process.started,
                    updated: process.updated.max(process.started),
                    messages: 0,
                    last_prompt: None,
                    live: None,
                    zellij_session: None,
                    pane: None,
                    hits: vec![],
                    indexed: false,
                    tracked: false,
                });
                entries.len() - 1
            },
        };
        let entry = &mut entries[index];
        entry.live = live;
        if let Some(name) = process.name.as_deref().filter(|n| !n.trim().is_empty()) {
            entry.title = name.to_owned();
        }
        entry.updated = entry.updated.max(process.updated);
    }
    // (the hooks know more: what it waits for or runs, and in which pane)
    for session in sessions.iter().filter(|s| s.is_live()) {
        let index = match find(&mut entries, "claude", &session.id) {
            Some(index) => index,
            None => {
                entries.push(Entry {
                    agent: "claude".to_owned(),
                    id: session.id.clone(),
                    title: session.title(),
                    cwd: Some(session.cwd.clone()).filter(|c| !c.is_empty()),
                    started: session.started,
                    updated: session.updated,
                    messages: 0,
                    last_prompt: None,
                    live: None,
                    zellij_session: None,
                    pane: None,
                    hits: vec![],
                    indexed: false,
                    tracked: false,
                });
                entries.len() - 1
            },
        };
        let entry = &mut entries[index];
        let (state, activity) = match &session.state {
            SessionState::NeedsInput => (LiveState::NeedsInput, session.activity.clone()),
            SessionState::Working => (LiveState::Running, session.activity.clone()),
            _ => (LiveState::Idle, None),
        };
        entry.live = Some((state, activity));
        entry.tracked = true;
        entry.zellij_session = session.zellij_session.clone();
        entry.pane = session.pane;
        entry.updated = entry.updated.max(session.updated);
        if let Some(title) = &session.claude_title {
            entry.title = title.clone();
        }
    }
    entries.sort_by_key(|e| {
        (
            e.live.as_ref().map_or(3, |(state, _)| *state as u8),
            std::cmp::Reverse(e.updated),
        )
    });
    entries
}

/// The entries that match a search, in its order, with the messages that match.
pub fn search_entries(all: &[Entry], results: &[SearchResult]) -> Vec<Entry> {
    results
        .iter()
        .filter_map(|r| {
            let mut entry = all
                .iter()
                .find(|e| e.agent == r.agent && e.id == r.id)?
                .clone();
            entry.hits = r.hits.clone();
            Some(entry)
        })
        .collect()
}

fn title_of(title: Option<&str>, first_prompt: Option<&str>) -> String {
    let title = title
        .filter(|t| !t.trim().is_empty())
        .or(first_prompt)
        .unwrap_or("(no prompt)");
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The command that continues a conversation in a new tab: as a fork (a new conversation with the
/// same history) if it runs now, so that two agents do not write to one conversation.
pub fn resume_command(entry: &Entry) -> Option<(String, Vec<String>)> {
    match entry.agent.as_str() {
        "claude" => {
            let mut args = vec!["--resume".to_owned(), entry.id.clone()];
            if entry.live.is_some() {
                args.push("--fork-session".to_owned());
            }
            Some((tasks::DEFAULT_AGENT.to_owned(), args))
        },
        "codex" => Some((
            "codex".to_owned(),
            vec!["resume".to_owned(), entry.id.clone()],
        )),
        _ => None,
    }
}

/// A snippet from a little before the first of the words in it, so that the words show in a
/// narrow row.
pub fn focus_snippet(snippet: &str, words: &[String], lead: usize) -> String {
    let Some(first) = word_ranges(snippet, words).iter().map(|r| r.start).min() else {
        return snippet.to_owned();
    };
    let chars_before = snippet[..first].chars().count();
    if chars_before <= lead + 1 {
        return snippet.to_owned();
    }
    let rest: String = snippet.chars().skip(chars_before - lead).collect();
    format!("…{}", rest.trim_start())
}

/// The words of a search, lowercase.
pub fn query_words(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

/// Where the words are in a line (byte ranges, for highlighting), if lowercasing it keeps its
/// length (else none are).
pub fn word_ranges(line: &str, words: &[String]) -> Vec<std::ops::Range<usize>> {
    let lower = line.to_lowercase();
    if lower.len() != line.len() {
        return vec![];
    }
    let mut ranges = vec![];
    for word in words.iter().filter(|w| !w.is_empty()) {
        let mut from = 0;
        while let Some(at) = lower[from..].find(word.as_str()) {
            let start = from + at;
            ranges.push(start..start + word.len());
            from = start + word.len();
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(agent: &str, id: &str, updated: u64) -> Conversation {
        Conversation {
            agent: agent.to_owned(),
            id: id.to_owned(),
            title: Some(format!("{} title", id)),
            updated,
            messages: 2,
            ..Default::default()
        }
    }

    #[test]
    fn live_conversations_come_first_and_ones_not_indexed_are_listed() {
        let conversations = vec![
            conversation("claude", "old", 10),
            conversation("codex", "new", 30),
            conversation("claude", "busy", 5),
        ];
        let processes = vec![
            LiveProcess {
                agent: "claude".to_owned(),
                id: "busy".to_owned(),
                pid: 1,
                cwd: None,
                status: Some("busy".to_owned()),
                name: Some("Busy one".to_owned()),
                started: 1,
                updated: 6,
            },
            LiveProcess {
                agent: "claude".to_owned(),
                id: "waits".to_owned(),
                pid: 2,
                cwd: Some("C:\\repo".to_owned()),
                status: Some("waiting".to_owned()),
                name: None,
                started: 1,
                updated: 2,
            },
        ];
        let entries = entries(&conversations, &[], &processes);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["waits", "busy", "new", "old"]);
        assert_eq!(entries[0].live, Some((LiveState::NeedsInput, None)));
        assert!(!entries[0].indexed);
        assert_eq!(entries[1].title, "Busy one");
        assert_eq!(entries[1].badge(100), "running");
        assert_eq!(entries[2].badge(90), "1m ago");
        let filters = filters(&entries);
        assert_eq!(
            filters,
            [
                (Filter::All, 4),
                (Filter::Live, 2),
                (Filter::Agent("claude".to_owned()), 3),
                (Filter::Agent("codex".to_owned()), 1),
            ]
        );
        let results = vec![SearchResult {
            agent: "claude".to_owned(),
            id: "old".to_owned(),
            matches: 1,
            hits: vec![],
        }];
        let found = search_entries(&entries, &results);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "old");
    }

    #[test]
    fn messages_are_read_from_their_text_lines() {
        let message = parse_message("assistant\t12\tline one\\nline\\ttwo \\\\n\r").unwrap();
        assert!(!message.user);
        assert_eq!(message.time, 12);
        assert_eq!(message.text, "line one\nline    two \\n");
        assert_eq!(
            word_ranges("Foo bar foo", &["foo".to_owned()]),
            vec![0..3, 8..11]
        );
        assert_eq!(home_as_tilde("C:\\Users\\me\\src\\x"), "~\\src\\x");
        assert_eq!(home_as_tilde("/home/me"), "~");
        let words = ["needle".to_owned()];
        assert_eq!(
            focus_snippet("…a long way before the needle here", &words, 4),
            "…the needle here"
        );
        assert_eq!(focus_snippet("the needle", &words, 4), "the needle");
        assert_eq!(home_as_tilde("D:\\work"), "D:\\work");
    }
}
