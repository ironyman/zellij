//! `zellij --agents <cache dir> index|search <query>|live`: the conversations of the AI agents on
//! this machine (Claude Code and Codex), for the command palette's Agents page. The palette runs
//! in WASM and sees only its cache folder, so this reads the agents' own files for it:
//!
//! - `index` brings an index of every conversation up to date in `<cache dir>/agent_index`: what
//!   each one is (`conversations.json`, which the palette reads) and its messages as text (a
//!   file per conversation in `text/`, which the palette reads to show one, and `search` looks
//!   through). Transcripts only grow, so only what was added to them since is read (`state.json`
//!   says how far each one was read); a transcript that is gone is dropped from the index too.
//! - `search <query>` prints the conversations whose messages (or title, or folder) have all the
//!   words of the query, best first, each as a JSON line with the messages that match best.
//! - `live` prints the Claude Code processes running now, from the files Claude Code keeps for
//!   them (`<claude config>/sessions/<pid>.json`), as JSON lines.
//!
//! Each agent's files are read by an adapter (`index_claude`, `index_codex`) into the same shape:
//! a `Conversation` and its `Message`s. The format of the index is the palette's too: see
//! `agents` in the command palette.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const INDEX_DIR: &str = "agent_index";
const TEXT_DIR: &str = "text";
const STATE_FILE: &str = "state.json";
const CONVERSATIONS_FILE: &str = "conversations.json";
const LOCK_FILE: &str = "index.lock";
/// Bumped when what is indexed changes, so that everything is read again.
const INDEX_VERSION: u32 = 2;
/// A lock older than this was left behind by an index that did not finish (killed).
const STALE_LOCK: Duration = Duration::from_secs(10 * 60);
/// How much of a message is kept (a reply can be very long).
const MAX_MESSAGE_CHARS: usize = 20_000;
/// How much of a prompt the conversation keeps (to show it).
const MAX_PROMPT_CHARS: usize = 300;
/// The index is saved every so many transcripts read, so that an index that is stopped (the first
/// one reads everything, which takes a while) goes on from there next time.
const SAVE_EVERY: usize = 50;
const MAX_RESULTS: usize = 100;
const HITS_PER_RESULT: usize = 3;
const SNIPPET_CHARS: usize = 220;

pub fn main(args: &[String]) -> i32 {
    let Some(cache_dir) = args.first().map(PathBuf::from) else {
        eprintln!("--agents needs the palette's cache folder");
        return 2;
    };
    let index_dir = cache_dir.join(INDEX_DIR);
    let result = match args.get(1).map(String::as_str) {
        Some("index") => index(&index_dir, &Sources::from_env()),
        Some("search") => {
            let query = args[2..].join(" ");
            search(&index_dir, &query, &mut io::stdout().lock())
        },
        Some("live") => live(&Sources::from_env(), &mut io::stdout().lock()),
        _ => Err("usage: --agents <cache dir> index|search <query>|live".to_owned()),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{}", e);
            1
        },
    }
}

/// Where the agents keep their files.
struct Sources {
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
}

impl Sources {
    fn from_env() -> Sources {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let dir = |env: &str, name: &str| {
            std::env::var_os(env)
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(name)))
        };
        Sources {
            claude: dir("CLAUDE_CONFIG_DIR", ".claude"),
            codex: dir("CODEX_HOME", ".codex"),
        }
    }
}

/// A conversation with an agent, as the palette reads it (`conversations.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    // "claude" or "codex"
    pub agent: String,
    pub id: String,
    // the title the agent gave it, if it did
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    // the user gave it (Claude's /rename)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_is_custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    // seconds since the epoch (of its first and last message)
    pub started: u64,
    pub updated: u64,
    // how many messages (the user's and the agent's) it has
    pub messages: u64,
    // the agent's file it was read from
    pub transcript: String,
    // its messages, in the index's `text` folder
    pub text: String,
}

/// One message, as it is kept in the conversation's text file: a line of `<role>\t<time>\t<text>`,
/// the text with `\`, line breaks and tabs escaped (`\\`, `\n`, `\t`).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    // "user" or "assistant"
    pub role: &'static str,
    pub time: u64,
    pub text: String,
}

impl Message {
    fn to_line(&self) -> String {
        let mut line = format!("{}\t{}\t", self.role, self.time);
        for c in self.text.chars() {
            match c {
                '\\' => line.push_str("\\\\"),
                '\n' => line.push_str("\\n"),
                '\t' => line.push_str("\\t"),
                '\r' => {},
                c => line.push(c),
            }
        }
        line.push('\n');
        line
    }
}

/// Reads a line of a text file: (role, time, text as it is in the file, still escaped).
fn split_line(line: &str) -> Option<(&str, u64, &str)> {
    let mut parts = line.splitn(3, '\t');
    let role = parts.next()?;
    let time = parts.next()?.parse().ok()?;
    let text = parts.next()?.trim_end_matches(['\r', '\n']);
    Some((role, time, text))
}

pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {},
        }
    }
    out
}

/// How far a transcript was read.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SourceState {
    agent: String,
    id: String,
    // the bytes read (up to the end of the last whole line)
    offset: u64,
    size: u64,
    modified: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct IndexState {
    version: u32,
    // by transcript path
    sources: BTreeMap<String, SourceState>,
}

/// The index as it is being brought up to date.
struct Index {
    dir: PathBuf,
    state: IndexState,
    // by (agent, id)
    conversations: BTreeMap<(String, String), Conversation>,
}

impl Index {
    fn open(dir: &Path) -> Index {
        let state: IndexState = fs::read(dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|state: &IndexState| state.version == INDEX_VERSION)
            .unwrap_or_default();
        let conversations: Vec<Conversation> = if state.sources.is_empty() {
            vec![]
        } else {
            fs::read(dir.join(CONVERSATIONS_FILE))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default()
        };
        if state.sources.is_empty() {
            // (from scratch: what an older index left is read again)
            let _ = fs::remove_dir_all(dir.join(TEXT_DIR));
        }
        Index {
            dir: dir.to_owned(),
            state,
            conversations: conversations
                .into_iter()
                .map(|c| ((c.agent.clone(), c.id.clone()), c))
                .collect(),
        }
    }
    fn save(&mut self) -> Result<(), String> {
        self.state.version = INDEX_VERSION;
        let mut conversations: Vec<&Conversation> = self.conversations.values().collect();
        conversations.sort_by_key(|c| std::cmp::Reverse(c.updated));
        write_atomically(
            &self.dir.join(CONVERSATIONS_FILE),
            &serde_json::to_vec(&conversations).map_err(|e| e.to_string())?,
        )?;
        write_atomically(
            &self.dir.join(STATE_FILE),
            &serde_json::to_vec(&self.state).map_err(|e| e.to_string())?,
        )
    }
    fn text_path(&self, file: &str) -> PathBuf {
        self.dir.join(TEXT_DIR).join(file)
    }
    /// Drops the conversations whose transcript is gone (and their text).
    fn forget_missing(&mut self, seen: &BTreeSet<String>) {
        let gone: Vec<String> = self
            .state
            .sources
            .keys()
            .filter(|path| !seen.contains(*path))
            .cloned()
            .collect();
        for path in gone {
            if let Some(source) = self.state.sources.remove(&path) {
                if let Some(c) = self.conversations.remove(&(source.agent, source.id)) {
                    let _ = fs::remove_file(self.text_path(&c.text));
                }
            }
        }
    }
    /// Reads what was added to a transcript since it was last read, with `read` (the agent's
    /// adapter), into its conversation. Returns whether it read anything.
    fn update(
        &mut self,
        path: &Path,
        agent: &str,
        id: &str,
        read: &dyn Fn(&str, &mut Conversation, &mut Vec<Message>),
    ) -> bool {
        let key = path.to_string_lossy().to_string();
        let Ok(metadata) = fs::metadata(path) else {
            return false;
        };
        let size = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |t| t.as_secs());
        let previous = self.state.sources.get(&key).cloned();
        if let Some(previous) = &previous {
            if previous.size == size && previous.modified == modified {
                return false;
            }
        }
        let text_file = format!("{}-{}.txt", agent, file_safe(id));
        // (a transcript that got shorter was written anew: read it all again)
        let mut from = previous
            .as_ref()
            .filter(|p| p.offset <= size && p.id == id)
            .map_or(0, |p| p.offset);
        let conversation_key = (agent.to_owned(), id.to_owned());
        if from == 0 || !self.conversations.contains_key(&conversation_key) {
            from = 0;
            let _ = fs::remove_file(self.text_path(&text_file));
            self.conversations.insert(
                conversation_key.clone(),
                Conversation {
                    agent: agent.to_owned(),
                    id: id.to_owned(),
                    transcript: key.clone(),
                    text: text_file.clone(),
                    ..Default::default()
                },
            );
        }
        let Some((chunk, read_to)) = read_whole_lines(path, from) else {
            return false;
        };
        let conversation = self
            .conversations
            .get_mut(&conversation_key)
            .expect("inserted above");
        let mut messages = vec![];
        for line in chunk.lines() {
            read(line, conversation, &mut messages);
        }
        for message in &messages {
            conversation.messages += 1;
            if conversation.started == 0 {
                conversation.started = message.time;
            }
            conversation.updated = conversation.updated.max(message.time);
            if message.role == "user" {
                let prompt = truncate_chars(&one_line(&message.text), MAX_PROMPT_CHARS);
                if conversation.first_prompt.is_none() {
                    conversation.first_prompt = Some(prompt.clone());
                }
                conversation.last_prompt = Some(prompt);
            }
        }
        if !messages.is_empty() {
            let text: String = messages.iter().map(Message::to_line).collect();
            let path = self.text_path(&text_file);
            let appended = fs::create_dir_all(path.parent().expect("in the text folder"))
                .and_then(|_| fs::OpenOptions::new().create(true).append(true).open(&path))
                .and_then(|mut file| file.write_all(text.as_bytes()));
            if let Err(e) = appended {
                eprintln!("Failed to write {}: {}", path.display(), e);
                return false;
            }
        }
        self.state.sources.insert(
            key,
            SourceState {
                agent: agent.to_owned(),
                id: id.to_owned(),
                offset: read_to,
                // (the size of what was read: a line that was still being written is read again)
                size: if read_to == size { size } else { 0 },
                modified,
            },
        );
        true
    }
}

/// Reads a file from `from` up to the end of its last whole line: the text and where it ends.
fn read_whole_lines(path: &Path, from: u64) -> Option<(String, u64)> {
    let mut file = fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = vec![];
    file.read_to_end(&mut bytes).ok()?;
    let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    bytes.truncate(whole);
    Some((
        String::from_utf8_lossy(&bytes).into_owned(),
        from + whole as u64,
    ))
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, bytes)
        .and_then(|_| fs::rename(&temporary, path))
        .map_err(|e| format!("Failed to save {}: {}", path.display(), e))
}

fn file_safe(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn parse_time(timestamp: Option<&str>) -> Option<u64> {
    let time = humantime::parse_rfc3339_weak(timestamp?).ok()?;
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// Only one index at a time (every Zellij session's palette runs it): the lock file is made, or
/// there is one already (that is not stale).
struct Lock(PathBuf);

impl Lock {
    fn take(dir: &Path) -> Option<Lock> {
        let path = dir.join(LOCK_FILE);
        let stale = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .map_or(false, |age| age > STALE_LOCK);
        if stale {
            let _ = fs::remove_file(&path);
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()
            .map(|_| Lock(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn index(dir: &Path, sources: &Sources) -> Result<(), String> {
    fs::create_dir_all(dir.join(TEXT_DIR))
        .map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
    let Some(_lock) = Lock::take(dir) else {
        // (another one is at it)
        return Ok(());
    };
    let mut index = Index::open(dir);
    let mut seen = BTreeSet::new();
    let mut read = 0;
    let mut transcripts = vec![];
    if let Some(claude) = &sources.claude {
        transcripts.extend(
            claude_transcripts(claude)
                .into_iter()
                .map(|(path, id)| (path, "claude", id)),
        );
    }
    if let Some(codex) = &sources.codex {
        transcripts.extend(
            codex_transcripts(codex)
                .into_iter()
                .map(|(path, id)| (path, "codex", id)),
        );
    }
    // (the latest first, so that a first index that is stopped has the ones that matter most)
    transcripts.sort_by_key(|(path, _, _)| {
        std::cmp::Reverse(fs::metadata(path).and_then(|m| m.modified()).ok())
    });
    for (path, agent, id) in transcripts {
        seen.insert(path.to_string_lossy().to_string());
        let adapter: &dyn Fn(&str, &mut Conversation, &mut Vec<Message>) = match agent {
            "claude" => &read_claude_line,
            _ => &read_codex_line,
        };
        if index.update(&path, agent, &id, adapter) {
            read += 1;
            if read % SAVE_EVERY == 0 {
                index.save()?;
            }
        }
    }
    index.forget_missing(&seen);
    // the titles Codex gave its conversations (kept apart from them)
    if let Some(codex) = &sources.codex {
        for (id, title) in codex_titles(codex) {
            if let Some(c) = index.conversations.get_mut(&("codex".to_owned(), id)) {
                c.title = Some(title);
            }
        }
    }
    // (conversations with nothing in them, eg. `claude -p /usage`, are not worth listing)
    index.conversations.retain(|_, c| c.messages > 0);
    index.save()
}

// Claude Code: `<config>/projects/<project>/<session id>.jsonl` (subagents' transcripts are in
// folders under them, and left out)

fn claude_transcripts(config: &Path) -> Vec<(PathBuf, String)> {
    let mut transcripts = vec![];
    let Ok(projects) = fs::read_dir(config.join("projects")) else {
        return transcripts;
    };
    for project in projects.flatten() {
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().map_or(false, |e| e == "jsonl") && path.is_file() {
                if let Some(id) = path.file_stem() {
                    transcripts.push((path.clone(), id.to_string_lossy().to_string()));
                }
            }
        }
    }
    transcripts
}

#[derive(Deserialize)]
struct ClaudeEntry {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, rename = "isSidechain")]
    is_sidechain: bool,
    #[serde(default, rename = "isMeta")]
    is_meta: bool,
    #[serde(default, rename = "isCompactSummary")]
    is_compact_summary: bool,
    timestamp: Option<String>,
    cwd: Option<String>,
    message: Option<ClaudeMessage>,
    #[serde(rename = "aiTitle")]
    ai_title: Option<String>,
    #[serde(rename = "customTitle")]
    custom_title: Option<String>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    content: Option<Content>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Items(Vec<ContentItem>),
}

#[derive(Deserialize)]
struct ContentItem {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

impl Content {
    /// The text in it (tool calls, their results and thinking left out).
    fn text(&self, kinds: &[&str]) -> String {
        match self {
            Content::Text(text) => text.clone(),
            Content::Items(items) => items
                .iter()
                .filter(|item| item.kind.as_deref().map_or(false, |k| kinds.contains(&k)))
                .filter_map(|item| item.text.as_deref())
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }
}

/// What Claude Code writes as the user's message that the user did not type.
const CLAUDE_NOT_TYPED: &[&str] = &[
    "<command-",
    "<local-command",
    "<system-reminder>",
    "<task-notification>",
    "<bash-stdout>",
    "<bash-stderr>",
    "Caveat: ",
    "[Request interrupted by user",
];

fn read_claude_line(line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
    let is_title =
        line.contains("\"type\":\"ai-title\"") || line.contains("\"type\":\"custom-title\"");
    let is_message = line.contains("\"type\":\"user\"") || line.contains("\"type\":\"assistant\"");
    if !is_title && !is_message {
        return;
    }
    // (a tool's result is the biggest part of a transcript, and has no text of the user's)
    if line.contains("\"tool_use_id\"") && !line.contains("\"type\":\"text\"") {
        return;
    }
    let Ok(entry) = serde_json::from_str::<ClaudeEntry>(line) else {
        return;
    };
    match entry.kind.as_str() {
        // (a title the user gave, with /rename, wins over Claude's)
        "custom-title" => {
            if let Some(title) = entry.custom_title.filter(|t| !t.trim().is_empty()) {
                conversation.title = Some(title);
                conversation.title_is_custom = true;
            }
        },
        "ai-title" if !conversation.title_is_custom => {
            if let Some(title) = entry.ai_title.filter(|t| !t.trim().is_empty()) {
                conversation.title = Some(title);
            }
        },
        "user" | "assistant" => {
            if entry.is_sidechain || entry.is_meta || entry.is_compact_summary {
                return;
            }
            if let Some(cwd) = entry.cwd {
                conversation.cwd = Some(cwd);
            }
            let Some(content) = entry.message.and_then(|m| m.content) else {
                return;
            };
            let text = content.text(&["text"]);
            let text = text.trim();
            if text.is_empty()
                || (entry.kind == "user" && CLAUDE_NOT_TYPED.iter().any(|p| text.starts_with(p)))
            {
                return;
            }
            let time = parse_time(entry.timestamp.as_deref()).unwrap_or(conversation.updated);
            messages.push(Message {
                role: if entry.kind == "user" {
                    "user"
                } else {
                    "assistant"
                },
                time,
                text: truncate_chars(text, MAX_MESSAGE_CHARS),
            });
        },
        _ => {},
    }
}

// Codex: `<codex home>/sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`, with the titles
// in `<codex home>/session_index.jsonl`

fn codex_transcripts(home: &Path) -> Vec<(PathBuf, String)> {
    let mut transcripts = vec![];
    let mut folders = vec![home.join("sessions")];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            if !stem.starts_with("rollout-") || path.extension().map_or(true, |e| e != "jsonl") {
                continue;
            }
            // (the id is its last 36 characters, a UUID)
            if let Some(id) = stem.get(stem.len().saturating_sub(36)..) {
                transcripts.push((path.clone(), id.to_owned()));
            }
        }
    }
    transcripts
}

fn codex_titles(home: &Path) -> HashMap<String, String> {
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        thread_name: Option<String>,
    }
    let mut titles = HashMap::new();
    let Ok(file) = fs::File::open(home.join("session_index.jsonl")) else {
        return titles;
    };
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if let Ok(entry) = serde_json::from_str::<Entry>(&line) {
            if let Some(name) = entry.thread_name.filter(|n| !n.trim().is_empty()) {
                titles.insert(entry.id, name);
            }
        }
    }
    titles
}

#[derive(Deserialize)]
struct CodexEntry {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    payload: Option<CodexPayload>,
}

#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    role: Option<String>,
    cwd: Option<String>,
    content: Option<Content>,
}

/// What Codex sends as the user's message that the user did not type.
const CODEX_NOT_TYPED: &[&str] = &[
    "<environment_context>",
    "<user_instructions>",
    "<permissions",
    "<INSTRUCTIONS>",
    "# AGENTS.md",
    "<turn_aborted>",
];

const CODEX_IDE_CONTEXT: &str = "# Context from my IDE setup:";
const CODEX_IDE_REQUEST: &str = "## My request for Codex:";

fn read_codex_line(line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
    if !line.contains("\"session_meta\"") && !line.contains("\"type\":\"message\"") {
        return;
    }
    let Ok(entry) = serde_json::from_str::<CodexEntry>(line) else {
        return;
    };
    let Some(payload) = entry.payload else {
        return;
    };
    match entry.kind.as_str() {
        "session_meta" => {
            if let Some(cwd) = payload.cwd {
                conversation.cwd = Some(cwd);
            }
        },
        "response_item" if payload.kind.as_deref() == Some("message") => {
            let role = match payload.role.as_deref() {
                Some("user") => "user",
                Some("assistant") => "assistant",
                _ => return,
            };
            let Some(content) = payload.content else {
                return;
            };
            let text = content.text(&["input_text", "output_text", "text"]);
            // (the IDE extension puts what is open in the editor before the request)
            let text = match text.find(CODEX_IDE_REQUEST) {
                Some(at) if role == "user" && text.starts_with(CODEX_IDE_CONTEXT) => {
                    &text[at + CODEX_IDE_REQUEST.len()..]
                },
                _ => text.as_str(),
            };
            let text = text.trim();
            if text.is_empty()
                || (role == "user" && CODEX_NOT_TYPED.iter().any(|p| text.starts_with(p)))
            {
                return;
            }
            let time = parse_time(entry.timestamp.as_deref()).unwrap_or(conversation.updated);
            messages.push(Message {
                role,
                time,
                text: truncate_chars(text, MAX_MESSAGE_CHARS),
            });
        },
        _ => {},
    }
}

// Searching

/// A conversation that matches a search, as `search` prints it.
#[derive(Debug, Serialize)]
struct SearchResult<'a> {
    agent: &'a str,
    id: &'a str,
    score: u64,
    // how many of its messages have all the words
    matches: usize,
    hits: Vec<Hit>,
}

/// A message that matches: where it is in the conversation's text (its line) and the part of it
/// around the first word found.
#[derive(Debug, Serialize, PartialEq)]
struct Hit {
    line: usize,
    role: String,
    time: u64,
    snippet: String,
}

fn search(dir: &Path, query: &str, out: &mut impl Write) -> Result<(), String> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Ok(());
    }
    let conversations: Vec<Conversation> = match fs::read(dir.join(CONVERSATIONS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.to_string()),
    };
    let mut results = vec![];
    for c in &conversations {
        let text = fs::read_to_string(dir.join(TEXT_DIR).join(&c.text)).unwrap_or_default();
        if let Some(result) = match_conversation(c, &text, &words) {
            results.push(result);
        }
    }
    // (best first, then the latest: `conversations` is latest first)
    results.sort_by_key(|r| std::cmp::Reverse(r.score));
    for result in results.into_iter().take(MAX_RESULTS) {
        let line = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        writeln!(out, "{}", line).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn match_conversation<'a>(
    c: &'a Conversation,
    text: &str,
    words: &[String],
) -> Option<SearchResult<'a>> {
    let about = format!(
        "{} {} {} {}",
        c.title.as_deref().unwrap_or(""),
        c.first_prompt.as_deref().unwrap_or(""),
        c.cwd.as_deref().unwrap_or(""),
        c.agent
    )
    .to_lowercase();
    let in_title = words.iter().filter(|w| about.contains(w.as_str())).count();
    let mut found = vec![false; words.len()];
    for (i, w) in words.iter().enumerate() {
        found[i] = about.contains(w.as_str());
    }
    // (words found, line, role, time, escaped text)
    let mut hits: Vec<(usize, usize, &str, u64, &str)> = vec![];
    for (line_number, line) in text.lines().enumerate() {
        let Some((role, time, escaped)) = split_line(line) else {
            continue;
        };
        let lower = escaped.to_lowercase();
        let mut count = 0;
        for (i, w) in words.iter().enumerate() {
            if lower.contains(w.as_str()) {
                found[i] = true;
                count += 1;
            }
        }
        if count > 0 {
            hits.push((count, line_number, role, time, escaped));
        }
    }
    if found.iter().any(|f| !f) {
        return None;
    }
    let matches = hits.iter().filter(|h| h.0 == words.len()).count();
    // the messages with the most words first, then the latest
    hits.sort_by_key(|h| (std::cmp::Reverse(h.0), std::cmp::Reverse(h.1)));
    let score = matches.min(20) as u64 * 10
        + if matches > 0 { 1000 } else { 0 }
        + in_title as u64 * 200
        + hits.len().min(20) as u64;
    Some(SearchResult {
        agent: &c.agent,
        id: &c.id,
        score,
        matches,
        hits: hits
            .into_iter()
            .take(HITS_PER_RESULT)
            .map(|(_, line, role, time, escaped)| Hit {
                line,
                role: role.to_owned(),
                time,
                snippet: snippet(&unescape(escaped), words),
            })
            .collect(),
    })
}

/// The part of a message around the first of the words in it, on one line.
fn snippet(text: &str, words: &[String]) -> String {
    let text = one_line(text);
    let lower = text.to_lowercase();
    // (lowercasing can change the length of some characters: then the start is shown)
    let at = if lower.len() == text.len() {
        words
            .iter()
            .filter_map(|w| lower.find(w.as_str()))
            .min()
            .unwrap_or(0)
    } else {
        0
    };
    let chars_before = text[..at].chars().count();
    let start = chars_before.saturating_sub(SNIPPET_CHARS / 4);
    let mut snippet: String = text.chars().skip(start).take(SNIPPET_CHARS).collect();
    if start > 0 {
        snippet = format!("…{}", snippet);
    }
    if text.chars().count() > start + SNIPPET_CHARS {
        snippet.push('…');
    }
    snippet
}

// The Claude Code processes running now

/// A Claude Code process, as `live` prints it.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct LiveSession {
    agent: String,
    id: String,
    pid: u32,
    cwd: Option<String>,
    // "busy" or "idle", as Claude Code says
    status: Option<String>,
    name: Option<String>,
    // seconds since the epoch
    started: u64,
    updated: u64,
}

#[derive(Deserialize)]
struct ClaudeProcessFile {
    pid: u32,
    #[serde(rename = "sessionId")]
    session_id: String,
    cwd: Option<String>,
    #[serde(rename = "startedAt")]
    started_at: Option<u64>,
    #[serde(rename = "updatedAt")]
    updated_at: Option<u64>,
    status: Option<String>,
    name: Option<String>,
    kind: Option<String>,
}

fn live(sources: &Sources, out: &mut impl Write) -> Result<(), String> {
    let Some(claude) = &sources.claude else {
        return Ok(());
    };
    let Ok(files) = fs::read_dir(claude.join("sessions")) else {
        return Ok(());
    };
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    for file in files.flatten() {
        let path = file.path();
        if path.extension().map_or(true, |e| e != "json") {
            continue;
        }
        let Some(process) = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ClaudeProcessFile>(&bytes).ok())
        else {
            continue;
        };
        if process
            .kind
            .as_deref()
            .map_or(false, |k| k != "interactive")
        {
            continue;
        }
        let started = process.started_at.unwrap_or(0) / 1000;
        // (a file left by a process that is gone, or whose pid another process got since)
        let running = system
            .process(Pid::from_u32(process.pid))
            .map_or(false, |p| p.start_time() <= started + 60);
        if !running {
            continue;
        }
        let session = LiveSession {
            agent: "claude".to_owned(),
            id: process.session_id,
            pid: process.pid,
            cwd: process.cwd,
            status: process.status,
            name: process.name,
            started,
            updated: process.updated_at.unwrap_or(0) / 1000,
        };
        let line = serde_json::to_string(&session).map_err(|e| e.to_string())?;
        writeln!(out, "{}", line).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zellij-agent-history-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn claude_line(kind: &str, text: &str, time: &str) -> String {
        let content = if kind == "user" {
            serde_json::json!(text)
        } else {
            serde_json::json!([{"type": "thinking", "thinking": "hmm"}, {"type": "text", "text": text}])
        };
        serde_json::json!({
            "type": kind, "isSidechain": false, "timestamp": time, "cwd": "C:\\repo",
            "message": {"role": kind, "content": content}
        })
        .to_string()
            + "\n"
    }

    #[test]
    fn messages_round_trip_through_a_text_line() {
        let message = Message {
            role: "user",
            time: 5,
            text: "a\tb\nc \\n d\r".to_owned(),
        };
        let line = message.to_line();
        assert_eq!(line.matches('\n').count(), 1);
        let (role, time, text) = split_line(&line).unwrap();
        assert_eq!((role, time), ("user", 5));
        assert_eq!(unescape(text), "a\tb\nc \\n d");
    }

    #[test]
    fn claude_and_codex_transcripts_are_indexed_and_searched() {
        let root = temp_dir("index");
        let claude = root.join("claude");
        let project = claude.join("projects").join("C--repo");
        fs::create_dir_all(&project).unwrap();
        let transcript = project.join("abc.jsonl");
        let mut text = String::new();
        text.push_str(&claude_line(
            "user",
            "<command-name>/clear</command-name>",
            "2026-01-01T00:00:00Z",
        ));
        text.push_str(&claude_line(
            "user",
            "Fix the frobnicator crash",
            "2026-01-01T00:00:01Z",
        ));
        text.push_str(
            &(serde_json::json!({"type": "user", "timestamp": "2026-01-01T00:00:02Z",
                "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": "frobnicator output"}]}})
            .to_string()
                + "\n"),
        );
        text.push_str(&claude_line(
            "assistant",
            "The frobnicator overflowed\nits buffer.",
            "2026-01-01T00:00:03Z",
        ));
        text.push_str("{\"type\":\"ai-title\",\"aiTitle\":\"Frobnicator crash\"}\n");
        // a line still being written
        text.push_str("{\"type\":\"user\"");
        fs::write(&transcript, &text).unwrap();
        let codex = root.join("codex");
        let day = codex.join("sessions").join("2026").join("01").join("02");
        fs::create_dir_all(&day).unwrap();
        let id = "019e2f6f-dfc7-73c1-9d2b-744c337ea59b";
        fs::write(
            day.join(format!("rollout-2026-01-02T00-00-00-{}.jsonl", id)),
            [
                serde_json::json!({"type": "session_meta", "timestamp": "2026-01-02T00:00:00Z", "payload": {"id": id, "cwd": "C:\\other"}}),
                serde_json::json!({"type": "response_item", "timestamp": "2026-01-02T00:00:01Z", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}]}}),
                serde_json::json!({"type": "response_item", "timestamp": "2026-01-02T00:00:02Z", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "# Context from my IDE setup:\n\n## Active file: a.rs\n\n## My request for Codex:\nRename the widget\n"}]}}),
                serde_json::json!({"type": "response_item", "timestamp": "2026-01-02T00:00:03Z", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Renamed the widget to gadget."}]}}),
            ]
            .iter()
            .map(|v| v.to_string() + "\n")
            .collect::<String>(),
        )
        .unwrap();
        fs::write(
            codex.join("session_index.jsonl"),
            format!("{{\"id\":\"{}\",\"thread_name\":\"Widget rename\"}}\n", id),
        )
        .unwrap();
        let sources = Sources {
            claude: Some(claude.clone()),
            codex: Some(codex.clone()),
        };
        let dir = root.join("cache").join(INDEX_DIR);
        index(&dir, &sources).unwrap();

        let read = |dir: &Path| -> Vec<Conversation> {
            serde_json::from_slice(&fs::read(dir.join(CONVERSATIONS_FILE)).unwrap()).unwrap()
        };
        let conversations = read(&dir);
        assert_eq!(conversations.len(), 2);
        // the latest first
        assert_eq!(conversations[0].agent, "codex");
        assert_eq!(conversations[0].title.as_deref(), Some("Widget rename"));
        assert_eq!(conversations[0].messages, 2);
        assert_eq!(
            conversations[0].first_prompt.as_deref(),
            Some("Rename the widget")
        );
        let c = &conversations[1];
        assert_eq!(c.title.as_deref(), Some("Frobnicator crash"));
        assert_eq!(c.cwd.as_deref(), Some("C:\\repo"));
        assert_eq!(c.messages, 2);
        assert_eq!(c.first_prompt.as_deref(), Some("Fix the frobnicator crash"));

        // what was added since is read (the line that was being written too), and only that
        let mut more = fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        more.write_all(
            (",\"timestamp\":\"2026-01-03T00:00:00Z\",\"message\":{\"content\":\"and the gizmo\"}}\n")
                .as_bytes(),
        )
        .unwrap();
        drop(more);
        index(&dir, &sources).unwrap();
        let conversations = read(&dir);
        assert_eq!(conversations[0].agent, "claude");
        assert_eq!(conversations[0].messages, 3);
        assert_eq!(
            conversations[0].last_prompt.as_deref(),
            Some("and the gizmo")
        );
        let text = fs::read_to_string(dir.join(TEXT_DIR).join(&conversations[0].text)).unwrap();
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("The frobnicator overflowed\\nits buffer."));

        let mut out = vec![];
        search(&dir, "FROBNICATOR buffer", &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        let results: Vec<serde_json::Value> = out
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["id"], "abc");
        assert_eq!(results[0]["matches"], 1);
        assert_eq!(results[0]["hits"][0]["line"], 1);
        assert_eq!(
            results[0]["hits"][0]["snippet"],
            "The frobnicator overflowed its buffer."
        );
        // words can be in different messages, or in the title
        let mut out = vec![];
        search(&dir, "gizmo crash", &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
        let mut out = vec![];
        search(&dir, "widget frobnicator", &mut out).unwrap();
        assert!(out.is_empty());

        // a transcript that is gone is dropped
        fs::remove_file(&transcript).unwrap();
        index(&dir, &sources).unwrap();
        let conversations = read(&dir);
        assert_eq!(conversations.len(), 1);
        assert!(!dir.join(TEXT_DIR).join("claude-abc.txt").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snippets_are_around_the_first_word() {
        let text = format!("{} needle {}", "a".repeat(300), "b".repeat(300));
        let s = snippet(&text, &["needle".to_owned()]);
        assert!(s.starts_with('…') && s.ends_with('…'));
        assert!(s.contains("needle"));
        assert_eq!(snippet("short text", &["x".to_owned()]), "short text");
    }
}
