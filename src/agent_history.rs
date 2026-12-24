//! `zellij --agents <cache dir> index|search <query>|live`: the conversations of the AI agents on
//! this machine (Claude Code, Codex, Antigravity and OpenCode), for the command palette's Agents
//! page. The palette runs in WASM and sees only its cache folder, so this reads the agents' own
//! files for it:
//!
//! - `index` brings an index of every conversation up to date in `<cache dir>/agent_index`: what
//!   each one is (`conversations.json`, which the palette reads) and its messages as text (a
//!   file per conversation in `text/`, which the palette reads to show one, and `search` looks
//!   through). Transcripts only grow, so only what was added to them since is read (`state.json`
//!   says how far each one was read); a conversation whose transcript is gone (agents delete old
//!   ones) stays in the index, marked `transcript_gone`.
//! - `search [--fuzzy] [--in <folder>]... [--phrase <text>]... [--] <words>` prints the conversations whose messages
//!   (or title, or folder) have all the words, best first, each as a JSON line with the messages
//!   that match best. With `--fuzzy`, a word of 5 letters or more also matches words a typo or two
//!   from it (the words it matched are in the result's `terms`); with `--in`, only conversations
//!   in a folder whose path has one of these (eg. `repos/zellij`, `~/src`) are searched.
//! - `live` prints the Claude Code processes running now, from the files Claude Code keeps for
//!   them (`<claude config>/sessions/<pid>.json`), as JSON lines.
//!
//! Each agent's files are read by a `HistorySource` (one per agent, listed by
//! `Sources::history`) into the same shape: a `Conversation` and its `Message`s. The format of the
//! index is the palette's too: see `agents` in the command palette.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use zellij_utils::ai_agents::AiAgent;

mod fzf;

const INDEX_DIR: &str = "agent_index";
const TEXT_DIR: &str = "text";
const STATE_FILE: &str = "state.json";
const CONVERSATIONS_FILE: &str = "conversations.json";
const LOCK_FILE: &str = "index.lock";
/// Where old Claude transcripts are moved, in Zellij's data folder (not the cache: it may be all
/// there is of them) - `<data dir>/agent_archive/claude/projects/...`, as they were under
/// Claude's config folder.
const ARCHIVE_DIR: &str = "agent_archive";
/// The conversations to delete, a line of `<agent>\t<id>` each (written by the palette).
const DELETE_FILE: &str = "agent_delete";
/// Bumped when what is indexed changes, so that everything is read again.
const INDEX_VERSION: u32 = 5;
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
    // the index is kept with Zellij's data (it may be all there is of conversations whose
    // transcript was deleted), and copied to the palette's cache folder, which it can read
    let index_dir = zellij_utils::home::xdg_data_dir().join(INDEX_DIR);
    let mut sources = Sources::from_env();
    sources.mirror = Some(cache_dir.join(INDEX_DIR));
    adopt_old_index(&cache_dir.join(INDEX_DIR), &index_dir);
    let result = match args.get(1).map(String::as_str) {
        Some("index") => {
            let archive_after = match args.get(2).map(String::as_str) {
                Some("--archive-after") => args.get(3).and_then(|days| days.parse::<u64>().ok()),
                _ => None,
            };
            index_and_archive(&index_dir, &sources, archive_after)
        },
        Some("restore") => match (args.get(2), args.get(3)) {
            (Some(agent), Some(id)) => restore(&index_dir, &sources, agent, id),
            _ => Err("usage: --agents <cache dir> restore <agent> <id>".to_owned()),
        },
        Some("delete") => delete(&index_dir, &sources, &cache_dir.join(DELETE_FILE))
            .map(|deleted| println!("{}", deleted)),
        Some("search") => {
            let query = Query::parse(&args[2..]);
            search(&index_dir, &query, &mut io::stdout().lock())
        },
        Some("live") => live(&sources, &mut io::stdout().lock()),
        // (see `checkpoints`)
        Some("checkpoint") => crate::checkpoints::main(&args[2..]),
        _ => Err(
            "usage: --agents <cache dir> index [--archive-after <days>]|search [--fuzzy] \
                  [--case-sensitive] [--in <folder>]... [--regex <pattern> | [--] <words>]|live|restore <agent> <id>|delete|checkpoint ..."
                .to_owned(),
        ),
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
#[derive(Default)]
struct Sources {
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
    // Antigravity CLI's folder (`~/.gemini/antigravity-cli`)
    antigravity: Option<PathBuf>,
    // OpenCode's data folder, which has its database (`~/.local/share/opencode`)
    opencode: Option<PathBuf>,
    // where old Claude transcripts are moved (`<archive>/claude/projects/...`)
    archive: Option<PathBuf>,
    // where the index is copied for the palette (see `Index::save`)
    mirror: Option<PathBuf>,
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
            antigravity: home
                .as_ref()
                .map(|home| home.join(".gemini").join("antigravity-cli")),
            opencode: std::env::var_os("XDG_DATA_HOME")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|home| home.join(".local").join("share")))
                .map(|data| data.join("opencode")),
            archive: Some(zellij_utils::home::xdg_data_dir().join(ARCHIVE_DIR)),
            mirror: None,
        }
    }
    /// The agents whose conversations are indexed, each with how its files are read.
    fn history(&self) -> Vec<Box<dyn HistorySource + '_>> {
        let mut sources: Vec<Box<dyn HistorySource + '_>> = vec![];
        if self.claude.is_some() || self.archive.is_some() {
            sources.push(Box::new(ClaudeHistory {
                config: self.claude.as_deref(),
                archive: self.archive.as_deref(),
            }));
        }
        if let Some(home) = &self.codex {
            sources.push(Box::new(CodexHistory { home }));
        }
        if let Some(home) = &self.antigravity {
            sources.push(Box::new(AntigravityHistory { home }));
        }
        if let Some(data) = &self.opencode {
            sources.push(Box::new(OpenCodeHistory {
                database: data.join("opencode.db"),
                connection: RefCell::new(None),
            }));
        }
        sources
    }
}

/// A conversation's transcript, as a `HistorySource` lists it.
#[derive(Debug, Clone, PartialEq)]
struct Transcript {
    // its file (for a conversation kept in a database, `<database>#<id>`)
    path: String,
    id: String,
    // its size and when it last changed (milliseconds since the epoch): it is read again when
    // either changes
    size: u64,
    modified: u64,
    // it is read whole each time it changed (else only what was added to it since)
    whole: bool,
}

impl Transcript {
    /// A transcript file that only grows, if it is there.
    fn file(path: &Path, id: String) -> Option<Transcript> {
        let metadata = fs::metadata(path).ok().filter(|m| m.is_file())?;
        Some(Transcript {
            path: path.to_string_lossy().to_string(),
            id,
            size: metadata.len(),
            modified: metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |t| t.as_millis() as u64),
            whole: false,
        })
    }
}

/// What an agent keeps of a conversation apart from its transcript.
#[derive(Debug, Clone, Default, PartialEq)]
struct Details {
    title: Option<String>,
    cwd: Option<String>,
}

/// How the conversations of one agent are found and read into the index.
trait HistorySource {
    fn agent(&self) -> AiAgent;
    /// Its transcripts, or `None` when they cannot be read now (eg. its database is busy): the
    /// index then keeps what it read of them.
    fn transcripts(&self) -> Option<Vec<Transcript>>;
    /// Reads a transcript from `from` up to the end of its last whole line: the text and where
    /// it ends.
    fn read(&self, transcript: &Transcript, from: u64) -> Option<(String, u64)> {
        read_whole_lines(Path::new(&transcript.path), from)
    }
    /// Reads a line of a transcript into its conversation (and its messages).
    fn read_line(&self, line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>);
    /// The titles and folders the agent keeps apart from the transcripts, by conversation id.
    fn details(&self) -> HashMap<String, Details> {
        HashMap::new()
    }
}

/// A conversation with an agent, as the palette reads it (`conversations.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    // the agent's name: "claude", "codex", "antigravity" or "opencode" (see `AiAgent::name`)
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
    // its transcript was deleted (eg. by Claude Code's `cleanupPeriodDays`): the index keeps what
    // it read of it, but it cannot be continued
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub transcript_gone: bool,
    // the tokens it used, by model (`<model>/fast` in fast mode)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage: Vec<ModelUsage>,
    // the last reply whose tokens were counted: Claude Code writes a reply once per part, each
    // time with its tokens so far, so the next part counts only what it adds (kept for the
    // lines read next time)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<LastReply>,
    // its messages, in the index's `text` folder
    pub text: String,
}

/// The tokens a conversation used with a model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: String,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub cache_write_5m: u64,
    #[serde(default)]
    pub cache_write_1h: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub output: u64,
    // what they cost in dollars, as the agent counted it (OpenCode does); else the palette
    // estimates it from API prices
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
}

impl ModelUsage {
    fn add(&mut self, other: &ModelUsage, sign: i64) {
        let add = |a: &mut u64, b: u64| {
            *a = if sign >= 0 {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            }
        };
        add(&mut self.input, other.input);
        add(&mut self.cache_write_5m, other.cache_write_5m);
        add(&mut self.cache_write_1h, other.cache_write_1h);
        add(&mut self.cache_read, other.cache_read);
        add(&mut self.output, other.output);
        if let Some(cost) = other.cost {
            let sum = self.cost.unwrap_or(0.0) + if sign >= 0 { cost } else { -cost };
            self.cost = Some(sum.max(0.0));
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LastReply {
    pub id: String,
    pub usage: ModelUsage,
}

impl Conversation {
    fn usage_of(&mut self, model: &str) -> &mut ModelUsage {
        match self.usage.iter().position(|u| u.model == model) {
            Some(at) => &mut self.usage[at],
            None => {
                self.usage.push(ModelUsage {
                    model: model.to_owned(),
                    ..Default::default()
                });
                self.usage.last_mut().unwrap()
            },
        }
    }
    /// Counts the tokens of a part of a Claude reply (`id`), which has the reply's tokens so far.
    fn count_reply(&mut self, id: Option<String>, usage: ModelUsage) {
        if let (Some(id), Some(last)) = (&id, self.last_reply.clone()) {
            if *id == last.id {
                self.usage_of(&last.usage.model).add(&last.usage, -1);
            }
        }
        self.usage_of(&usage.model).add(&usage, 1);
        self.last_reply = id.map(|id| LastReply { id, usage });
    }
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
    // where it is copied when saved (what the palette reads)
    mirror: Option<PathBuf>,
    state: IndexState,
    // by (agent, id)
    conversations: BTreeMap<(String, String), Conversation>,
}

impl Index {
    fn open(dir: &Path, sources: &Sources) -> Index {
        let state: IndexState = fs::read(dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|state: &IndexState| state.version == INDEX_VERSION)
            .unwrap_or_default();
        let mut conversations: Vec<Conversation> = fs::read(dir.join(CONVERSATIONS_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if state.sources.is_empty() {
            // (from scratch: what an older index left is read again - but for the conversations
            // whose transcript is gone, which cannot be)
            for c in conversations.iter().filter(|c| !c.transcript_gone) {
                let _ = fs::remove_file(dir.join(TEXT_DIR).join(&c.text));
            }
            conversations.retain(|c| c.transcript_gone);
        }
        Index {
            dir: dir.to_owned(),
            mirror: sources.mirror.clone(),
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
        )?;
        if let Some(mirror) = &self.mirror {
            copy_index(&self.dir, mirror)?;
        }
        Ok(())
    }
    fn text_path(&self, file: &str) -> PathBuf {
        self.dir.join(TEXT_DIR).join(file)
    }
    /// Marks the conversations whose transcript is gone (the index keeps them and their text: an
    /// agent deleting old transcripts should not take them from the search).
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
                if let Some(c) = self.conversations.get_mut(&(source.agent, source.id)) {
                    // (not one that was moved, eg. to the archive and back)
                    if c.transcript == path {
                        c.transcript_gone = true;
                    }
                }
            }
        }
    }
    /// A transcript was moved (to the archive or back): what was read of it stays.
    fn moved(&mut self, from: &Path, to: &Path) {
        let (from, to) = (
            from.to_string_lossy().to_string(),
            to.to_string_lossy().to_string(),
        );
        if let Some(source) = self.state.sources.remove(&from) {
            if let Some(c) = self
                .conversations
                .get_mut(&(source.agent.clone(), source.id.clone()))
            {
                c.transcript = to.clone();
                c.transcript_gone = false;
            }
            self.state.sources.insert(to, source);
        }
    }
    /// Reads what was added to a transcript since it was last read (all of it, if it is read
    /// whole), with its agent's `source`, into its conversation. Returns whether it read anything.
    fn update(&mut self, transcript: &Transcript, source: &dyn HistorySource) -> bool {
        let agent = source.agent().name();
        let (key, id) = (transcript.path.clone(), transcript.id.as_str());
        let (size, modified) = (transcript.size, transcript.modified);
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
            .filter(|p| p.offset <= size && p.id == id && !transcript.whole)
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
        let Some((chunk, read_to)) = source.read(transcript, from) else {
            return false;
        };
        let conversation = self
            .conversations
            .get_mut(&conversation_key)
            .expect("inserted above");
        let mut messages = vec![];
        for line in chunk.lines() {
            source.read_line(line, conversation, &mut messages);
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

impl Lock {
    /// Waits for an index being brought up to date (a while).
    fn wait(dir: &Path) -> Option<Lock> {
        for _ in 0..100 {
            if let Some(lock) = Lock::take(dir) {
                return Some(lock);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        None
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Moves the Claude transcripts not active for `archive_after` days to the archive (but those
/// that run), then brings the index up to date.
fn index_and_archive(
    dir: &Path,
    sources: &Sources,
    archive_after: Option<u64>,
) -> Result<(), String> {
    if let (Some(days), Some(claude), Some(archive)) =
        (archive_after, &sources.claude, &sources.archive)
    {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
        if let Some(_lock) = Lock::take(dir) {
            let mut index = Index::open(dir, sources);
            let running: BTreeSet<String> =
                live_sessions(sources).into_iter().map(|s| s.id).collect();
            let before = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
            let mut moved = 0;
            for (path, id) in claude_transcripts(claude) {
                let old = fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map_or(false, |modified| modified < before);
                if !old || running.contains(&id) {
                    continue;
                }
                let Ok(relative) = path.strip_prefix(claude) else {
                    continue;
                };
                let to = archive.join("claude").join(relative);
                match move_transcript(&path, &to) {
                    Ok(()) => {
                        index.moved(&path, &to);
                        moved += 1;
                    },
                    Err(e) => eprintln!("{}", e),
                }
            }
            if moved > 0 {
                index.save()?;
            }
        }
    }
    index(dir, sources)
}

/// Moves a Claude transcript (`<id>.jsonl`) and its folder next to it (`<id>/`: its subagents'
/// transcripts and the output of its tools), if there is one.
fn move_transcript(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {}", parent.display(), e))?;
    }
    move_path(from, to)?;
    let (folder_from, folder_to) = (from.with_extension(""), to.with_extension(""));
    if folder_from.is_dir() {
        move_path(&folder_from, &folder_to)?;
    }
    Ok(())
}

/// Renames, else (on another drive) copies and removes.
fn move_path(from: &Path, to: &Path) -> Result<(), String> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    let error = |e: io::Error| {
        format!(
            "Failed to move {} to {}: {}",
            from.display(),
            to.display(),
            e
        )
    };
    copy_recursively(from, to).map_err(error)?;
    if from.is_dir() {
        fs::remove_dir_all(from).map_err(error)
    } else {
        fs::remove_file(from).map_err(error)
    }
}

fn copy_recursively(from: &Path, to: &Path) -> io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)?.flatten() {
            copy_recursively(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to)?;
        // (the time it was last written is how old it is, to the archive: kept)
        if let Ok(modified) = fs::metadata(from).and_then(|m| m.modified()) {
            let _ = fs::OpenOptions::new()
                .write(true)
                .open(to)
                .and_then(|file| file.set_modified(modified));
        }
        Ok(())
    }
}

/// Moves an archived Claude transcript back where Claude Code keeps it (to continue it).
fn restore(dir: &Path, sources: &Sources, agent: &str, id: &str) -> Result<(), String> {
    let (Some(claude), Some(archive)) = (&sources.claude, &sources.archive) else {
        return Err("Claude Code's folder is not known".to_owned());
    };
    if agent != "claude" {
        return Ok(());
    }
    let archived = archive.join("claude");
    let Some((from, _)) = claude_transcripts(&archived)
        .into_iter()
        .find(|(_, found)| found == id)
    else {
        // (not archived: nothing to do)
        return Ok(());
    };
    let relative = from
        .strip_prefix(&archived)
        .map_err(|e| e.to_string())?
        .to_owned();
    let to = claude.join(relative);
    if to.exists() {
        return Err(format!("{} is there already", to.display()));
    }
    let lock = Lock::wait(dir);
    move_transcript(&from, &to)?;
    if lock.is_some() {
        let mut index = Index::open(dir, sources);
        index.moved(&from, &to);
        index.save()?;
    }
    Ok(())
}

/// Deletes the conversations listed in `list` (a line of `<agent>\t<id>` each): their transcript
/// (and its folder) and what the index has of them - but not those that run. Returns how many
/// were deleted.
fn delete(dir: &Path, sources: &Sources, list: &Path) -> Result<usize, String> {
    let text = fs::read_to_string(list).map_err(|e| format!("{}: {}", list.display(), e))?;
    let _ = fs::remove_file(list);
    let Some(_lock) = Lock::wait(dir) else {
        return Err("the index is busy, try again".to_owned());
    };
    let running: BTreeSet<String> = live_sessions(sources).into_iter().map(|s| s.id).collect();
    // (only files under the agents' folders are deleted)
    let roots: Vec<&PathBuf> = [&sources.claude, &sources.codex, &sources.archive]
        .into_iter()
        .flatten()
        .collect();
    let mut index = Index::open(dir, sources);
    let mut deleted = 0;
    for line in text.lines() {
        let Some((agent, id)) = line.split_once('\t') else {
            continue;
        };
        // (Antigravity and OpenCode keep more of a conversation than its transcript, which would
        // only be indexed again: they delete their own)
        if running.contains(id) || !can_delete(agent) {
            continue;
        }
        let key = (agent.to_owned(), id.to_owned());
        let Some(conversation) = index.conversations.get(&key) else {
            continue;
        };
        let transcript = PathBuf::from(&conversation.transcript);
        if !conversation.transcript.is_empty() && transcript.exists() {
            if !roots.iter().any(|root| transcript.starts_with(root)) {
                continue;
            }
            fs::remove_file(&transcript)
                .map_err(|e| format!("Failed to delete {}: {}", transcript.display(), e))?;
            let folder = transcript.with_extension("");
            if agent == "claude" && folder.is_dir() {
                let _ = fs::remove_dir_all(&folder);
            }
        }
        let _ = fs::remove_file(index.text_path(&conversation.text));
        index.state.sources.remove(&conversation.transcript);
        index.conversations.remove(&key);
        deleted += 1;
    }
    index.save()?;
    Ok(deleted)
}

/// Whether `delete` deletes the conversations of an agent (those whose transcript is all there
/// is of them).
fn can_delete(agent: &str) -> bool {
    matches!(
        AiAgent::from_name(agent),
        Some(AiAgent::Claude | AiAgent::Codex)
    )
}

/// Brings the copy of the index the palette reads up to date with it: the conversations, and
/// the text files that changed (those that are gone are removed).
fn copy_index(dir: &Path, mirror: &Path) -> Result<(), String> {
    let error = |e: io::Error| format!("Failed to copy the index to {}: {}", mirror.display(), e);
    fs::create_dir_all(mirror.join(TEXT_DIR)).map_err(error)?;
    let conversations = fs::read(dir.join(CONVERSATIONS_FILE)).map_err(error)?;
    write_atomically(&mirror.join(CONVERSATIONS_FILE), &conversations)?;
    let mut kept = BTreeSet::new();
    for entry in fs::read_dir(dir.join(TEXT_DIR)).map_err(error)?.flatten() {
        let name = entry.file_name();
        let to = mirror.join(TEXT_DIR).join(&name);
        kept.insert(name);
        let (Ok(from), to_metadata) = (entry.metadata(), fs::metadata(&to)) else {
            continue;
        };
        let changed = match to_metadata {
            Ok(to_metadata) => {
                from.len() != to_metadata.len()
                    || from.modified().ok() > to_metadata.modified().ok()
            },
            Err(_) => true,
        };
        if changed {
            fs::copy(entry.path(), &to).map_err(error)?;
        }
    }
    if let Ok(entries) = fs::read_dir(mirror.join(TEXT_DIR)) {
        for entry in entries.flatten() {
            if !kept.contains(&entry.file_name()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// An index kept in the cache folder (where it was before) is moved to `dir`, so that it is not
/// read again; what is left in the cache folder is the palette's copy of it.
fn adopt_old_index(old: &Path, dir: &Path) {
    if dir.join(STATE_FILE).exists() || !old.join(STATE_FILE).exists() {
        return;
    }
    if old.join(LOCK_FILE).exists() {
        // (an older zellij is at it: next time)
        return;
    }
    let _ = fs::remove_dir_all(dir);
    if copy_recursively(old, dir).is_ok() {
        let _ = fs::remove_file(old.join(STATE_FILE));
    } else {
        let _ = fs::remove_dir_all(dir);
    }
}

fn index(dir: &Path, sources: &Sources) -> Result<(), String> {
    fs::create_dir_all(dir.join(TEXT_DIR))
        .map_err(|e| format!("Failed to create {}: {}", dir.display(), e))?;
    let Some(_lock) = Lock::take(dir) else {
        // (another one is at it)
        return Ok(());
    };
    let mut index = Index::open(dir, sources);
    let mut seen = BTreeSet::new();
    let mut read = 0;
    let history = sources.history();
    let mut transcripts: Vec<(Transcript, &dyn HistorySource)> = vec![];
    for source in &history {
        match source.transcripts() {
            Some(found) => {
                transcripts.extend(found.into_iter().map(|t| (t, source.as_ref())));
            },
            // (cannot be read now: what was read of them stays as it is)
            None => {
                let agent = source.agent().name();
                seen.extend(
                    index
                        .state
                        .sources
                        .iter()
                        .filter(|(_, s)| s.agent == agent)
                        .map(|(path, _)| path.clone()),
                );
            },
        }
    }
    // (the latest first, so that a first index that is stopped has the ones that matter most)
    transcripts.sort_by_key(|(transcript, _)| std::cmp::Reverse(transcript.modified));
    for (transcript, source) in &transcripts {
        seen.insert(transcript.path.clone());
        if index.update(transcript, *source) {
            read += 1;
            if read % SAVE_EVERY == 0 {
                index.save()?;
            }
        }
    }
    index.forget_missing(&seen);
    // the titles and folders the agents keep apart from the transcripts (eg. Codex's titles)
    for source in &history {
        let agent = source.agent().name();
        for (id, details) in source.details() {
            if let Some(c) = index.conversations.get_mut(&(agent.to_owned(), id)) {
                if details.title.is_some() && !c.title_is_custom {
                    c.title = details.title;
                }
                if c.cwd.is_none() {
                    c.cwd = details.cwd;
                }
            }
        }
    }
    // (conversations with nothing in them, eg. `claude -p /usage`, are not worth listing)
    index.conversations.retain(|_, c| c.messages > 0);
    index.save()
}

// Claude Code: `<config>/projects/<project>/<session id>.jsonl` (subagents' transcripts are in
// folders under them, and left out)

/// Claude Code's transcripts, in its config folder and in the archive.
struct ClaudeHistory<'a> {
    config: Option<&'a Path>,
    archive: Option<&'a Path>,
}

impl HistorySource for ClaudeHistory<'_> {
    fn agent(&self) -> AiAgent {
        AiAgent::Claude
    }
    fn transcripts(&self) -> Option<Vec<Transcript>> {
        let mut found = self.config.map(claude_transcripts).unwrap_or_default();
        // (the archived ones, but those back in Claude's folder)
        if let Some(archive) = self.archive {
            let ids: BTreeSet<String> = found.iter().map(|(_, id)| id.clone()).collect();
            found.extend(
                claude_transcripts(&archive.join("claude"))
                    .into_iter()
                    .filter(|(_, id)| !ids.contains(id)),
            );
        }
        Some(
            found
                .into_iter()
                .filter_map(|(path, id)| Transcript::file(&path, id))
                .collect(),
        )
    }
    fn read_line(&self, line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
        read_claude_line(line, conversation, messages)
    }
}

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
    // what was attached to the conversation: eg. a message the user sent while Claude worked
    attachment: Option<ClaudeAttachment>,
}

#[derive(Deserialize)]
struct ClaudeAttachment {
    #[serde(rename = "type")]
    kind: String,
    // the text, or (eg. with a picture pasted) its parts
    prompt: Option<Content>,
    origin: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ClaudeMessage {
    content: Option<Content>,
    id: Option<String>,
    model: Option<String>,
    usage: Option<serde_json::Value>,
    speed: Option<String>,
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
    // (a message the user sent while Claude was working is kept as one of these)
    let is_queued = line.contains("\"type\":\"queued_command\"");
    if !is_title && !is_message && !is_queued {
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
            let Some(message) = entry.message else {
                return;
            };
            if let (Some(usage), "assistant") = (&message.usage, entry.kind.as_str()) {
                let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                let write_1h = usage["cache_creation"]["ephemeral_1h_input_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                let mut model = message
                    .model
                    .clone()
                    .unwrap_or_else(|| "unknown".to_owned());
                // (Claude Code's own messages, eg. an error, are not replies of a model)
                if model != "<synthetic>" {
                    if message.speed.as_deref() == Some("fast") || usage["speed"] == "fast" {
                        model.push_str("/fast");
                    }
                    conversation.count_reply(
                        message.id.clone(),
                        ModelUsage {
                            model,
                            input: count("input_tokens"),
                            cache_write_5m: count("cache_creation_input_tokens")
                                .saturating_sub(write_1h),
                            cache_write_1h: write_1h,
                            cache_read: count("cache_read_input_tokens"),
                            output: count("output_tokens"),
                            cost: None,
                        },
                    );
                }
            }
            let Some(content) = message.content else {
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
        "attachment" => {
            let Some(attachment) = entry.attachment else {
                return;
            };
            let typed = attachment.kind == "queued_command"
                && attachment
                    .origin
                    .as_ref()
                    .map_or(true, |origin| origin["kind"] == "human");
            let text = attachment
                .prompt
                .map(|prompt| prompt.text(&["text"]))
                .unwrap_or_default();
            let text = text.trim();
            if entry.is_sidechain || !typed || text.is_empty() {
                return;
            }
            let time = parse_time(entry.timestamp.as_deref()).unwrap_or(conversation.updated);
            messages.push(Message {
                role: "user",
                time,
                text: truncate_chars(text, MAX_MESSAGE_CHARS),
            });
        },
        _ => {},
    }
}

// Codex: `<codex home>/sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`, with the titles
// in `<codex home>/session_index.jsonl`

struct CodexHistory<'a> {
    home: &'a Path,
}

impl HistorySource for CodexHistory<'_> {
    fn agent(&self) -> AiAgent {
        AiAgent::Codex
    }
    fn transcripts(&self) -> Option<Vec<Transcript>> {
        Some(
            codex_transcripts(self.home)
                .into_iter()
                .filter_map(|(path, id)| Transcript::file(&path, id))
                .collect(),
        )
    }
    fn read_line(&self, line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
        read_codex_line(line, conversation, messages)
    }
    fn details(&self) -> HashMap<String, Details> {
        codex_titles(self.home)
            .into_iter()
            .map(|(id, title)| {
                let details = Details {
                    title: Some(title),
                    cwd: None,
                };
                (id, details)
            })
            .collect()
    }
}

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
    model: Option<String>,
    info: Option<serde_json::Value>,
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
    if !line.contains("\"session_meta\"")
        && !line.contains("\"type\":\"message\"")
        && !line.contains("\"turn_context\"")
        && !line.contains("\"total_token_usage\"")
    {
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
        // the model of the turns after it (its name is where the tokens go)
        "turn_context" => {
            if let Some(model) = payload.model {
                conversation.last_reply = Some(LastReply {
                    id: String::new(),
                    usage: ModelUsage {
                        model,
                        ..Default::default()
                    },
                });
            }
        },
        // the tokens of the whole session so far
        "event_msg" if payload.kind.as_deref() == Some("token_count") => {
            let Some(total) = payload.info.as_ref().map(|info| &info["total_token_usage"]) else {
                return;
            };
            let count = |key: &str| total[key].as_u64().unwrap_or(0);
            let cached = count("cached_input_tokens");
            let model = conversation
                .last_reply
                .as_ref()
                .map(|last| last.usage.model.clone())
                .unwrap_or_else(|| "codex".to_owned());
            conversation.usage = vec![ModelUsage {
                model,
                input: count("input_tokens").saturating_sub(cached),
                cache_write_5m: count("cache_write_input_tokens"),
                cache_write_1h: 0,
                cache_read: cached,
                output: count("output_tokens"),
                cost: None,
            }];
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

// Antigravity CLI: `<home>/brain/<conversation id>/.system_generated/logs/transcript_full.jsonl`
// (or `transcript.jsonl`), a step of the conversation per line, with the titles and folders in
// `<home>/cache/conversation_metadata.json`

struct AntigravityHistory<'a> {
    home: &'a Path,
}

impl HistorySource for AntigravityHistory<'_> {
    fn agent(&self) -> AiAgent {
        AiAgent::Antigravity
    }
    fn transcripts(&self) -> Option<Vec<Transcript>> {
        let mut transcripts = vec![];
        let Ok(conversations) = fs::read_dir(self.home.join("brain")) else {
            return Some(transcripts);
        };
        for conversation in conversations.flatten() {
            let id = conversation.file_name().to_string_lossy().to_string();
            let logs = conversation.path().join(".system_generated").join("logs");
            let found = ["transcript_full.jsonl", "transcript.jsonl"]
                .iter()
                .find_map(|name| Transcript::file(&logs.join(name), id.clone()));
            transcripts.extend(found);
        }
        Some(transcripts)
    }
    fn read_line(&self, line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
        read_antigravity_line(line, conversation, messages)
    }
    fn details(&self) -> HashMap<String, Details> {
        antigravity_details(self.home)
    }
}

/// The titles and folders of Antigravity's conversations: from its metadata (the title it gave,
/// the first folder of the workspace), else from `annotations/<id>.pbtxt` (`title:"..."`) and,
/// for the folder, from `cache/last_conversations.json` (the last conversation in each folder).
fn antigravity_details(home: &Path) -> HashMap<String, Details> {
    #[derive(Deserialize)]
    struct Metadata {
        #[serde(default)]
        conversations: HashMap<String, Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        summary: Option<Summary>,
    }
    #[derive(Deserialize)]
    struct Summary {
        #[serde(default, rename = "Title")]
        title: Option<String>,
        #[serde(default, rename = "WorkspaceURIs")]
        workspaces: Option<Vec<String>>,
    }
    let cache = home.join("cache");
    let titled =
        |title: Option<String>| title.filter(|t| !t.trim().is_empty() && t != ANTIGRAVITY_NO_TITLE);
    let mut details: HashMap<String, Details> = HashMap::new();
    let metadata: Option<Metadata> = fs::read(cache.join("conversation_metadata.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    for (id, entry) in metadata.map(|m| m.conversations).unwrap_or_default() {
        let Some(summary) = entry.summary else {
            continue;
        };
        details.insert(
            id,
            Details {
                title: titled(summary.title),
                cwd: summary
                    .workspaces
                    .unwrap_or_default()
                    .first()
                    .and_then(|uri| path_of_file_uri(uri)),
            },
        );
    }
    if let Ok(annotations) = fs::read_dir(home.join("annotations")) {
        for annotation in annotations.flatten() {
            let path = annotation.path();
            if path.extension().map_or(true, |e| e != "pbtxt") {
                continue;
            }
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
                continue;
            };
            let entry = details.entry(id).or_default();
            if entry.title.is_none() {
                entry.title = titled(
                    fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text_field_of_pbtxt(&text, "title")),
                );
            }
        }
    }
    let last: HashMap<String, String> = fs::read(cache.join("last_conversations.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    for (folder, id) in last {
        let entry = details.entry(id).or_default();
        if entry.cwd.is_none() {
            entry.cwd = Some(folder);
        }
    }
    details
}

/// A path with a drive letter with backslashes (`C:/Users/me` is `C:\Users\me`), as the other
/// agents write it on Windows.
fn windows_slashes(path: &str) -> String {
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        path.replace('/', "\\")
    } else {
        path.to_owned()
    }
}

/// The path of a `file://` URI (`file:///C:/Users/me` is `C:\Users\me`).
fn path_of_file_uri(uri: &str) -> Option<String> {
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut at = 0;
    while at < encoded.len() {
        let escaped = encoded
            .get(at + 1..at + 3)
            .filter(|_| encoded[at] == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match escaped {
            Some(byte) => {
                bytes.push(byte);
                at += 3;
            },
            None => {
                bytes.push(encoded[at]);
                at += 1;
            },
        }
    }
    let path = String::from_utf8_lossy(&bytes).into_owned();
    let drive = path.as_bytes();
    if drive.len() >= 3 && drive[0] == b'/' && drive[1].is_ascii_alphabetic() && drive[2] == b':' {
        Some(windows_slashes(&path[1..]))
    } else {
        Some(path).filter(|p| !p.is_empty())
    }
}

/// The value of a text field (`<name>:"..."`) in protobuf text format.
fn text_field_of_pbtxt(text: &str, name: &str) -> Option<String> {
    let start = text.find(&format!("{}:\"", name))? + name.len() + 2;
    let mut bytes = vec![];
    let mut rest = text[start..].bytes();
    while let Some(byte) = rest.next() {
        match byte {
            b'"' => return Some(String::from_utf8_lossy(&bytes).into_owned()),
            b'\\' => match rest.next()? {
                b'n' => bytes.push(b'\n'),
                b't' => bytes.push(b'\t'),
                b'r' => bytes.push(b'\r'),
                // (an octal byte, eg. `\342`: how text other than ASCII is written)
                first @ b'0'..=b'7' => {
                    let mut value = (first - b'0') as u32;
                    for _ in 0..2 {
                        match rest.clone().next() {
                            Some(digit @ b'0'..=b'7') => {
                                value = value * 8 + (digit - b'0') as u32;
                                rest.next();
                            },
                            _ => break,
                        }
                    }
                    bytes.push(value as u8);
                },
                other => bytes.push(other),
            },
            byte => bytes.push(byte),
        }
    }
    None
}

#[derive(Deserialize)]
struct AntigravityStep {
    step_index: Option<serde_json::Value>,
    #[serde(rename = "type")]
    kind: Option<String>,
    created_at: Option<String>,
    content: Option<serde_json::Value>,
    model: Option<String>,
    input_tokens: Option<serde_json::Value>,
    cache_read_tokens: Option<serde_json::Value>,
    output_tokens: Option<serde_json::Value>,
}

/// The title Antigravity gives a conversation until it has one (the palette then shows its first
/// prompt).
const ANTIGRAVITY_NO_TITLE: &str = "New Conversation";
/// The user's request in the user's message, and what Antigravity puts after it.
const ANTIGRAVITY_REQUEST: &str = "<USER_REQUEST>";
const ANTIGRAVITY_REQUEST_END: &str = "</USER_REQUEST>";
const ANTIGRAVITY_NOT_TYPED: &[&str] = &["<ADDITIONAL_METADATA>", "<USER_SETTINGS_CHANGE>"];

/// A count, as a number or (as protobuf writes 64-bit numbers in JSON) a string.
fn json_count(value: Option<&serde_json::Value>) -> u64 {
    match value {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn read_antigravity_line(line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
    let Ok(step) = serde_json::from_str::<AntigravityStep>(line) else {
        return;
    };
    // a step of the model: its tokens (a step written again is counted once)
    if let Some(model) = step.model.filter(|m| !m.trim().is_empty()) {
        let id = step
            .step_index
            .as_ref()
            .map(|i| json_count(Some(i)).to_string());
        conversation.count_reply(
            id,
            ModelUsage {
                model,
                input: json_count(step.input_tokens.as_ref()),
                cache_read: json_count(step.cache_read_tokens.as_ref()),
                output: json_count(step.output_tokens.as_ref()),
                ..Default::default()
            },
        );
    }
    let content = step
        .content
        .as_ref()
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    let (role, text) = match step.kind.as_deref() {
        Some("USER_INPUT") => {
            let text = match content.find(ANTIGRAVITY_REQUEST) {
                Some(at) => {
                    let request = &content[at + ANTIGRAVITY_REQUEST.len()..];
                    &request[..request
                        .find(ANTIGRAVITY_REQUEST_END)
                        .unwrap_or(request.len())]
                },
                None => {
                    let end = ANTIGRAVITY_NOT_TYPED
                        .iter()
                        .filter_map(|block| content.find(block))
                        .min()
                        .unwrap_or(content.len());
                    &content[..end]
                },
            };
            ("user", text)
        },
        Some("PLANNER_RESPONSE") => ("assistant", content),
        // (tool calls, their output, errors)
        _ => return,
    };
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let time = parse_time(step.created_at.as_deref()).unwrap_or(conversation.updated);
    messages.push(Message {
        role,
        time,
        text: truncate_chars(text, MAX_MESSAGE_CHARS),
    });
}

// OpenCode: its sessions are in a SQLite database, `<data>/opencode.db`, which is opened
// read-only. It is partway through a change of schema: `session` + `message` + `part` and
// `session_v2` + `session_message` + `session_part` are both in use, and a session may be in
// either or both (read from `session_v2` when it has its messages). Only these tables are read:
// the database also keeps accounts and their credentials. Each session is turned into lines - one
// with its title and folder, then one per message, with the message's text parts - which
// `read_opencode_line` reads like those of a transcript file. The sessions of subagents (those
// with a parent) are left out, as Claude's subagents are.

struct OpenCodeHistory {
    database: PathBuf,
    // opened by `transcripts`, for `read`
    connection: RefCell<Option<Connection>>,
}

/// How long to wait for OpenCode while it writes to the database.
const OPENCODE_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
/// The title OpenCode gives a session until it has one (the palette then shows its first prompt).
const OPENCODE_NO_TITLE: &str = "New session - ";

impl HistorySource for OpenCodeHistory {
    fn agent(&self) -> AiAgent {
        AiAgent::OpenCode
    }
    fn transcripts(&self) -> Option<Vec<Transcript>> {
        if !self.database.is_file() {
            return Some(vec![]);
        }
        let connection = Connection::open_with_flags(
            &self.database,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        connection.busy_timeout(OPENCODE_BUSY_TIMEOUT).ok()?;
        let transcripts = opencode_sessions(&connection, &self.database)?;
        *self.connection.borrow_mut() = Some(connection);
        Some(transcripts)
    }
    fn read(&self, transcript: &Transcript, _from: u64) -> Option<(String, u64)> {
        let connection = self.connection.borrow();
        let lines = opencode_lines(connection.as_ref()?, &transcript.id).ok()?;
        Some((lines, transcript.size))
    }
    fn read_line(&self, line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
        read_opencode_line(line, conversation, messages)
    }
}

/// OpenCode's sessions (but subagents'), from both schemas; `None` if neither can be read.
fn opencode_sessions(connection: &Connection, database: &Path) -> Option<Vec<Transcript>> {
    let mut sessions: BTreeMap<String, Transcript> = BTreeMap::new();
    let mut readable = false;
    for (session_table, message_table) in
        [("session_v2", "session_message"), ("session", "message")]
    {
        let query = format!(
            "SELECT s.id, s.time_updated, \
             (SELECT count(*) FROM {messages} m WHERE m.session_id = s.id) \
             FROM {sessions} s WHERE s.parent_id IS NULL",
            sessions = session_table,
            messages = message_table,
        );
        let Ok(mut statement) = connection.prepare(&query) else {
            continue;
        };
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?.unwrap_or(0).max(0) as u64,
                row.get::<_, i64>(2)?.max(0) as u64,
            ))
        });
        let Ok(rows) = rows else {
            continue;
        };
        readable = true;
        for (id, updated, messages) in rows.flatten() {
            let session = sessions.entry(id.clone()).or_insert_with(|| Transcript {
                path: format!("{}#{}", database.display(), id),
                id,
                size: 0,
                modified: 0,
                whole: true,
            });
            session.size = session.size.max(messages);
            session.modified = session.modified.max(updated);
        }
    }
    readable.then(|| sessions.into_values().collect())
}

/// A session of OpenCode as lines (see `read_opencode_line`): its title and folder, then its
/// messages with their text parts.
fn opencode_lines(connection: &Connection, id: &str) -> rusqlite::Result<String> {
    let mut lines = String::new();
    let mut line = |value: serde_json::Value| {
        lines.push_str(&value.to_string());
        lines.push('\n');
    };
    for table in ["session_v2", "session"] {
        let query = format!("SELECT title, directory FROM {} WHERE id = ?1", table);
        let found = connection.query_row(&query, [id], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        });
        if let Ok((title, directory)) = found {
            line(serde_json::json!({"type": "session", "title": title, "directory": directory}));
            break;
        }
    }
    let json = |text: String| serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let parts_of = |query: &str| -> rusqlite::Result<HashMap<String, Vec<serde_json::Value>>> {
        let mut parts: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
        let mut statement = connection.prepare(query)?;
        let rows = statement.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        for (message, data) in rows.flatten() {
            parts.entry(message).or_default().push(json(data));
        }
        Ok(parts)
    };
    // the new schema: a message's text may be in it or in its parts
    let messages = connection
        .prepare(
            "SELECT id, type, time_created, data FROM session_message \
             WHERE session_id = ?1 ORDER BY seq",
        )
        .and_then(|mut statement| {
            statement
                .query_map([id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default();
    if !messages.is_empty() {
        let mut parts = parts_of(
            "SELECT message_id, data FROM session_part \
             WHERE session_id = ?1 AND type = 'text' ORDER BY message_id, ordinal",
        )
        .unwrap_or_default();
        for (message, kind, time, data) in messages {
            let parts = parts.remove(&message).unwrap_or_default();
            line(
                serde_json::json!({"type": kind, "time": time, "data": json(data), "parts": parts}),
            );
        }
        return Ok(lines);
    }
    // the old schema: a message's text is in its parts
    let mut parts = parts_of(
        "SELECT message_id, data FROM part \
         WHERE session_id = ?1 AND json_extract(data, '$.type') = 'text' \
         ORDER BY time_created, id",
    )?;
    let mut statement = connection.prepare(
        "SELECT id, time_created, data FROM message \
         WHERE session_id = ?1 ORDER BY time_created, id",
    )?;
    let rows = statement.query_map([id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    for (message, time, data) in rows.flatten() {
        let parts = parts.remove(&message).unwrap_or_default();
        line(
            serde_json::json!({"type": "message", "time": time, "data": json(data), "parts": parts}),
        );
    }
    Ok(lines)
}

/// Reads a line `opencode_lines` made: the session's title and folder, or a message (`data` is
/// OpenCode's, in either schema), its tokens and what it cost.
fn read_opencode_line(line: &str, conversation: &mut Conversation, messages: &mut Vec<Message>) {
    let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
        return;
    };
    fn text_of(value: &serde_json::Value) -> Option<&str> {
        value.as_str().filter(|t| !t.trim().is_empty())
    }
    if entry["type"] == "session" {
        if let Some(title) = text_of(&entry["title"]).filter(|t| !t.starts_with(OPENCODE_NO_TITLE))
        {
            conversation.title = Some(title.to_owned());
        }
        if let Some(directory) = text_of(&entry["directory"]) {
            conversation.cwd = Some(windows_slashes(directory));
        }
        return;
    }
    let data = &entry["data"];
    // (`role` in the old schema; the new one has the message's type)
    let role = match data["role"].as_str().or(entry["type"].as_str()) {
        Some("user") => "user",
        Some("assistant") => "assistant",
        // (what OpenCode added, eg. reminders, summaries of compacted messages)
        _ => return,
    };
    let tokens = &data["tokens"];
    if role == "assistant" && tokens.is_object() {
        let model = text_of(&data["modelID"])
            .or(text_of(&data["model"]["id"]))
            .unwrap_or("opencode")
            .to_owned();
        let count = |value: &serde_json::Value| value.as_u64().unwrap_or(0);
        let usage = ModelUsage {
            model: model.clone(),
            input: count(&tokens["input"]),
            cache_write_5m: count(&tokens["cache"]["write"]),
            cache_read: count(&tokens["cache"]["read"]),
            output: count(&tokens["output"]) + count(&tokens["reasoning"]),
            cost: data["cost"].as_f64(),
            ..Default::default()
        };
        conversation.usage_of(&model).add(&usage, 1);
    }
    let is_text = |item: &&serde_json::Value| {
        item["type"] == "text" && item["synthetic"] != true && item["ignored"] != true
    };
    let mut texts: Vec<&str> = text_of(&data["text"]).into_iter().collect();
    for items in [&data["content"], &entry["parts"]] {
        if let Some(items) = items.as_array() {
            texts.extend(
                items
                    .iter()
                    .filter(is_text)
                    .filter_map(|i| text_of(&i["text"])),
            );
        }
    }
    let text = texts.join("\n");
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let time = entry["time"]
        .as_u64()
        .map_or(conversation.updated, |milliseconds| milliseconds / 1000);
    messages.push(Message {
        role,
        time,
        text: truncate_chars(text, MAX_MESSAGE_CHARS),
    });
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
    // the words a fuzzy search matched that are not the words searched for (to highlight them)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    terms: Vec<String>,
    // it has all that was typed, together (else only all the words: no conversation has it)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    whole: bool,
}

/// What `search` looks for.
#[derive(Debug, Clone, Default, PartialEq)]
struct Query {
    words: Vec<String>,
    fuzzy: bool,
    // the conversations' folders must have one of these in their path (see `in_folder`)
    folders: Vec<String>,
    // text a message (or the title) must have as it is (`--phrase`, what was typed in quotes),
    // as `phrase_key` gives it
    phrases: Vec<String>,
    // the words as typed, together (as `phrase_key` gives it): the conversations with a message
    // that has all of it come first
    sentence: Option<String>,
    // `--case-sensitive`: the words as typed (punctuation around them aside), each of which has
    // to be there in its case
    case_words: Vec<String>,
    // `--regex <pattern>`: what the messages are searched for instead of words
    regex: Option<String>,
    case_sensitive: bool,
}

impl Query {
    fn parse(args: &[String]) -> Query {
        let mut query = Query::default();
        let mut typed = vec![];
        let mut case_sensitive = false;
        let mut phrases_typed = vec![];
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--fuzzy" => query.fuzzy = true,
                "--case-sensitive" => case_sensitive = true,
                "--regex" => query.regex = args.next().cloned(),
                "--in" => query.folders.extend(args.next().map(|f| folder_key(f))),
                "--phrase" => {
                    if let Some(phrase) = args.next() {
                        let key = phrase_key(phrase);
                        phrases_typed.push(phrase.clone());
                        if !key.is_empty() {
                            query.words.extend(words_of(phrase));
                            query.phrases.push(key);
                        }
                    }
                },
                "--" => typed.extend(args.by_ref().cloned()),
                word => typed.push(word.to_owned()),
            }
        }
        for word in &typed {
            query.words.extend(words_of(word));
        }
        let sentence = phrase_key(&typed.join(" "));
        if sentence.split(' ').count() > 1 {
            query.sentence = Some(sentence);
        }
        query.words.dedup();
        query.case_sensitive = case_sensitive;
        if case_sensitive {
            query.case_words = typed
                .iter()
                .chain(&phrases_typed)
                .flat_map(|t| t.split_whitespace())
                .map(|w| w.trim_matches(is_edge_punctuation).to_owned())
                .filter(|w| !w.is_empty())
                .collect();
            query.case_words.dedup();
        }
        query
    }
}

/// The words to look for in text: lowercase, without the punctuation around them (`word,` is
/// `word`; `it's`, `c++`, `--resume` stay as they are).
fn words_of(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| word.trim_matches(is_edge_punctuation).to_lowercase())
        .filter(|word| !word.is_empty())
        .collect()
}

fn is_edge_punctuation(c: char) -> bool {
    matches!(
        c,
        ',' | '.'
            | ';'
            | ':'
            | '!'
            | '?'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '"'
            | '\''
            | '`'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '…'
    )
}

/// Text as phrases are compared: its words (`words_of`) with a space between them, so that
/// case, line breaks and the punctuation around words do not count.
fn phrase_key(text: &str) -> String {
    words_of(text).join(" ")
}

/// A path as folders are compared: lowercase, with `/` between its parts and none at the end.
fn folder_key(path: &str) -> String {
    let path = path.trim().replace('\\', "/").to_lowercase();
    path.trim_end_matches('/').to_owned()
}

/// Whether a conversation's folder is one of `folders`: its path has one of them in it, written
/// as it is or from `~` (the home folder).
fn in_folder(cwd: Option<&str>, folders: &[String], home: Option<&str>) -> bool {
    if folders.is_empty() {
        return true;
    }
    let Some(cwd) = cwd else {
        return false;
    };
    let cwd = folder_key(cwd);
    let from_home = home
        .map(folder_key)
        .filter(|home| !home.is_empty())
        .and_then(|home| cwd.strip_prefix(&home).map(|rest| format!("~{}", rest)));
    folders.iter().any(|folder| {
        cwd.contains(folder.as_str())
            || from_home
                .as_deref()
                .map_or(false, |path| path.contains(folder.as_str()))
    })
}

/// Finds the words of a query in text, exactly or (fuzzy) a typo or two from a word of the text.
struct Matcher<'q> {
    words: &'q [String],
    // (matching case: see `Query::case_words`)
    case_words: &'q [String],
    phrases: &'q [String],
    sentence: Option<&'q String>,
    fuzzy: bool,
    // for a word of the text, the words searched for it is close to (bit `i` for `words[i]`; the
    // same words come up again and again)
    close: HashMap<String, u64, std::hash::BuildHasherDefault<Fnv>>,
    // for each word, the words close to it in the conversation being searched (see `prepare`)
    near: Vec<Vec<String>>,
}

impl<'q> Matcher<'q> {
    fn new(query: &'q Query) -> Self {
        Matcher {
            words: &query.words,
            case_words: &query.case_words,
            phrases: &query.phrases,
            sentence: query.sentence.as_ref(),
            fuzzy: query.fuzzy,
            close: HashMap::default(),
            near: vec![vec![]; query.words.len()],
        }
    }
    /// Before a conversation is searched: finds the words in it (`lower`, all its text in
    /// lowercase) that are close to the words searched for, so that `find` only has to look for
    /// those in each message.
    fn prepare(&mut self, lower: &str) {
        for near in &mut self.near {
            near.clear();
        }
        let fuzzy_words: Vec<usize> = (0..self.words.len().min(64))
            .filter(|&i| self.fuzzy && self.words[i].chars().count() >= FUZZY_MIN_CHARS)
            .collect();
        if fuzzy_words.is_empty() {
            return;
        }
        // (only words long enough to be close to one of them: a word is a typo or two from them)
        let shortest = fuzzy_words
            .iter()
            .map(|&i| self.words[i].len())
            .min()
            .unwrap_or(0)
            .saturating_sub(2)
            .max(3);
        let words = self.words;
        for token in lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|token| token.len() >= shortest)
        {
            let mask = match self.close.get(token) {
                Some(mask) => *mask,
                None => {
                    let mask = fuzzy_words
                        .iter()
                        .filter(|&&i| {
                            !token.contains(words[i].as_str()) && is_close_word(&words[i], token)
                        })
                        .fold(0u64, |mask, &i| mask | 1 << i);
                    self.close.insert(token.to_owned(), mask);
                    mask
                },
            };
            if mask != 0 {
                for &i in &fuzzy_words {
                    if mask & 1 << i != 0 && !self.near[i].iter().any(|t| t == token) {
                        self.near[i].push(token.to_owned());
                    }
                }
            }
        }
    }
    /// Marks the words `lower` (lowercase text of the conversation `prepare` was given) has in
    /// `found`, and adds the words of the text that a fuzzy search matched to `terms`; returns how
    /// many words it has.
    fn find(&self, lower: &str, found: &mut [bool], terms: &mut BTreeSet<String>) -> usize {
        let mut count = 0;
        for (i, word) in self.words.iter().enumerate() {
            if has_word_start(lower, word) {
                found[i] = true;
                count += 1;
                continue;
            }
            if let Some(token) = self.near[i].iter().find(|t| lower.contains(t.as_str())) {
                found[i] = true;
                count += 1;
                if terms.len() < MAX_TERMS {
                    terms.insert(token.clone());
                }
            }
        }
        count
    }
}

/// Whether `text` has `word` at the start of one of its words ("build" is in "builds" and
/// "re-build", not in "rebuilds").
fn has_word_start(text: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find(word) {
        let start = from + at;
        if text[..start]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_alphanumeric())
        {
            return true;
        }
        from = start + word.len();
    }
    false
}

/// FNV-1a: a quick hash for the many short words of the text (see `Matcher::close`).
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf29ce484222325)
    }
}

impl std::hash::Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ *b as u64).wrapping_mul(0x100000001b3);
        }
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Words shorter than this are only found as they are.
const FUZZY_MIN_CHARS: usize = 5;
const MAX_TERMS: usize = 12;

/// Whether `token` (a word of the text) is a typo or two from `word`, or starts with something
/// that is (`refactr` is close to `refactoring`): one edit for words up to 7 letters, two for
/// longer ones.
fn is_close_word(word: &str, token: &str) -> bool {
    let word: Vec<char> = word.chars().collect();
    let token: Vec<char> = token.chars().collect();
    let edits = if word.len() < 8 { 1 } else { 2 };
    if token.len() + edits < word.len() || token.len() > 40 {
        return false;
    }
    if edit_distance(&word, &token) <= edits {
        return true;
    }
    // (a prefix of the token, as long as the word give or take an edit)
    (word.len().saturating_sub(1)..=word.len() + 1)
        .filter(|&n| n < token.len())
        .any(|n| edit_distance(&word, &token[..n]) <= edits)
}

/// The edits (insertions, deletions, substitutions and swaps of two neighbours) from `a` to `b`.
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        rows[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (rows[i - 1][j] + 1)
                .min(rows[i][j - 1] + 1)
                .min(rows[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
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

fn search(dir: &Path, query: &Query, out: &mut impl Write) -> Result<(), String> {
    if let Some(pattern) = &query.regex {
        return search_regex(dir, query, pattern, out);
    }
    if query.words.is_empty() {
        return Ok(());
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    let conversations: Vec<Conversation> = match fs::read(dir.join(CONVERSATIONS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.to_string()),
    };
    let texts: Vec<Option<String>> = conversations
        .iter()
        .map(|c| {
            in_folder(c.cwd.as_deref(), &query.folders, home.as_deref())
                .then(|| fs::read_to_string(dir.join(TEXT_DIR).join(&c.text)).unwrap_or_default())
        })
        .collect();
    // (the conversations are searched on all the cores, a thread each: each thread every
    // `threads`th one, then back in their order, latest first)
    let find = |query: &Query| {
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(conversations.len().max(1));
        let mut results: Vec<(usize, SearchResult)> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..threads)
                .map(|first| {
                    let (conversations, texts) = (&conversations, &texts);
                    scope.spawn(move || {
                        let mut matcher = Matcher::new(query);
                        let mut found = vec![];
                        for i in (first..conversations.len()).step_by(threads) {
                            if let Some(text) = &texts[i] {
                                if let Some(result) =
                                    match_conversation(&conversations[i], text, &mut matcher)
                                {
                                    found.push((i, result));
                                }
                            }
                        }
                        found
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap_or_default())
                .collect()
        });
        results.sort_by_key(|(i, _)| *i);
        results.into_iter().map(|(_, r)| r).collect::<Vec<_>>()
    };
    // all that was typed, together (punctuation and case aside) - else, if no conversation has
    // it, all the words (both are found in one pass: `whole` says which a conversation has)
    let mut results = find(query);
    if results.iter().any(|r| r.whole) {
        results.retain(|r| r.whole);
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
    matcher: &mut Matcher,
) -> Option<SearchResult<'a>> {
    let words = matcher.words;
    let about = format!(
        "{} {} {} {}",
        c.title.as_deref().unwrap_or(""),
        c.first_prompt.as_deref().unwrap_or(""),
        c.cwd.as_deref().unwrap_or(""),
        c.agent
    )
    .to_lowercase();
    if matcher.fuzzy {
        matcher.prepare(&format!("{}\n{}", about, text.to_lowercase()));
    }
    let mut found = vec![false; words.len()];
    let mut terms = BTreeSet::new();
    let in_title = matcher.find(&about, &mut found, &mut terms);
    // the phrases (and the whole sentence) a text has: only looked for in one that has all the
    // words of the first phrase, the rest takes a while
    let phrases = matcher.phrases;
    let sentence = matcher.sentence;
    // (fuzzy: the sentence with typos in it, in a message that has at least half of its words -
    // found by a local alignment scored like fzf's, see `fzf`)
    let fuzzy_sentence = sentence.filter(|_| matcher.fuzzy);
    let perfect = fuzzy_sentence.map_or(0, |s| fzf::perfect_score(s));
    let near = &matcher.near;
    let near_sentence = |text: &str| -> Option<String> {
        let sentence = fuzzy_sentence?;
        // (only around the words of it the message has - or words close to them: an alignment
        // good enough covers some of them, and the rest of a long message takes a while)
        let windows = sentence_windows(text, sentence, words, near);
        let (window, alignment) = windows
            .into_iter()
            .filter_map(|w| fzf::align(sentence, w).map(|a| (w, a)))
            .max_by_key(|(_, a)| a.score)?;
        if fzf::quality(sentence, &alignment, perfect) < fzf::MIN_QUALITY {
            return None;
        }
        let text = window;
        // what it covers, from the start of its first word to the end of its last
        let chars: Vec<char> = text.chars().collect();
        let mut start = alignment.start;
        while start > 0 && chars[start - 1].is_alphanumeric() {
            start -= 1;
        }
        let mut end = alignment.end;
        while end < chars.len() && chars[end].is_alphanumeric() {
            end += 1;
        }
        let covered: String = chars[start..end].iter().collect();
        Some(phrase_key(&covered)).filter(|k| !k.is_empty())
    };
    let has_phrases = |lower: &str, text: &dyn Fn() -> String| -> (Vec<bool>, bool) {
        let needed = phrases.iter().chain(sentence);
        let mut key = None;
        let mut has = |phrase: &String, last_is_typed: bool| {
            if !phrase.split(' ').all(|word| lower.contains(word)) {
                return false;
            }
            // (whole words: " a b " in " x a b y " - but the last word of what was typed may be
            // the start of one, still being typed: " a b" in " x a bc y ")
            let key = key.get_or_insert_with(|| format!(" {} ", phrase_key(&text())));
            if last_is_typed {
                key.contains(&format!(" {}", phrase))
            } else {
                key.contains(&format!(" {} ", phrase))
            }
        };
        let found: Vec<bool> = needed
            .enumerate()
            .map(|(i, phrase)| has(phrase, i == phrases.len()))
            .collect();
        let whole = sentence.is_some() && found.last().copied().unwrap_or(false);
        let phrases_found = found[..phrases.len()].to_vec();
        (phrases_found, whole)
    };
    let (mut phrase_found, in_title_whole) = has_phrases(&about, &|| about.clone());
    // (words found, it has the whole sentence, line, role, time, escaped text, what a fuzzy
    // search found of the sentence)
    let mut hits: Vec<(usize, bool, usize, &str, u64, &str, Option<String>)> = vec![];
    let mut near_found = vec![];
    for (line_number, line) in text.lines().enumerate() {
        let Some((role, time, escaped)) = split_line(line) else {
            continue;
        };
        let lower = escaped.to_lowercase();
        let count = matcher.find(&lower, &mut found, &mut terms);
        if count > 0 {
            let (phrases_here, mut whole) = if phrases.is_empty() && sentence.is_none() {
                (vec![], false)
            } else {
                has_phrases(&lower, &|| unescape(escaped))
            };
            for (found, here) in phrase_found.iter_mut().zip(phrases_here) {
                *found |= here;
            }
            let mut near = None;
            if !whole && fuzzy_sentence.is_some() && count * 2 >= words.len() {
                near = near_sentence(&unescape(escaped));
                if let Some(key) = &near {
                    whole = true;
                    if !near_found.contains(key) && near_found.len() < MAX_TERMS {
                        near_found.push(key.clone());
                    }
                }
            }
            hits.push((count, whole, line_number, role, time, escaped, near));
        }
    }
    // (all the words - but a fuzzy search that found the sentence needs no more)
    if (found.iter().any(|f| !f) && near_found.is_empty()) || phrase_found.iter().any(|f| !f) {
        return None;
    }
    // matching case: the messages with one of the words in its case, and each of them somewhere
    let case_words = matcher.case_words;
    if !case_words.is_empty() {
        let about_raw = format!(
            "{} {} {}",
            c.title.as_deref().unwrap_or(""),
            c.first_prompt.as_deref().unwrap_or(""),
            c.cwd.as_deref().unwrap_or("")
        );
        let mut found_cased: Vec<bool> = case_words
            .iter()
            .map(|w| has_word_start(&about_raw, w))
            .collect();
        hits.retain(|hit| {
            let text = unescape(hit.5);
            let mut any = false;
            for (i, word) in case_words.iter().enumerate() {
                if has_word_start(&text, word) {
                    found_cased[i] = true;
                    any = true;
                }
            }
            any
        });
        if found_cased.iter().any(|f| !f) {
            return None;
        }
    }
    let whole = hits.iter().filter(|h| h.1).count();
    let has_whole = sentence.is_some() && (whole > 0 || in_title_whole);
    let matches = hits.iter().filter(|h| h.0 == words.len()).count();
    // (what was found of the sentence, to highlight, first)
    let terms: Vec<String> = near_found
        .into_iter()
        .chain(terms.into_iter().filter(|t| !words.contains(t)))
        .collect();
    // (where snippets start: at a word searched for, or one a fuzzy search matched)
    let snippet_words: Vec<String> = words.iter().chain(terms.iter()).cloned().collect();
    // the messages with the whole sentence first, then those with the most words, then the latest
    hits.sort_by_key(|h| {
        (
            std::cmp::Reverse(h.1),
            std::cmp::Reverse(h.0),
            std::cmp::Reverse(h.2),
        )
    });
    let score = if whole > 0 || in_title_whole {
        100_000 + whole.min(20) as u64 * 1000
    } else {
        0
    } + matches.min(20) as u64 * 10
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
            .map(|(_, has_sentence, line, role, time, escaped, near)| {
                let text = unescape(escaped);
                // (at the sentence, in a message that has it - or what a fuzzy search found of it)
                let snippet = match (near.as_ref(), sentence.filter(|_| has_sentence)) {
                    (Some(near), _) => snippet_at_phrase(&text, near, &snippet_words),
                    (None, Some(sentence)) => snippet_at_phrase(&text, sentence, &snippet_words),
                    (None, None) => snippet(&text, &snippet_words),
                };
                Hit {
                    line,
                    role: role.to_owned(),
                    time,
                    snippet,
                }
            })
            .collect(),
        terms,
        whole: has_whole,
    })
}

/// `search` for a regular expression (`--regex`): the conversations with messages it matches,
/// those with the most first, with what it matched (to highlight) as their terms.
fn search_regex(
    dir: &Path,
    query: &Query,
    pattern: &str,
    out: &mut impl Write,
) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Ok(());
    }
    let regex = regex::RegexBuilder::new(pattern)
        .case_insensitive(!query.case_sensitive)
        .size_limit(1 << 22)
        .build()
        .map_err(|e| e.to_string())?;
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok();
    let conversations: Vec<Conversation> = match fs::read(dir.join(CONVERSATIONS_FILE)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.to_string()),
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(conversations.len().max(1));
    let mut results: Vec<(usize, SearchResult)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|first| {
                let (conversations, regex, home) = (&conversations, &regex, &home);
                scope.spawn(move || {
                    let mut found = vec![];
                    for i in (first..conversations.len()).step_by(threads) {
                        let c = &conversations[i];
                        if !in_folder(c.cwd.as_deref(), &query.folders, home.as_deref()) {
                            continue;
                        }
                        let text =
                            fs::read_to_string(dir.join(TEXT_DIR).join(&c.text)).unwrap_or_default();
                        if let Some(result) = match_regex(c, &text, regex) {
                            found.push((i, result));
                        }
                    }
                    found
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
            .collect()
    });
    results.sort_by_key(|(i, _)| *i);
    let mut results: Vec<SearchResult> = results.into_iter().map(|(_, r)| r).collect();
    results.sort_by_key(|r| std::cmp::Reverse(r.score));
    for result in results.into_iter().take(MAX_RESULTS) {
        let line = serde_json::to_string(&result).map_err(|e| e.to_string())?;
        writeln!(out, "{}", line).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn match_regex<'a>(
    c: &'a Conversation,
    text: &str,
    regex: &regex::Regex,
) -> Option<SearchResult<'a>> {
    let about = format!(
        "{} {} {}",
        c.title.as_deref().unwrap_or(""),
        c.first_prompt.as_deref().unwrap_or(""),
        c.cwd.as_deref().unwrap_or("")
    );
    let in_title = regex.find_iter(&about).any(|m| !m.is_empty());
    let mut terms = BTreeSet::new();
    let mut hits = vec![];
    for (line_number, line) in text.lines().enumerate() {
        let Some((role, time, escaped)) = split_line(line) else {
            continue;
        };
        let message = one_line(&unescape(escaped));
        let mut first = None;
        for m in regex.find_iter(&message).filter(|m| !m.is_empty()) {
            first.get_or_insert(m.start());
            if terms.len() < MAX_TERMS {
                terms.insert(m.as_str().trim().to_lowercase());
            }
        }
        if let Some(at) = first {
            hits.push(Hit {
                line: line_number,
                role: role.to_owned(),
                time,
                snippet: snippet_around(&message, at),
            });
        }
    }
    if hits.is_empty() && !in_title {
        return None;
    }
    let matches = hits.len();
    let score = matches.min(20) as u64 * 10
        + if matches > 0 { 1000 } else { 0 }
        + in_title as u64 * 200;
    hits.reverse();
    hits.truncate(HITS_PER_RESULT);
    Some(SearchResult {
        agent: &c.agent,
        id: &c.id,
        score,
        matches,
        hits,
        terms: terms.into_iter().filter(|t| !t.is_empty()).collect(),
        whole: false,
    })
}

/// The parts of `text` a sentence with typos may be in: around the words of it that are in the
/// text (of 4 letters or more, shorter ones are everywhere), or the words close to them that a
/// fuzzy search found (`near`), with room for the sentence on each side - or the whole text if
/// that is most of it.
fn sentence_windows<'t>(
    text: &'t str,
    sentence: &str,
    words: &[String],
    near: &[Vec<String>],
) -> Vec<&'t str> {
    let lower = text.to_lowercase();
    // (offsets in `lower` are offsets in `text` only if lowercasing kept the lengths)
    if lower.len() != text.len() || text.len() < sentence.len() * 4 {
        return vec![text];
    }
    let room = sentence.len() + 8;
    let anchors = words
        .iter()
        .filter(|w| w.chars().count() >= 4)
        .chain(near.iter().flatten());
    let mut spans: Vec<(usize, usize)> = vec![];
    for anchor in anchors {
        for (at, _) in lower.match_indices(anchor.as_str()).take(64) {
            spans.push((
                at.saturating_sub(room),
                (at + anchor.len() + room).min(text.len()),
            ));
        }
    }
    if spans.is_empty() {
        return vec![];
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = vec![];
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    if merged.iter().map(|(s, e)| e - s).sum::<usize>() * 3 > text.len() * 2 {
        return vec![text];
    }
    // (out to the edges of words, on character boundaries)
    let bytes = text.as_bytes();
    merged
        .into_iter()
        .map(|(mut start, mut end)| {
            while start > 0
                && !(text.is_char_boundary(start) && bytes[start - 1].is_ascii_whitespace())
            {
                start -= 1;
            }
            while end < text.len()
                && !(text.is_char_boundary(end) && bytes[end].is_ascii_whitespace())
            {
                end += 1;
            }
            &text[start..end]
        })
        .collect()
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
    snippet_around(&text, at)
}

/// As `snippet`, around where the message has `phrase` (as `phrase_key` gives it).
fn snippet_at_phrase(text: &str, phrase: &str, words: &[String]) -> String {
    let line = one_line(text);
    match phrase_offset(&line, phrase) {
        Some(at) => snippet_around(&line, at),
        None => snippet(text, words),
    }
}

/// Where (a byte offset) the words of `phrase` are in `text`, one after the other: the first
/// may be the end of a word, the last the start of one.
fn phrase_offset(text: &str, phrase: &str) -> Option<usize> {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    let words: Vec<(usize, String)> = text
        .split_whitespace()
        .map(|word| {
            let at = word.as_ptr() as usize - text.as_ptr() as usize;
            (at, word.trim_matches(is_edge_punctuation).to_lowercase())
        })
        .filter(|(_, word)| !word.is_empty())
        .collect();
    let last = wanted.len().checked_sub(1)?;
    words.windows(wanted.len()).find_map(|window| {
        let fits = window
            .iter()
            .zip(&wanted)
            .enumerate()
            .all(|(i, ((_, word), want))| match (i == 0, i == last) {
                (true, true) => word.contains(want),
                (true, false) => word.ends_with(want),
                (false, true) => word.starts_with(want),
                (false, false) => word == want,
            });
        fits.then_some(window[0].0)
    })
}

/// The part of `text` (on one line) from a little before `at` (a byte offset).
fn snippet_around(text: &str, at: usize) -> String {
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
    // set once the session was handed over to a background job (see `live_sessions`)
    #[serde(rename = "parkedJobId")]
    parked_job_id: Option<String>,
}

fn live(sources: &Sources, out: &mut impl Write) -> Result<(), String> {
    for session in live_sessions(sources) {
        let line = serde_json::to_string(&session).map_err(|e| e.to_string())?;
        writeln!(out, "{}", line).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The Claude Code processes running now.
fn live_sessions(sources: &Sources) -> Vec<LiveSession> {
    let mut sessions = vec![];
    let Some(claude) = &sources.claude else {
        return sessions;
    };
    let Ok(files) = fs::read_dir(claude.join("sessions")) else {
        return sessions;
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
        // (a session handed over to a background job, which goes on with the conversation as
        // another session: Claude Code no longer updates its file, whose status stays as it was
        // then - eg. busy, for days. The job itself, `kind` "bg", is listed: someone can prompt it)
        if process.parked_job_id.is_some() {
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
        sessions.push(session);
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A background job is live like any session (it can be prompted), the session handed over
    /// to it is not (its file is no longer updated).
    #[test]
    fn live_sessions_are_the_running_ones_but_parked() {
        let root = temp_dir("live");
        let claude = root.join("claude");
        fs::create_dir_all(claude.join("sessions")).unwrap();
        let me = std::process::id();
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let write = |name: &str, extra: &str| {
            let json = format!(
                r#"{{"pid":{},"sessionId":"{}","startedAt":{},"status":"busy"{}}}"#,
                me, name, now_ms, extra
            );
            fs::write(claude.join("sessions").join(format!("{}.json", name)), json).unwrap();
        };
        write("job", r#","kind":"bg","jobId":"job""#);
        write("parked", r#","kind":"interactive","parkedJobId":"job""#);
        write("typed", r#","kind":"interactive""#);
        let sources = Sources {
            claude: Some(claude),
            ..Default::default()
        };
        let mut ids: Vec<String> = live_sessions(&sources).into_iter().map(|s| s.id).collect();
        ids.sort();
        assert_eq!(ids, ["job", "typed"]);
        let _ = fs::remove_dir_all(&root);
    }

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
    fn old_transcripts_are_archived_restored_and_deleted() {
        let root = temp_dir("archive");
        let claude = root.join("claude");
        let project = claude.join("projects").join("C--repo");
        fs::create_dir_all(project.join("old").join("subagents")).unwrap();
        let line = claude_line("user", "Polish the gizmo", "2026-01-01T00:00:00Z");
        for id in ["old", "new"] {
            fs::write(project.join(format!("{}.jsonl", id)), &line).unwrap();
        }
        fs::write(project.join("old").join("subagents").join("a.jsonl"), &line).unwrap();
        // (not active for 20 days)
        let file = fs::OpenOptions::new()
            .write(true)
            .open(project.join("old.jsonl"))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(20 * 24 * 60 * 60))
            .unwrap();
        drop(file);
        let sources = Sources {
            claude: Some(claude.clone()),
            codex: None,
            archive: Some(root.join("cache").join(ARCHIVE_DIR)),
            mirror: Some(root.join("mirror")),
            ..Default::default()
        };
        let dir = root.join("cache").join(INDEX_DIR);
        let conversations = |dir: &Path| -> Vec<Conversation> {
            serde_json::from_slice(&fs::read(dir.join(CONVERSATIONS_FILE)).unwrap()).unwrap()
        };
        index(&dir, &sources).unwrap();
        // older than 14 days: moved to the archive, with its folder, and still in the index
        index_and_archive(&dir, &sources, Some(14)).unwrap();
        let archived = root
            .join("cache")
            .join(ARCHIVE_DIR)
            .join("claude")
            .join("projects")
            .join("C--repo");
        assert!(!project.join("old.jsonl").exists() && !project.join("old").exists());
        assert!(archived.join("old.jsonl").exists());
        assert!(archived
            .join("old")
            .join("subagents")
            .join("a.jsonl")
            .exists());
        assert!(project.join("new.jsonl").exists());
        let found = conversations(&dir);
        assert_eq!(found.len(), 2);
        let old = found.iter().find(|c| c.id == "old").unwrap();
        assert!(!old.transcript_gone);
        assert!(old.transcript.contains(ARCHIVE_DIR));
        index(&dir, &sources).unwrap();
        assert_eq!(conversations(&dir).len(), 2);
        assert!(conversations(&dir).iter().all(|c| !c.transcript_gone));
        // back, to continue it
        restore(&dir, &sources, "claude", "old").unwrap();
        assert!(project.join("old.jsonl").exists() && project.join("old").is_dir());
        assert!(!archived.join("old.jsonl").exists());
        index(&dir, &sources).unwrap();
        let found = conversations(&dir);
        assert_eq!(found.len(), 2);
        assert!(found
            .iter()
            .all(|c| !c.transcript_gone && !c.transcript.contains(ARCHIVE_DIR)));
        // deleted: the transcript, its folder and what the index has
        let list = root.join("cache").join(DELETE_FILE);
        fs::write(&list, "claude\told\nclaude\tmissing\n").unwrap();
        assert_eq!(delete(&dir, &sources, &list).unwrap(), 1);
        assert!(!project.join("old.jsonl").exists() && !project.join("old").exists());
        assert!(!list.exists());
        index(&dir, &sources).unwrap();
        let found = conversations(&dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "new");
        // the palette's copy, in step (without the state, and without the text of "old")
        let mirror = root.join("mirror");
        assert_eq!(conversations(&mirror), found);
        assert!(!mirror.join(STATE_FILE).exists());
        assert!(mirror.join(TEXT_DIR).join(&found[0].text).exists());
        assert_eq!(fs::read_dir(mirror.join(TEXT_DIR)).unwrap().count(), 1);
        // an index left in the cache folder is taken, once
        let (old, moved) = (root.join("old_index"), root.join("new_index"));
        copy_recursively(&dir, &old).unwrap();
        adopt_old_index(&old, &moved);
        assert!(moved.join(STATE_FILE).exists() && !old.join(STATE_FILE).exists());
        assert_eq!(conversations(&moved), found);
        let _ = fs::remove_dir_all(&root);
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
            archive: None,
            mirror: None,
            ..Default::default()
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

        let query =
            |args: &[&str]| Query::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let mut out = vec![];
        search(&dir, &query(&["FROBNICATOR", "buffer"]), &mut out).unwrap();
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
        search(&dir, &query(&["gizmo crash"]), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
        let mut out = vec![];
        search(&dir, &query(&["widget", "frobnicator"]), &mut out).unwrap();
        assert!(out.is_empty());
        // a typo finds it only with --fuzzy, which says what it matched
        let mut out = vec![];
        search(&dir, &query(&["frobnicatr", "bufer"]), &mut out).unwrap();
        assert!(out.is_empty());
        let mut out = vec![];
        search(
            &dir,
            &query(&["--fuzzy", "--", "frobnicatr", "bufer"]),
            &mut out,
        )
        .unwrap();
        let result: serde_json::Value =
            serde_json::from_str(String::from_utf8(out).unwrap().trim()).unwrap();
        assert_eq!(result["id"], "abc");
        assert_eq!(
            result["terms"],
            serde_json::json!(["buffer", "frobnicator"])
        );
        assert!(result["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("frobnicator"));
        // only the conversations in a folder
        let mut out = vec![];
        search(&dir, &query(&["--in", "C:/Repo/", "gizmo"]), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
        let mut out = vec![];
        search(&dir, &query(&["--in", "other", "gizmo"]), &mut out).unwrap();
        assert!(out.is_empty());

        // a conversation whose transcript is gone is kept, marked, with its text - also when the
        // index starts from scratch (eg. a new version of it)
        fs::remove_file(&transcript).unwrap();
        index(&dir, &sources).unwrap();
        let conversations = read(&dir);
        assert_eq!(conversations.len(), 2);
        let gone = conversations.iter().find(|c| c.id == "abc").unwrap();
        assert!(gone.transcript_gone);
        assert!(dir.join(TEXT_DIR).join("claude-abc.txt").exists());
        fs::remove_file(dir.join(STATE_FILE)).unwrap();
        index(&dir, &sources).unwrap();
        let conversations = read(&dir);
        assert_eq!(conversations.len(), 2);
        assert!(dir.join(TEXT_DIR).join("claude-abc.txt").exists());
        let mut out = vec![];
        search(&dir, &query(&["gizmo"]), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_whole_sentence_ranks_first_and_quoted_phrases_must_be_there() {
        let conversation = Conversation {
            agent: "claude".to_owned(),
            id: "x".to_owned(),
            ..Default::default()
        };
        let text: String = [
            ("user", "The cat sat on the mat"),
            ("assistant", "A mat, and a cat that sat.\nOn it."),
            ("user", "sat mat cat"),
        ]
        .iter()
        .map(|(role, text)| {
            Message {
                role,
                time: 1,
                text: text.to_string(),
            }
            .to_line()
        })
        .collect();
        let query =
            |args: &[&str]| Query::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let search = |query: &Query| {
            let mut matcher = Matcher::new(query);
            match_conversation(&conversation, &text, &mut matcher).map(|r| {
                (
                    r.score,
                    r.hits.iter().map(|h| h.line).collect::<Vec<_>>(),
                    r.hits[0].snippet.clone(),
                )
            })
        };
        // the message with the sentence first, though another has all of its words too
        let (score, lines, _) = search(&query(&["--", "sat", "ON", "the", "mat"])).unwrap();
        assert!(score >= 100_000);
        assert_eq!(lines[0], 0);
        // punctuation and line breaks aside
        let (score, lines, snippet) = search(&query(&[
            "--", "mat,", "and", "a", "cat", "that", "sat", "on",
        ]))
        .unwrap();
        assert!(score >= 100_000);
        assert_eq!(lines[0], 1);
        assert_eq!(snippet, "A mat, and a cat that sat. On it.");
        // all the words, but not together
        let (score, _, _) = search(&query(&["--", "mat", "sat", "on", "cat", "the"])).unwrap();
        assert!(score < 100_000);
        // quoted: it must be there
        assert!(search(&query(&["--phrase", "cat sat", "--"])).is_some());
        assert!(search(&query(&["--phrase", "mat cat sat on", "--"])).is_none());
        assert_eq!(
            words_of("word, (it's) c++ --resume …"),
            ["word", "it's", "c++", "--resume"]
        );
        assert_eq!(phrase_offset("Hello, the Cat sat.", "cat sat"), Some(11));
        assert_eq!(phrase_offset("Hello, the Cat sat.", "sat cat"), None);
    }

    #[test]
    fn what_was_typed_is_searched_together_else_its_words() {
        let root = temp_dir("whole");
        let project = root.join("claude").join("projects").join("C--repo");
        fs::create_dir_all(&project).unwrap();
        for (id, text) in [
            ("together", "Test, build wasm and copy it"),
            ("apart", "build the wasm, then test"),
            ("inside", "rebuilds the wasm test"),
        ] {
            fs::write(
                project.join(format!("{}.jsonl", id)),
                claude_line("user", text, "2026-01-01T00:00:00Z"),
            )
            .unwrap();
        }
        let sources = Sources {
            claude: Some(root.join("claude")),
            codex: None,
            archive: None,
            mirror: None,
            ..Default::default()
        };
        let dir = root.join("cache").join(INDEX_DIR);
        index(&dir, &sources).unwrap();
        let query =
            |args: &[&str]| Query::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let found = |args: &[&str]| -> Vec<(String, bool)> {
            let mut out = vec![];
            search(&dir, &query(args), &mut out).unwrap();
            String::from_utf8(out)
                .unwrap()
                .lines()
                .map(|l| {
                    let v: serde_json::Value = serde_json::from_str(l).unwrap();
                    (
                        v["id"].as_str().unwrap().to_owned(),
                        v["whole"].as_bool().unwrap_or(false),
                    )
                })
                .collect()
        };
        // together: only the one that has it so (the last word maybe still being typed)
        assert_eq!(
            found(&["test,", "build", "wa"]),
            [("together".to_owned(), true)]
        );
        assert_eq!(
            found(&["test,", "build", "wasm"]),
            [("together".to_owned(), true)]
        );
        // no one has it together: those with all the words, at the start of words
        let mut apart = found(&["wasm", "build", "test"]);
        apart.sort();
        assert_eq!(
            apart,
            [("apart".to_owned(), false), ("together".to_owned(), false)]
        );
        assert!(has_word_start("re-build", "build") && !has_word_start("rebuilds", "build"));
        // fuzzy: the sentence with a typo, found as a whole, with what it found to highlight
        let mut out = vec![];
        search(
            &dir,
            &query(&["--fuzzy", "--", "test,", "biuld", "wasm"]),
            &mut out,
        )
        .unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["id"], "together");
        assert_eq!(lines[0]["whole"], true);
        assert_eq!(lines[0]["terms"][0], "test build wasm");
        // without fuzzy, the typo is not found together
        assert!(found(&["test,", "biuld", "wasm"])
            .iter()
            .all(|(_, whole)| !whole));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn messages_sent_while_claude_works_are_the_users() {
        let mut conversation = Conversation::default();
        let mut messages = vec![];
        let queued = |prompt: &str, origin: &str| {
            serde_json::json!({"type": "attachment", "isSidechain": false, "timestamp": "2026-01-01T00:00:05Z",
                "attachment": {"type": "queued_command", "prompt": prompt, "commandMode": "prompt", "origin": {"kind": origin}}})
            .to_string()
        };
        read_claude_line(
            &queued("also sort by creation time", "human"),
            &mut conversation,
            &mut messages,
        );
        read_claude_line(
            &queued("a task notification", "task"),
            &mut conversation,
            &mut messages,
        );
        read_claude_line(
            r#"{"type":"attachment","attachment":{"type":"file","prompt":"x"}}"#,
            &mut conversation,
            &mut messages,
        );
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].text, "also sort by creation time");
        assert_eq!(
            messages[0].time,
            parse_time(Some("2026-01-01T00:00:05Z")).unwrap()
        );
    }

    #[test]
    fn a_message_sent_with_a_picture_while_claude_works_is_read() {
        let mut conversation = Conversation::default();
        let mut messages = vec![];
        let line = serde_json::json!({"type": "attachment", "isSidechain": false,
            "timestamp": "2026-01-01T00:00:05Z",
            "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                "prompt": [{"type": "text", "text": "do you see the diff? [Image #1]"},
                    {"type": "image", "source": {"type": "base64", "data": "AAAA"}}]}})
        .to_string();
        read_claude_line(&line, &mut conversation, &mut messages);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "do you see the diff? [Image #1]");
    }

    #[test]
    fn tokens_are_counted_by_model_once_per_reply() {
        let mut conversation = Conversation::default();
        let mut messages = vec![];
        let reply = |id: &str, model: &str, input: u64, output: u64, write_1h: u64| {
            serde_json::json!({"type": "assistant", "timestamp": "2026-01-01T00:00:05Z",
                "message": {"id": id, "model": model, "role": "assistant",
                    "content": [{"type": "text", "text": "ok"}],
                    "usage": {"input_tokens": input, "output_tokens": output, "cache_read_input_tokens": 100,
                        "cache_creation_input_tokens": 50, "cache_creation": {"ephemeral_1h_input_tokens": write_1h}}}})
            .to_string()
        };
        // a reply in two parts, each with its tokens so far, then another reply
        for line in [
            reply("m1", "claude-opus-5-5", 10, 5, 0),
            reply("m1", "claude-opus-5-5", 10, 30, 0),
            reply("m2", "claude-opus-5-5", 20, 7, 50),
            reply("m3", "<synthetic>", 0, 0, 0),
        ] {
            read_claude_line(&line, &mut conversation, &mut messages);
        }
        assert_eq!(
            conversation.usage,
            [ModelUsage {
                model: "claude-opus-5-5".to_owned(),
                input: 30,
                cache_write_5m: 50,
                cache_write_1h: 50,
                cache_read: 200,
                output: 37,
                cost: None,
            }]
        );
        // Codex: the model of the turn, and the session's tokens so far
        let mut codex = Conversation::default();
        for line in [
            r#"{"type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":9}}}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":300,"cached_input_tokens":200,"output_tokens":20}}}}"#,
        ] {
            read_codex_line(line, &mut codex, &mut messages);
        }
        assert_eq!(
            codex.usage,
            [ModelUsage {
                model: "gpt-5.3-codex".to_owned(),
                input: 100,
                cache_read: 200,
                output: 20,
                ..Default::default()
            }]
        );
    }

    #[test]
    fn antigravity_steps_are_read_without_what_it_adds_to_the_prompt() {
        let mut conversation = Conversation::default();
        let mut messages = vec![];
        for line in [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-14T23:55:42Z","content":"<USER_REQUEST>\nPolish the gizmo\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-14T15:55:42-08:00.\n</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection`.\n</USER_SETTINGS_CHANGE>"}"#,
            r#"{"step_index":1,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"API error (attempt 1): Error 503","created_at":"2026-12-14T23:55:57Z"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-14T23:56:00Z","model":"gemini-4-hydrogen-high","input_tokens":9826,"cache_read_tokens":0,"output_tokens":78,"tool_calls":[{"name":"run_command","args":{"CommandLine":"echo hello"}}]}"#,
            r#"{"step_index":3,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-12-14T23:56:01Z","content":{"output":"hello"}}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-14T23:56:02Z","model":"gemini-4-hydrogen-high","input_tokens":"10000","cache_read_tokens":"9000","output_tokens":"5","content":"Polished."}"#,
            // (the same step again: counted once)
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-14T23:56:02Z","model":"gemini-4-hydrogen-high","input_tokens":10000,"cache_read_tokens":9000,"output_tokens":5}"#,
            r#"{"step_index":5,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-12-14T23:57:00Z","content":"and the widget\n<ADDITIONAL_METADATA>\nx\n</ADDITIONAL_METADATA>"}"#,
            "not json",
        ] {
            read_antigravity_line(line, &mut conversation, &mut messages);
        }
        let read: Vec<(&str, &str)> = messages.iter().map(|m| (m.role, m.text.as_str())).collect();
        assert_eq!(
            read,
            [
                ("user", "Polish the gizmo"),
                ("assistant", "Polished."),
                ("user", "and the widget")
            ]
        );
        assert_eq!(
            messages[0].time,
            parse_time(Some("2026-12-14T23:55:42Z")).unwrap()
        );
        assert_eq!(
            conversation.usage,
            [ModelUsage {
                model: "gemini-4-hydrogen-high".to_owned(),
                input: 19826,
                cache_read: 9000,
                output: 83,
                ..Default::default()
            }]
        );
    }

    #[test]
    fn antigravity_conversations_have_their_titles_and_folders() {
        let root = temp_dir("antigravity");
        let home = root.join("antigravity-cli");
        let step = |text: &str| {
            serde_json::json!({"step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
                "created_at": "2026-12-14T08:00:00Z",
                "content": format!("<USER_REQUEST>\n{}\n</USER_REQUEST>", text)})
            .to_string()
                + "\n"
        };
        for (id, file, text) in [
            ("aaa", "transcript_full.jsonl", "Plan the gizmo"),
            ("bbb", "transcript.jsonl", "Name the widget"),
            ("ccc", "transcript_full.jsonl", "Say hi"),
            ("eee", "transcript_full.jsonl", "hello again"),
        ] {
            let logs = home
                .join("brain")
                .join(id)
                .join(".system_generated")
                .join("logs");
            fs::create_dir_all(&logs).unwrap();
            fs::write(logs.join(file), step(text)).unwrap();
        }
        // (a conversation with no transcript)
        fs::create_dir_all(home.join("brain").join("ddd").join("scratch")).unwrap();
        fs::create_dir_all(home.join("cache")).unwrap();
        fs::write(
            home.join("cache").join("conversation_metadata.json"),
            serde_json::json!({"conversations": {
                "aaa": {"summary": {"ID": "aaa", "Title": "Gizmo plan", "Preview": "Plan the gizmo",
                    "WorkspaceURIs": ["file:///C:/Users/me/My%20repos/gizmo"], "Archived": false}},
                "bbb": {"summary": {"ID": "bbb", "Title": "", "WorkspaceURIs": null}}
            }})
            .to_string(),
        )
        .unwrap();
        fs::create_dir_all(home.join("annotations")).unwrap();
        fs::write(
            home.join("annotations").join("bbb.pbtxt"),
            "title:\"Widget \\\"names\\\" \\342\\234\\223\"\n",
        )
        .unwrap();
        fs::write(
            home.join("annotations").join("eee.pbtxt"),
            "title:\"New Conversation\"",
        )
        .unwrap();
        fs::write(
            home.join("cache").join("last_conversations.json"),
            serde_json::json!({"C:\\repos\\widget": "bbb", "C:\\other": "aaa"}).to_string(),
        )
        .unwrap();
        let sources = Sources {
            antigravity: Some(home.clone()),
            ..Default::default()
        };
        let dir = root.join("cache").join(INDEX_DIR);
        index(&dir, &sources).unwrap();
        let conversations: Vec<Conversation> =
            serde_json::from_slice(&fs::read(dir.join(CONVERSATIONS_FILE)).unwrap()).unwrap();
        let find = |id: &str| conversations.iter().find(|c| c.id == id).unwrap();
        assert_eq!(conversations.len(), 4);
        assert!(conversations.iter().all(|c| c.agent == "antigravity"));
        let gizmo = find("aaa");
        assert_eq!(gizmo.title.as_deref(), Some("Gizmo plan"));
        assert_eq!(gizmo.cwd.as_deref(), Some("C:\\Users\\me\\My repos\\gizmo"));
        assert_eq!(gizmo.first_prompt.as_deref(), Some("Plan the gizmo"));
        let widget = find("bbb");
        assert_eq!(widget.title.as_deref(), Some("Widget \"names\" ✓"));
        assert_eq!(widget.cwd.as_deref(), Some("C:\\repos\\widget"));
        assert!(widget.transcript.ends_with("transcript.jsonl"));
        // (no title: the palette shows the first prompt)
        assert_eq!(find("ccc").title, None);
        assert_eq!(find("eee").title, None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn file_uris_are_paths() {
        assert_eq!(
            path_of_file_uri("file:///C:/Users/me").as_deref(),
            Some("C:\\Users\\me")
        );
        assert_eq!(
            path_of_file_uri("file:///home/me/a%20b").as_deref(),
            Some("/home/me/a b")
        );
        assert_eq!(path_of_file_uri("https://example.com"), None);
    }

    #[test]
    fn opencode_messages_are_read_from_either_schema() {
        let mut conversation = Conversation::default();
        let mut messages = vec![];
        for line in [
            r#"{"type":"session","title":"Feedback options","directory":"C:/repos/wallpaper"}"#,
            // the old schema: the text in the parts
            r#"{"type":"message","time":1787763562840,"data":{"role":"user","time":{"created":1787763562840},"model":{"providerID":"opencode","modelID":"big-pickle"}},"parts":[{"type":"text","text":"the feedback options don't work"},{"type":"text","text":"<system-reminder>opened a file</system-reminder>","synthetic":true}]}"#,
            r#"{"type":"message","time":1787763562866,"data":{"role":"assistant","cost":0.25,"tokens":{"total":8710,"input":6762,"output":156,"reasoning":4,"cache":{"write":10,"read":1792}},"modelID":"big-pickle","providerID":"opencode"},"parts":[]}"#,
            // the new schema: the text in the message, or in its parts
            r#"{"type":"user","time":1787763600000,"data":{"text":"and the email one","time":{"created":1787763600000}},"parts":[]}"#,
            r#"{"type":"assistant","time":1787763601000,"data":{"agent":"build","model":{"providerID":"opencode","id":"big-pickle"},"content":[{"type":"reasoning","text":"hmm"},{"type":"tool","name":"read"},{"type":"text","text":"Fixed both."}],"cost":0.5,"tokens":{"input":100,"output":20,"reasoning":0,"cache":{"read":50,"write":0}}},"parts":[]}"#,
            r#"{"type":"assistant","time":1787763602000,"data":{"model":{"id":"mimo-v2.6-flash-free"},"content":[],"cost":0,"tokens":{"input":40,"output":2,"cache":{"read":0,"write":0}}},"parts":[{"type":"text","text":"hi"}]}"#,
            r#"{"type":"synthetic","time":1787763603000,"data":{"text":"<system-reminder>x</system-reminder>"},"parts":[]}"#,
            r#"{"type":"idle","time":1787763604000,"data":{"outcome":"succeeded"},"parts":[]}"#,
        ] {
            read_opencode_line(line, &mut conversation, &mut messages);
        }
        assert_eq!(conversation.title.as_deref(), Some("Feedback options"));
        assert_eq!(conversation.cwd.as_deref(), Some("C:\\repos\\wallpaper"));
        let read: Vec<(&str, u64, &str)> = messages
            .iter()
            .map(|m| (m.role, m.time, m.text.as_str()))
            .collect();
        assert_eq!(
            read,
            [
                ("user", 1787763562, "the feedback options don't work"),
                ("user", 1787763600, "and the email one"),
                ("assistant", 1787763601, "Fixed both."),
                ("assistant", 1787763602, "hi"),
            ]
        );
        assert_eq!(
            conversation.usage,
            [
                ModelUsage {
                    model: "big-pickle".to_owned(),
                    input: 6862,
                    cache_write_5m: 10,
                    cache_read: 1842,
                    output: 180,
                    cost: Some(0.75),
                    ..Default::default()
                },
                ModelUsage {
                    model: "mimo-v2.6-flash-free".to_owned(),
                    input: 40,
                    output: 2,
                    cost: Some(0.0),
                    ..Default::default()
                }
            ]
        );
        // a session OpenCode has not named yet
        let mut untitled = Conversation::default();
        read_opencode_line(
            r#"{"type":"session","title":"New session - 2026-08-24T07:39:30.124Z","directory":"C:/repos"}"#,
            &mut untitled,
            &mut messages,
        );
        assert_eq!(untitled.title, None);
    }

    #[test]
    fn opencode_sessions_are_indexed_from_both_schemas_once() {
        let root = temp_dir("opencode");
        let data = root.join("opencode");
        fs::create_dir_all(&data).unwrap();
        let database = Connection::open(data.join("opencode.db")).unwrap();
        database
            .execute_batch(
                r#"
                CREATE TABLE session (id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
                CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
                CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
                CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, directory TEXT, time_created INTEGER, time_updated INTEGER);
                CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);
                CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
                -- in the old schema only
                INSERT INTO session VALUES ('ses_old', NULL, 'Old gizmo', 'C:/repos/old', 1000, 2000000);
                INSERT INTO message VALUES ('msg_1', 'ses_old', 1000000, 1000000, '{"role":"user"}');
                INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_old', 1000000, 1000000, '{"type":"text","text":"Fix the old gizmo"}');
                INSERT INTO part VALUES ('prt_2', 'msg_1', 'ses_old', 1000000, 1000000, '{"type":"step-start"}');
                -- in both: read from the new one
                INSERT INTO session VALUES ('ses_both', NULL, 'Both widget', 'C:/repos/both', 1000, 3000000);
                INSERT INTO message VALUES ('msg_2', 'ses_both', 3000000, 3000000, '{"role":"user"}');
                INSERT INTO part VALUES ('prt_3', 'msg_2', 'ses_both', 3000000, 3000000, '{"type":"text","text":"Rename the widget"}');
                INSERT INTO session_v2 VALUES ('ses_both', NULL, 'Both widget', 'C:/repos/both', 1000, 3000000);
                INSERT INTO session_message VALUES ('msg_2', 'ses_both', 'user', 0, 3000000, 3000000, '{"text":"Rename the widget"}');
                INSERT INTO session_message VALUES ('msg_3', 'ses_both', 'assistant', 1, 3000001, 3000001, '{"model":{"id":"big-pickle"},"content":[],"cost":0.1,"tokens":{"input":5,"output":1,"cache":{"read":0,"write":0}}}');
                INSERT INTO session_part VALUES ('msg_3', 'ses_both', 0, 'text', 3000001, 3000001, '{"type":"text","text":"Renamed."}');
                -- a subagent's: left out
                INSERT INTO session_v2 VALUES ('ses_child', 'ses_both', 'Find code (@explore subagent)', 'C:/repos/both', 1000, 3000000);
                INSERT INTO session_message VALUES ('msg_4', 'ses_child', 'user', 0, 3000000, 3000000, '{"text":"Find the code"}');
                "#,
            )
            .unwrap();
        drop(database);
        let sources = Sources {
            opencode: Some(data.clone()),
            ..Default::default()
        };
        let dir = root.join("cache").join(INDEX_DIR);
        index(&dir, &sources).unwrap();
        let read = || -> Vec<Conversation> {
            serde_json::from_slice(&fs::read(dir.join(CONVERSATIONS_FILE)).unwrap()).unwrap()
        };
        let conversations = read();
        let found: Vec<(&str, &str, Option<&str>, u64)> = conversations
            .iter()
            .map(|c| {
                (
                    c.agent.as_str(),
                    c.id.as_str(),
                    c.title.as_deref(),
                    c.messages,
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("opencode", "ses_both", Some("Both widget"), 2),
                ("opencode", "ses_old", Some("Old gizmo"), 1),
            ]
        );
        assert_eq!(conversations[0].usage[0].cost, Some(0.1));
        assert_eq!(conversations[1].cwd.as_deref(), Some("C:\\repos\\old"));
        assert_eq!(
            conversations[1].first_prompt.as_deref(),
            Some("Fix the old gizmo")
        );
        // a session that changed is read again, whole
        let database = Connection::open(data.join("opencode.db")).unwrap();
        database
            .execute_batch(
                r#"
                INSERT INTO session_message VALUES ('msg_5', 'ses_both', 'user', 2, 4000000, 4000000, '{"text":"and the gadget"}');
                UPDATE session_v2 SET time_updated = 4000000 WHERE id = 'ses_both';
                "#,
            )
            .unwrap();
        drop(database);
        index(&dir, &sources).unwrap();
        let conversations = read();
        assert_eq!(conversations[0].messages, 3);
        assert_eq!(conversations[0].usage[0].cost, Some(0.1));
        assert_eq!(
            conversations[0].last_prompt.as_deref(),
            Some("and the gadget")
        );
        // a database that cannot be read keeps what was read of it
        fs::write(data.join("opencode.db"), "not a database").unwrap();
        index(&dir, &sources).unwrap();
        assert!(read().iter().all(|c| !c.transcript_gone));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_sentence_with_typos_is_looked_for_only_around_its_words() {
        let filler = "lorem ipsum dolor sit amet. ".repeat(40);
        let text = format!(
            "{}Now building the wasm and the debug binary. {}",
            filler, filler
        );
        let words: Vec<String> = ["buidling", "the", "wasm", "and", "the", "debug", "binray"]
            .iter()
            .map(|w| w.to_string())
            .collect();
        let sentence = "buidling the wasm and the debug binray";
        // (around "wasm" and "debug", which are in it as they are)
        let windows = sentence_windows(&text, sentence, &words, &[]);
        assert_eq!(windows.len(), 1);
        assert!(windows[0].len() < text.len() / 4);
        let best = fzf::align(sentence, windows[0]).unwrap();
        let covered: String = windows[0]
            .chars()
            .skip(best.start)
            .take(best.end - best.start)
            .collect();
        assert!(covered.contains("wasm and the debug"), "{}", covered);
        // none of its words: nowhere to look
        assert!(sentence_windows(&filler, sentence, &words, &[]).is_empty());
    }

    #[test]
    fn close_words_are_a_typo_or_two_apart() {
        assert!(is_close_word("refactor", "refactor"));
        assert!(is_close_word("refcator", "refactor"));
        assert!(is_close_word("refactr", "refactoring"));
        assert!(is_close_word("authentcation", "authentication"));
        assert!(is_close_word("buffr", "buffer"));
        assert!(!is_close_word("buffer", "butter"));
        assert!(!is_close_word("pane", "plan"));
        assert!(!is_close_word("zellij", "tmux"));
    }

    #[test]
    fn folders_match_anywhere_in_the_path_or_from_home() {
        let folders = |list: &[&str]| list.iter().map(|f| folder_key(f)).collect::<Vec<_>>();
        let home = Some("C:\\Users\\me");
        let cwd = Some("C:\\Users\\me\\source\\repos\\zellij");
        assert!(in_folder(cwd, &[], home));
        assert!(in_folder(cwd, &folders(&["repos/zellij"]), home));
        assert!(in_folder(cwd, &folders(&["~/source/"]), home));
        assert!(in_folder(cwd, &folders(&["C:\\Users\\Me\\Source"]), home));
        assert!(!in_folder(cwd, &folders(&["~/work"]), home));
        assert!(!in_folder(None, &folders(&["zellij"]), home));
        assert!(in_folder(cwd, &folders(&["work", "zellij"]), home));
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
