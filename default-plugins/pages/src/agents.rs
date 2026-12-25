//! The Agents page: every conversation with an AI agent on this machine (Claude Code, Codex,
//! Antigravity and OpenCode), the ones running now first, searched by what was said in them. It is apart from the AI tasks,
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
use zellij_utils::ai_agents::AiAgent;

use crate::claude_sessions::{self, Session, SessionState};
use crate::tasks::{self, HostCacheDir};

const INDEX_DIR: &str = "/cache/agent_index";
const CONVERSATIONS_FILE: &str = "/cache/agent_index/conversations.json";
const DENSITY_FILE: &str = "/cache/list_density";
const SEARCH_FILE: &str = "/cache/agent_search";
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
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub transcript_gone: bool,
    #[serde(default)]
    pub usage: Vec<ModelUsage>,
}

/// The tokens a conversation used with a model (as `zellij --agents index` counts them).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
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
    // what they cost in dollars, as the agent counted it (OpenCode does)
    #[serde(default)]
    pub cost: Option<f64>,
}

impl ModelUsage {
    /// As the stats of Claude sessions count tokens (to price them the same way).
    pub fn tokens(&self) -> claude_sessions::ModelTokens {
        claude_sessions::ModelTokens {
            model: self.model.clone(),
            input: self.input,
            cache_write_5m: self.cache_write_5m,
            cache_write_1h: self.cache_write_1h,
            cache_read: self.cache_read,
            output: self.output,
        }
    }
    /// What they cost in dollars: as the agent counted it, else at API prices if the model's
    /// prices are known.
    pub fn cost(&self) -> Option<f64> {
        self.cost.or_else(|| self.tokens().cost())
    }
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
    // the words a fuzzy search matched (besides the words searched for)
    #[serde(default)]
    pub terms: Vec<String>,
    // it has all that was typed, together (else all the words: no conversation has it together)
    #[serde(default)]
    pub whole: bool,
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

pub fn parse_message(line: &str) -> Option<Message> {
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
    Live,
    Search,
}

impl Job {
    fn name(self) -> &'static str {
        match self {
            Job::Live => "live",
            Job::Search => "search",
        }
    }
}

/// Runs a job; a search is for `query` (with `fuzzy`), which `Outcome::Searched` gives back as its
/// `key`.
pub fn start(cache_dir: &HostCacheDir, job: Job, query: &Query, how: &SearchHow) {
    let mut command = vec!["zellij", "--agents", cache_dir.path.as_str(), job.name()];
    if job == Job::Search {
        if how.case_sensitive {
            command.push("--case-sensitive");
        }
        for folder in &query.folders {
            command.extend(["--in", folder.as_str()]);
        }
        match &how.regex {
            Some(pattern) => command.extend(["--regex", pattern.as_str()]),
            None => {
                if how.fuzzy {
                    command.push("--fuzzy");
                }
                for phrase in &query.phrases {
                    command.extend(["--phrase", phrase.as_str()]);
                }
                command.push("--");
                command.extend(query.typed.iter().map(String::as_str));
            },
        }
    }
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), job.name().to_owned());
    context.insert("query".to_owned(), query.key(how));
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

/// Brings the index up to date, moving the Claude transcripts not active for `archive_after`
/// days (unless 0) to the archive first.
pub fn start_index(cache_dir: &HostCacheDir, archive_after: u32) {
    let days = archive_after.to_string();
    let mut command = vec!["zellij", "--agents", cache_dir.path.as_str(), "index"];
    if archive_after > 0 {
        command.extend(["--archive-after", days.as_str()]);
    }
    run(&command, &[(CONTEXT_KEY, "index")]);
}

/// Moves an archived transcript back, to continue the conversation (`Outcome::Restored`).
pub fn start_restore(cache_dir: &HostCacheDir, agent: &str, id: &str) {
    run(
        &[
            "zellij",
            "--agents",
            cache_dir.path.as_str(),
            "restore",
            agent,
            id,
        ],
        &[(CONTEXT_KEY, "restore"), ("agent", agent), ("id", id)],
    );
}

/// Deletes these conversations (`(agent, id)`): their transcripts and what the index has of them
/// (`Outcome::Deleted`).
pub fn start_delete(cache_dir: &HostCacheDir, conversations: &[(String, String)]) {
    let list: String = conversations
        .iter()
        .map(|(agent, id)| format!("{}\t{}\n", agent, id))
        .collect();
    if let Err(e) = fs::write(DELETE_FILE, list) {
        eprintln!("Failed to write {}: {}", DELETE_FILE, e);
        return;
    }
    run(
        &["zellij", "--agents", cache_dir.path.as_str(), "delete"],
        &[(CONTEXT_KEY, "delete")],
    );
}

/// Whether yazi is installed (`Outcome::Yazi`): to open folders with it.
pub fn probe_yazi() {
    run(&["yazi", "--version"], &[(CONTEXT_KEY, "yazi")]);
}

fn run(command: &[&str], context: &[(&str, &str)]) {
    run_command_with_env_variables_and_cwd(
        command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    );
}

const DELETE_FILE: &str = "/cache/agent_delete";

#[derive(Debug)]
pub enum Outcome {
    Indexed(Result<(), String>),
    Live(Vec<LiveProcess>),
    Searched(String, Result<Vec<SearchResult>, String>),
    // (agent, id)
    Restored(String, String, Result<(), String>),
    // how many
    Deleted(Result<usize, String>),
    Yazi(bool),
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
        "restore" => Outcome::Restored(
            context.get("agent").cloned().unwrap_or_default(),
            context.get("id").cloned().unwrap_or_default(),
            if ok { Ok(()) } else { Err(error()) },
        ),
        "delete" => Outcome::Deleted(if ok {
            Ok(String::from_utf8_lossy(stdout).trim().parse().unwrap_or(0))
        } else {
            Err(error())
        }),
        "yazi" => Outcome::Yazi(ok),
        _ => return None,
    })
}

// What is searched

/// How the page searches: what was said in the conversations or only their titles, and whether
/// close words match too. Kept in `/cache/agent_search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SearchSettings {
    pub titles_only: bool,
    // (on unless turned off)
    pub fuzzy: bool,
    // what is typed is a regular expression
    pub regex: bool,
    pub case: crate::text_search::Case,
    // what the rows show besides the title (kept with these)
    pub columns: Columns,
    // the Claude transcripts not active for so many days are moved to the archive (0: never)
    pub archive_after: u32,
    // the words typed are split, each searched for anywhere (off: together, as a phrase)
    pub split_words: bool,
}

/// The choices of how old a transcript is moved to the archive, in days (0: never).
pub const ARCHIVE_AFTER: [u32; 4] = [0, 7, 14, 28];

/// What the rows of the page show besides the title and the state: the agent, the folder, when
/// the conversation was created and how long ago it was last active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    pub agent: bool,
    pub folder: bool,
    pub created: bool,
    pub updated: bool,
}

impl Default for Columns {
    fn default() -> Self {
        Columns {
            agent: true,
            folder: true,
            created: false,
            updated: true,
        }
    }
}

impl Columns {
    pub const NAMES: [&'static str; 4] = ["Agent", "Folder", "Created", "Updated"];
    pub fn get(&self, index: usize) -> bool {
        match index {
            0 => self.agent,
            1 => self.folder,
            2 => self.created,
            _ => self.updated,
        }
    }
    pub fn toggle(&mut self, index: usize) {
        match index {
            0 => self.agent = !self.agent,
            1 => self.folder = !self.folder,
            2 => self.created = !self.created,
            _ => self.updated = !self.updated,
        }
    }
}

impl SearchSettings {
    pub fn load() -> Self {
        let text = std::fs::read_to_string(SEARCH_FILE).unwrap_or_default();
        let columns = text
            .split_whitespace()
            .find_map(|w| w.strip_prefix("columns="))
            .map(|names| {
                let has = |name: &str| names.split(',').any(|n| n == name);
                Columns {
                    agent: has("agent"),
                    folder: has("folder"),
                    created: has("created"),
                    updated: has("updated"),
                }
            })
            .unwrap_or_default();
        SearchSettings {
            titles_only: text.split_whitespace().any(|w| w == "titles"),
            fuzzy: !text.split_whitespace().any(|w| w == "nofuzzy"),
            regex: text.split_whitespace().any(|w| w == "regex"),
            case: match text
                .split_whitespace()
                .find_map(|w| w.strip_prefix("case="))
            {
                Some("match") => crate::text_search::Case::Sensitive,
                Some("ignore") => crate::text_search::Case::Insensitive,
                _ => crate::text_search::Case::Smart,
            },
            columns,
            archive_after: text
                .split_whitespace()
                .find_map(|w| w.strip_prefix("archive="))
                .and_then(|days| days.parse().ok())
                .unwrap_or(0),
            split_words: text.split_whitespace().any(|w| w == "split"),
        }
        .applied()
    }
    /// Makes every search follow `split_words` (see `text_search::words_apart`).
    pub fn applied(self) -> Self {
        crate::text_search::set_words_apart(self.split_words);
        self
    }
    pub fn save(self) {
        let mut words = vec![if self.titles_only { "titles" } else { "text" }.to_owned()];
        words.push(if self.fuzzy { "fuzzy" } else { "nofuzzy" }.to_owned());
        if self.regex {
            words.push("regex".to_owned());
        }
        match self.case {
            crate::text_search::Case::Sensitive => words.push("case=match".to_owned()),
            crate::text_search::Case::Insensitive => words.push("case=ignore".to_owned()),
            crate::text_search::Case::Smart => {},
        }
        let columns: Vec<String> = Columns::NAMES
            .iter()
            .enumerate()
            .filter(|(i, _)| self.columns.get(*i))
            .map(|(_, name)| name.to_lowercase())
            .collect();
        words.push(format!("columns={}", columns.join(",")));
        if self.archive_after > 0 {
            words.push(format!("archive={}", self.archive_after));
        }
        if self.split_words {
            words.push("split".to_owned());
        }
        self.applied();
        let _ = std::fs::write(SEARCH_FILE, words.join(" "));
    }
    /// What the header says about it: "full text · fuzzy · smart case", "titles · regex · …".
    pub fn label(self) -> String {
        format!(
            "{} · {}",
            if self.titles_only {
                "titles"
            } else {
                "full text"
            },
            self.text_options().label()
        )
    }
    /// How text is matched (as a search in a conversation does it).
    pub fn text_options(self) -> crate::text_search::Options {
        crate::text_search::Options {
            fuzzy: self.fuzzy,
            regex: self.regex,
            case: self.case,
        }
    }
    /// Whether a search for `typed` matches case: always, never, or (smart) if it has a capital.
    pub fn case_sensitive(self, typed: &str) -> bool {
        match self.case {
            crate::text_search::Case::Sensitive => true,
            crate::text_search::Case::Insensitive => false,
            crate::text_search::Case::Smart => {
                without_folders(typed).chars().any(char::is_uppercase)
            },
        }
    }
}

/// How a search of what was said is done: fuzzy, matching case, or with a regular expression
/// (what was typed but the folders).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchHow {
    pub fuzzy: bool,
    pub case_sensitive: bool,
    pub regex: Option<String>,
}

impl SearchHow {
    pub fn new(settings: SearchSettings, input: &str) -> SearchHow {
        SearchHow {
            fuzzy: settings.fuzzy,
            case_sensitive: settings.case_sensitive(input),
            regex: settings.regex.then(|| without_folders(input)),
        }
    }
}

/// What was typed: the words to search for, the text in quotes that must be there as it is, and
/// the folders (`in:<path>`) the conversations must be in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    // lowercase, without the punctuation around them (see `words_of`); those in quotes too
    pub words: Vec<String>,
    // as typed (eg. `~/source/repos`, `zellij`)
    pub folders: Vec<String>,
    // what was typed in quotes
    pub phrases: Vec<String>,
    // the rest, as typed (the search puts the conversations that have all of it first)
    pub typed: Vec<String>,
    // all that was typed (eg. for a regular expression)
    pub input: String,
}

pub const FOLDER_PREFIX: &str = "in:";

impl Query {
    /// Reads `in:<path>` (`in:"<path with spaces>"`) as a folder, `"<text>"` as a phrase, the
    /// rest as words.
    pub fn parse(input: &str) -> Query {
        let mut query = Query {
            input: input.to_owned(),
            ..Query::default()
        };
        let mut rest = input.trim_start();
        while !rest.is_empty() {
            if let Some(quoted) = rest.strip_prefix('"') {
                let (phrase, after) = match quoted.find('"') {
                    Some(end) => (&quoted[..end], &quoted[end + 1..]),
                    // (still being typed)
                    None => (quoted, ""),
                };
                if !phrase_key(phrase).is_empty() {
                    query.words.extend(words_of(phrase));
                    query.phrases.push(phrase.trim().to_owned());
                }
                rest = after.trim_start();
                continue;
            }
            let (token, after) = if let Some(path) = rest.strip_prefix("in:\"") {
                match path.find('"') {
                    Some(end) => (&rest[..end + 5], &path[end + 1..]),
                    None => (rest, ""),
                }
            } else {
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                (&rest[..end], &rest[end..])
            };
            match token.strip_prefix(FOLDER_PREFIX) {
                Some(folder) => {
                    let folder = folder.trim_matches('"').trim();
                    if !folder.is_empty() {
                        query.folders.push(folder.to_owned());
                    }
                },
                None => {
                    let words = words_of(token);
                    if !words.is_empty() {
                        query.words.extend(words);
                        query.typed.push(token.to_owned());
                    }
                },
            }
            rest = after.trim_start();
        }
        // (the words searched for together: what was typed, but the folders, is a phrase too)
        if !crate::text_search::words_apart() && query.typed.len() > 1 {
            query.phrases.push(query.typed.join(" "));
        }
        query
    }
    /// The words typed (not in quotes) together, as `phrase_key` gives it, if there are several.
    pub fn sentence(&self) -> Option<String> {
        let sentence = phrase_key(&self.typed.join(" "));
        (sentence.split(' ').count() > 1).then_some(sentence)
    }
    pub fn is_empty(&self) -> bool {
        self.words.is_empty() && self.folders.is_empty()
    }
    /// Says which search this is (to tell whether a result is still the one wanted).
    pub fn key(&self, how: &SearchHow) -> String {
        format!(
            "{:?}|{}|{}|{}",
            how,
            self.folders.join("\u{1f}"),
            self.phrases.join("\u{1f}"),
            self.typed.join(" ")
        )
    }
}

/// What was typed without the folders in it (`in:<path>`): eg. a regular expression.
pub fn without_folders(input: &str) -> String {
    let mut rest = input.trim_start();
    let mut kept = vec![];
    while !rest.is_empty() {
        let (token, after) = if let Some(path) = rest.strip_prefix("in:\"") {
            match path.find('"') {
                Some(end) => (&rest[..end + 5], &path[end + 1..]),
                None => (rest, ""),
            }
        } else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if !token.starts_with(FOLDER_PREFIX) {
            kept.push(token);
        }
        rest = after.trim_start();
    }
    kept.join(" ")
}

/// The words to look for in text: lowercase, without the punctuation around them (`word,` is
/// `word`; `it's`, `c++`, `--resume` stay as they are). As `zellij --agents search` reads them.
pub fn words_of(text: &str) -> Vec<String> {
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

/// Text as phrases are compared: its words (`words_of`) with a space between them.
pub fn phrase_key(text: &str) -> String {
    words_of(text).join(" ")
}

/// A path as folders are compared: lowercase, with `/` between its parts and none at the end.
fn folder_key(path: &str) -> String {
    let path = path.trim().replace('\\', "/").to_lowercase();
    path.trim_end_matches('/').to_owned()
}

/// Whether a conversation's folder is one of `folders`: its path has one of them in it, as it is
/// or written from `~` (as `zellij --agents search --in` matches them too).
pub fn in_folders(cwd: Option<&str>, folders: &[String]) -> bool {
    if folders.is_empty() {
        return true;
    }
    let Some(cwd) = cwd else {
        return false;
    };
    let path = folder_key(cwd);
    let from_home = folder_key(&home_as_tilde(cwd));
    folders
        .iter()
        .map(|f| folder_key(f))
        .any(|folder| path.contains(folder.as_str()) || from_home.contains(folder.as_str()))
}

/// The shortest a word is for fuzzy matching (in titles; `zellij --agents search` has its own).
const FUZZY_MIN_CHARS: usize = 2;

/// Where the words of a search are in a title (character indices, to highlight) and how well it
/// matches, if it has them all: as they are, or (fuzzy) their letters in order, best close
/// together and at the start of words.
pub fn title_match(title: &str, words: &[String], fuzzy: bool) -> Option<(i64, Vec<usize>)> {
    let chars: Vec<char> = title.to_lowercase().chars().collect();
    // (lowercasing can change the number of characters: then positions are not shown)
    let same_length = chars.len() == title.chars().count();
    let mut score = 0;
    let mut positions = vec![];
    for word in words {
        let word: Vec<char> = word.chars().collect();
        let exact = find_chars(&chars, &word).map(|at| {
            let start_bonus = if at == 0 || !chars[at - 1].is_alphanumeric() {
                20
            } else {
                0
            };
            (100 + start_bonus, (at..at + word.len()).collect::<Vec<_>>())
        });
        let found = match exact {
            Some(found) => Some(found),
            None if fuzzy && word.len() >= FUZZY_MIN_CHARS => subsequence(&chars, &word),
            None => None,
        };
        let (word_score, word_positions) = found?;
        score += word_score;
        positions.extend(word_positions);
    }
    if !same_length {
        positions.clear();
    }
    positions.sort_unstable();
    positions.dedup();
    Some((score, positions))
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&at| haystack[at..at + needle.len()] == *needle)
}

/// The best place for the letters of `word` in order in `text`: from each place its first letter
/// is, taking each next letter as soon as it comes. Letters next to each other and at the start
/// of words score; gaps cost.
fn subsequence(text: &[char], word: &[char]) -> Option<(i64, Vec<usize>)> {
    let mut best: Option<(i64, Vec<usize>)> = None;
    for start in (0..text.len()).filter(|&i| text[i] == word[0]) {
        let mut positions = vec![start];
        let mut at = start + 1;
        for letter in &word[1..] {
            match text[at..].iter().position(|c| c == letter) {
                Some(offset) => {
                    positions.push(at + offset);
                    at += offset + 1;
                },
                None => break,
            }
        }
        if positions.len() < word.len() {
            break;
        }
        let mut score = 0i64;
        for (n, &p) in positions.iter().enumerate() {
            if p == 0 || !text[p - 1].is_alphanumeric() {
                score += 8;
            }
            if n > 0 {
                let gap = (p - positions[n - 1] - 1) as i64;
                score += if gap == 0 { 6 } else { -gap.min(10) };
            }
        }
        if best.as_ref().map_or(true, |(b, _)| score > *b) {
            best = Some((score, positions));
        }
    }
    best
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
#[derive(Debug, Clone, Default, PartialEq)]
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
    // the messages that match the search, and the words a fuzzy search matched in them
    pub hits: Vec<Hit>,
    pub terms: Vec<String>,
    // it is in the index (so it can be shown)
    pub indexed: bool,
    // the hooks of Claude sessions told where it runs (else that is not known)
    pub tracked: bool,
    // a search found all that was typed in it, together
    pub whole: bool,
    // its transcript, and whether it is gone (then it cannot be continued)
    pub transcript: Option<String>,
    pub transcript_gone: bool,
    pub usage: Vec<ModelUsage>,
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
    /// What the entry is, on one line: the agent, where it runs, how many messages, when it was
    /// created and its folder - those of `columns` (`created` is the date).
    pub fn summary(
        &self,
        current_session: Option<&str>,
        columns: &Columns,
        created: &str,
    ) -> String {
        let mut parts = vec![];
        if columns.agent {
            parts.push(self.agent.clone());
        }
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
        if columns.created && !created.is_empty() {
            parts.push(format!("created {}", created));
        }
        if self.transcript_gone {
            parts.push("transcript deleted".to_owned());
        }
        if columns.folder {
            if let Some(cwd) = &self.cwd {
                parts.push(home_as_tilde(cwd));
            }
        }
        parts.join(" · ")
    }
    /// The values of the columns a compact row shows (but the last activity, on the right):
    /// the agent, the folder's name, the date it was created.
    pub fn column_values(&self, columns: &Columns, created: &str) -> Vec<String> {
        let mut values = vec![];
        if columns.agent {
            values.push(self.agent.clone());
        }
        if columns.folder {
            values.push(
                self.cwd
                    .as_deref()
                    .and_then(folder_name)
                    .unwrap_or("")
                    .to_owned(),
            );
        }
        if columns.created {
            values.push(created.to_owned());
        }
        values
    }
    /// Whether its transcript was moved to the archive (it is moved back to continue it).
    pub fn archived(&self) -> bool {
        self.transcript
            .as_deref()
            .map_or(false, |t| t.contains("agent_archive"))
    }
    /// The folder its transcript is in (a path of the host).
    pub fn transcript_folder(&self) -> Option<String> {
        let transcript = self.transcript.as_deref()?;
        let at = transcript.rfind(['/', '\\'])?;
        Some(transcript[..at].to_owned())
    }
    /// The tokens it used, as the stats of Claude sessions count them (to price them).
    pub fn stats(&self) -> claude_sessions::SessionStats {
        claude_sessions::SessionStats {
            models: self.usage.iter().map(ModelUsage::tokens).collect(),
            ..Default::default()
        }
    }
    /// What it cost in dollars (see `ModelUsage::cost`), and whether that is all of it (the
    /// prices of some models may not be known).
    pub fn cost(&self) -> (f64, bool) {
        let costs: Vec<Option<f64>> = self
            .usage
            .iter()
            .filter(|u| u.tokens().total_input() + u.output > 0 || u.cost.is_some())
            .map(ModelUsage::cost)
            .collect();
        (
            costs.iter().flatten().sum(),
            costs.iter().all(Option::is_some),
        )
    }
    /// Whether the agent counted what it cost (else it is estimated from API prices).
    pub fn cost_is_counted(&self) -> bool {
        !self.usage.is_empty() && self.usage.iter().all(|u| u.cost.is_some())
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

/// Which conversations the page shows, and in which order (the filter view, <Tab>, sets these).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Filters {
    pub live_only: bool,
    // the agent's name (see `AiAgent::name`)
    pub agent: Option<String>,
    pub folder: FolderFilter,
    pub sort: Sort,
}

/// The folder the conversations ran in (or one under it).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FolderFilter {
    #[default]
    All,
    // the working directory of the focused pane
    Current,
    // a conversation's folder (<Alt w>)
    Path(String),
    // typed in the filter view: folders whose path has this (as `in:` does)
    Typed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    // the ones that run first, then the latest (the best match first, while searching)
    #[default]
    Default,
    Updated,
    Created,
}

impl Sort {
    pub const ALL: [Sort; 3] = [Sort::Default, Sort::Updated, Sort::Created];
    pub fn label(self) -> &'static str {
        match self {
            Sort::Default => "Live first",
            Sort::Updated => "Last updated",
            Sort::Created => "Created",
        }
    }
}

impl Filters {
    /// The folder conversations must be in, if any (`current`: that of the focused pane).
    pub fn folder_path<'a>(&'a self, current: Option<&'a str>) -> Option<&'a str> {
        match &self.folder {
            FolderFilter::All => None,
            FolderFilter::Current => current,
            FolderFilter::Path(path) => Some(path),
            FolderFilter::Typed(_) => None,
        }
    }
    pub fn keeps(&self, entry: &Entry, current: Option<&str>) -> bool {
        let in_folder = match &self.folder {
            FolderFilter::Typed(text) if text.trim().is_empty() => true,
            FolderFilter::Typed(text) => {
                in_folders(entry.cwd.as_deref(), &[text.trim().to_owned()])
            },
            _ => self
                .folder_path(current)
                .map_or(true, |folder| under_folder(entry.cwd.as_deref(), folder)),
        };
        (!self.live_only || entry.live.is_some())
            && self
                .agent
                .as_ref()
                .map_or(true, |agent| &entry.agent == agent)
            && in_folder
    }
    /// Puts entries (as listed: the ones that run first, or the best match first) in its order.
    pub fn sort(&self, entries: &mut [Entry]) {
        match self.sort {
            Sort::Default => {},
            Sort::Updated => entries.sort_by_key(|e| std::cmp::Reverse(e.updated)),
            Sort::Created => entries.sort_by_key(|e| std::cmp::Reverse(e.started)),
        }
    }
    /// What the filters that are on say, for the page's header: "Claude", "live",
    /// "~/source/repos/zellij", "by creation".
    pub fn labels(&self, current: Option<&str>) -> Vec<String> {
        let mut labels = vec![];
        if let Some(agent) = &self.agent {
            labels.push(agent_label(agent).to_owned());
        }
        if self.live_only {
            labels.push("live".to_owned());
        }
        match &self.folder {
            FolderFilter::All => {},
            FolderFilter::Current => labels.push(format!(
                "here ({})",
                current.and_then(folder_name).unwrap_or("?")
            )),
            FolderFilter::Path(path) => labels.push(home_as_tilde(path)),
            FolderFilter::Typed(text) if text.trim().is_empty() => {},
            FolderFilter::Typed(text) => labels.push(format!("in: {}", text.trim())),
        }
        match self.sort {
            Sort::Default => {},
            Sort::Updated => labels.push("by last update".to_owned()),
            Sort::Created => labels.push("by creation".to_owned()),
        }
        labels
    }
}

/// Whether `cwd` is `folder` or under it (`~` is the home folder; case and slashes aside).
pub fn under_folder(cwd: Option<&str>, folder: &str) -> bool {
    let Some(cwd) = cwd else {
        return false;
    };
    let folder = folder_key(folder);
    [folder_key(cwd), folder_key(&home_as_tilde(cwd))]
        .iter()
        .any(|path| *path == folder || path.starts_with(&format!("{}/", folder)))
}

/// The rows of the filter view, a setting each (changed with <←→>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterRow {
    SearchIn,
    Fuzzy,
    // the words typed split, each searched for anywhere (off: together, as a phrase)
    Words,
    Sort,
    Agent,
    Show,
    // all folders, the current one, or one typed (or a conversation's, from <Alt w>)
    Folder,
    // what the rows show (each on or off)
    Columns,
    // when Claude transcripts are moved to the archive (Claude Code deletes them after 30 days)
    Archive,
}

pub const FILTER_ROWS: [FilterRow; 9] = [
    FilterRow::SearchIn,
    FilterRow::Fuzzy,
    FilterRow::Words,
    FilterRow::Sort,
    FilterRow::Agent,
    FilterRow::Show,
    FilterRow::Folder,
    FilterRow::Columns,
    FilterRow::Archive,
];

/// The agents there are conversations with, and how many.
pub fn agent_counts(entries: &[Entry]) -> Vec<(String, usize)> {
    let mut agents: Vec<&str> = entries.iter().map(|e| e.agent.as_str()).collect();
    agents.sort();
    agents.dedup();
    agents
        .into_iter()
        .map(|agent| {
            let count = entries.iter().filter(|e| e.agent == agent).count();
            (agent.to_owned(), count)
        })
        .collect()
}

pub fn agent_label(agent: &str) -> &str {
    AiAgent::from_name(agent).map_or(agent, |agent| agent.label())
}

/// Whether deleting a conversation of this agent deletes it (Antigravity and OpenCode keep more
/// of it than the transcript the index reads).
pub fn can_delete(agent: &str) -> bool {
    matches!(
        AiAgent::from_name(agent),
        Some(AiAgent::Claude | AiAgent::Codex)
    )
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
            terms: vec![],
            indexed: true,
            tracked: false,
            transcript: Some(c.transcript.clone()).filter(|t| !t.is_empty()),
            transcript_gone: c.transcript_gone,
            whole: false,
            usage: c.usage.clone(),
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
                    terms: vec![],
                    indexed: false,
                    tracked: false,
                    transcript: None,
                    transcript_gone: false,
                    whole: false,
                    usage: vec![],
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
                    terms: vec![],
                    indexed: false,
                    tracked: false,
                    transcript: None,
                    transcript_gone: false,
                    whole: false,
                    usage: vec![],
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
            entry.terms = r.terms.clone();
            entry.whole = r.whole;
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
/// same history) if it runs now, so that two agents do not write to one conversation - not at
/// all if it runs and the agent cannot fork (Antigravity, OpenCode).
pub fn resume_command(entry: &Entry) -> Option<(String, Vec<String>)> {
    if entry.transcript_gone && entry.live.is_none() {
        return None;
    }
    let agent = AiAgent::from_name(&entry.agent)?;
    let id = entry.id.clone();
    let args = match agent {
        AiAgent::Claude => {
            let mut args = vec!["--resume".to_owned(), id];
            if entry.live.is_some() {
                args.push("--fork-session".to_owned());
            }
            return Some((tasks::DEFAULT_AGENT.to_owned(), args));
        },
        AiAgent::Codex => vec!["resume".to_owned(), id],
        _ if entry.live.is_some() => return None,
        AiAgent::Antigravity => vec!["--conversation".to_owned(), id],
        AiAgent::OpenCode => vec!["--session".to_owned(), id],
    };
    Some((agent.program().to_owned(), args))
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

/// What to highlight in an entry found by a search: all that was typed, together, if the search
/// found it so, else its words (and those a fuzzy search found).
pub fn highlight_words(query: &Query, entry: &Entry) -> Vec<String> {
    match query.sentence().filter(|_| entry.whole) {
        // (and what a fuzzy search found of it, with typos: the terms with spaces)
        Some(sentence) => std::iter::once(sentence)
            .chain(query.phrases.iter().cloned())
            .chain(entry.terms.iter().filter(|t| t.contains(' ')).cloned())
            .collect(),
        None => query
            .words
            .iter()
            .chain(entry.terms.iter())
            .cloned()
            .collect(),
    }
}

/// Where the words are in a line (byte ranges, for highlighting), each at the start of a word
/// ("build" in "builds", not in "rebuilds"), if lowercasing it keeps its length (else none are).
/// A "word" with spaces is a phrase (as `phrase_key` gives it): its words one after the other,
/// punctuation and spaces between them aside.
pub fn word_ranges(line: &str, words: &[String]) -> Vec<std::ops::Range<usize>> {
    let lower = line.to_lowercase();
    if lower.len() != line.len() {
        return vec![];
    }
    let mut ranges = vec![];
    for word in words.iter().filter(|w| !w.is_empty()) {
        if word.contains(' ') {
            ranges.extend(phrase_ranges(&lower, word));
            continue;
        }
        let mut from = 0;
        while let Some(at) = lower[from..].find(word.as_str()) {
            let start = from + at;
            let at_word_start = lower[..start]
                .chars()
                .next_back()
                .map_or(true, |c| !c.is_alphanumeric());
            if at_word_start {
                ranges.push(start..start + word.len());
            }
            from = start + word.len();
        }
    }
    ranges
}

/// Where a phrase (lowercase words, a space between each) is in a lowercase line: its words, one
/// after the other, as whole words (punctuation around them aside).
fn phrase_ranges(lower: &str, phrase: &str) -> Vec<std::ops::Range<usize>> {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    // the words of the line, without the punctuation around them, and where they are
    let mut tokens: Vec<(&str, std::ops::Range<usize>)> = vec![];
    let mut start = None;
    for (at, c) in lower
        .char_indices()
        .chain(std::iter::once((lower.len(), ' ')))
    {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                let token = &lower[from..at];
                let trimmed = token.trim_matches(is_edge_punctuation);
                if !trimmed.is_empty() {
                    let offset = from + token.find(trimmed).unwrap_or(0);
                    tokens.push((trimmed, offset..offset + trimmed.len()));
                }
                start = None;
            },
            _ => {},
        }
    }
    let mut ranges = vec![];
    let mut i = 0;
    while i + wanted.len() <= tokens.len() {
        if tokens[i..i + wanted.len()]
            .iter()
            .zip(&wanted)
            .enumerate()
            // (the last word may be the start of one, still being typed)
            .all(|(n, ((token, _), word))| {
                token == word || (n + 1 == wanted.len() && token.starts_with(word))
            })
        {
            ranges.push(tokens[i].1.start..tokens[i + wanted.len() - 1].1.end);
            i += wanted.len();
        } else {
            i += 1;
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
    fn each_agent_continues_its_conversations_and_forks_only_where_it_can() {
        let entry = |agent: &str, live: bool| Entry {
            agent: agent.to_owned(),
            id: "x1".to_owned(),
            live: live.then_some((LiveState::Idle, None)),
            ..Default::default()
        };
        let command = |agent: &str, live: bool| resume_command(&entry(agent, live));
        let args = |args: &[&str]| args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            command("claude", true),
            Some((
                "claude".to_owned(),
                args(&["--resume", "x1", "--fork-session"])
            ))
        );
        assert_eq!(
            command("codex", false),
            Some(("codex".to_owned(), args(&["resume", "x1"])))
        );
        assert_eq!(
            command("antigravity", false),
            Some(("agy".to_owned(), args(&["--conversation", "x1"])))
        );
        assert_eq!(
            command("opencode", false),
            Some(("opencode".to_owned(), args(&["--session", "x1"])))
        );
        // (they cannot fork: one that runs is not continued twice)
        assert_eq!(command("antigravity", true), None);
        assert_eq!(command("opencode", true), None);
        assert_eq!(command("someone", false), None);
        assert_eq!(agent_label("antigravity"), "Antigravity");
        assert_eq!(agent_label("opencode"), "OpenCode");
        assert_eq!(agent_label("someone"), "someone");
        assert!(can_delete("claude") && can_delete("codex"));
        assert!(!can_delete("antigravity") && !can_delete("opencode"));
    }

    #[test]
    fn the_cost_an_agent_counted_is_used_over_api_prices() {
        let usage = |model: &str, cost: Option<f64>| ModelUsage {
            model: model.to_owned(),
            input: 1_000_000,
            cost,
            ..Default::default()
        };
        let opencode = Entry {
            usage: vec![
                usage("big-pickle", Some(0.5)),
                usage("mimo-free", Some(0.0)),
            ],
            ..Default::default()
        };
        assert_eq!(opencode.cost(), (0.5, true));
        assert!(opencode.cost_is_counted());
        let claude = Entry {
            usage: vec![usage("claude-opus-5-5", None), usage("gemini-4", None)],
            ..Default::default()
        };
        assert_eq!(claude.cost(), (4.0, false));
        assert!(!claude.cost_is_counted());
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
        assert_eq!(
            agent_counts(&entries),
            [("claude".to_owned(), 3), ("codex".to_owned(), 1)]
        );
        let results = vec![SearchResult {
            agent: "claude".to_owned(),
            id: "old".to_owned(),
            matches: 1,
            hits: vec![],
            terms: vec![],
            whole: false,
        }];
        let found = search_entries(&entries, &results);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "old");
    }

    #[test]
    fn archived_transcripts_and_their_folders() {
        let entry = |transcript: &str| Entry {
            transcript: Some(transcript.to_owned()),
            ..Default::default()
        };
        let archived = entry(
            r"C:\Users\me\AppData\Local\Zellij\cache\zellij_command-palette\plugin_cache\agent_archive\claude\projects\C--repo\abc.jsonl",
        );
        assert!(archived.archived());
        assert!(archived
            .transcript_folder()
            .unwrap()
            .ends_with(r"agent_archive\claude\projects\C--repo"));
        let here = entry("/home/me/.claude/projects/-repo/abc.jsonl");
        assert!(!here.archived());
        assert_eq!(
            here.transcript_folder().as_deref(),
            Some("/home/me/.claude/projects/-repo")
        );
    }

    #[test]
    fn folders_are_typed_with_in_and_the_rest_is_words() {
        let query = Query::parse("  Bridge in:repos/zellij  stop in:\"~/My Docs\" ");
        assert_eq!(query.words, ["bridge", "stop"]);
        assert_eq!(query.folders, ["repos/zellij", "~/My Docs"]);
        let fuzzy = SearchHow {
            fuzzy: true,
            ..SearchHow::default()
        };
        assert_ne!(query.key(&SearchHow::default()), query.key(&fuzzy));
        assert_eq!(without_folders("a in:\"x y\" b in:z"), "a b");
        assert!(Query::parse("in:").is_empty());

        let cwd = Some("C:\\Users\\me\\source\\repos\\zellij");
        assert!(in_folders(cwd, &[]));
        assert!(in_folders(cwd, &["Repos/Zellij/".to_owned()]));
        assert!(in_folders(cwd, &["~/source".to_owned()]));
        assert!(!in_folders(cwd, &["~/work".to_owned()]));
        assert!(!in_folders(None, &["zellij".to_owned()]));
    }

    #[test]
    fn filters_keep_an_agent_a_folder_and_what_runs_and_sort() {
        let entry =
            |id: &str, agent: &str, cwd: &str, started: u64, updated: u64, live: bool| Entry {
                agent: agent.to_owned(),
                id: id.to_owned(),
                title: id.to_owned(),
                cwd: Some(cwd.to_owned()),
                started,
                updated,
                messages: 1,
                last_prompt: None,
                live: live.then_some((LiveState::Idle, None)),
                zellij_session: None,
                pane: None,
                hits: vec![],
                terms: vec![],
                indexed: true,
                tracked: false,
                transcript: None,
                transcript_gone: false,
                whole: false,
                usage: vec![],
            };
        let entries = vec![
            entry("a", "claude", "C:\\Users\\me\\repos\\zellij", 1, 50, true),
            entry(
                "b",
                "codex",
                "C:\\Users\\me\\repos\\zellij\\remote",
                3,
                40,
                false,
            ),
            entry("c", "claude", "C:\\Users\\me\\repos\\fm", 2, 60, false),
        ];
        let kept = |filters: &Filters, current: Option<&str>| -> Vec<String> {
            let mut kept: Vec<Entry> = entries
                .iter()
                .filter(|e| filters.keeps(e, current))
                .cloned()
                .collect();
            filters.sort(&mut kept);
            kept.into_iter().map(|e| e.id).collect()
        };
        assert_eq!(kept(&Filters::default(), None), ["a", "b", "c"]);
        let claude = Filters {
            agent: Some("claude".to_owned()),
            ..Default::default()
        };
        assert_eq!(kept(&claude, None), ["a", "c"]);
        // a folder keeps the ones under it too, written from ~ or not
        let zellij = Filters {
            folder: FolderFilter::Path("~/repos/zellij".to_owned()),
            ..Default::default()
        };
        assert_eq!(kept(&zellij, None), ["a", "b"]);
        let here = Filters {
            folder: FolderFilter::Current,
            live_only: true,
            ..Default::default()
        };
        assert_eq!(kept(&here, Some("c:/users/me/repos/zellij")), ["a"]);
        assert_eq!(kept(&here, None), ["a"]);
        let created = Filters {
            sort: Sort::Created,
            ..Default::default()
        };
        assert_eq!(kept(&created, None), ["b", "c", "a"]);
        let updated = Filters {
            sort: Sort::Updated,
            ..Default::default()
        };
        assert_eq!(kept(&updated, None), ["c", "a", "b"]);
        assert_eq!(
            Filters {
                sort: Sort::Created,
                ..claude.clone()
            }
            .labels(None),
            ["Claude", "by creation"]
        );
        // a folder typed: those whose path has it
        let typed = Filters {
            folder: FolderFilter::Typed("Zellij ".to_owned()),
            ..Default::default()
        };
        assert_eq!(kept(&typed, None), ["a", "b"]);
        assert_eq!(typed.labels(None), ["in: Zellij"]);
        let nothing_typed = Filters {
            folder: FolderFilter::Typed(String::new()),
            ..Default::default()
        };
        assert_eq!(kept(&nothing_typed, None), ["a", "b", "c"]);
    }

    #[test]
    fn quotes_are_phrases_and_punctuation_is_not_part_of_words() {
        crate::text_search::set_words_apart(true);
        let query = Query::parse(r#"Why, "the Bridge  stops" in:zellij (again)"#);
        assert_eq!(query.words, ["why", "the", "bridge", "stops", "again"]);
        assert_eq!(query.phrases, ["the Bridge  stops"]);
        assert_eq!(query.typed, ["Why,", "(again)"]);
        assert_eq!(query.folders, ["zellij"]);
        assert_eq!(query.sentence().as_deref(), Some("why again"));
        assert_eq!(phrase_key("The bridge,\n stops."), "the bridge stops");
        // a quote still being typed
        assert_eq!(Query::parse("\"half typ").phrases, ["half typ"]);
        assert_eq!(Query::parse("one").sentence(), None);
        assert!(Query::parse(", ; \"\"").words.is_empty());
    }

    #[test]
    fn titles_match_by_their_words_or_fuzzily_by_their_letters() {
        let words = |text: &str| Query::parse(text).words;
        let title = "Fix the Zellij Remote bridge";
        let (_, positions) = title_match(title, &words("bridge zel"), false).unwrap();
        assert_eq!(positions, [8, 9, 10, 22, 23, 24, 25, 26, 27]);
        assert!(title_match(title, &words("brdge"), false).is_none());
        // fuzzy: the letters in order, best at the start of words and together
        let (_, positions) = title_match(title, &words("brdge"), true).unwrap();
        assert_eq!(positions, [22, 23, 25, 26, 27]);
        assert!(title_match(title, &words("xyz"), true).is_none());
        let (tight, _) = title_match("zellij remote", &words("zr"), true).unwrap();
        let (loose, _) = title_match("lazy rows", &words("zr"), true).unwrap();
        assert!(tight > loose);
        // the words as they are score above letters spread out
        let (exact, _) = title_match("remote bridge", &words("bridge"), true).unwrap();
        let (spread, _) = title_match("big ridge", &words("bridge"), true).unwrap();
        assert!(exact > spread);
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
        // at the start of words only, and a phrase as a whole
        assert_eq!(
            word_ranges("rebuilds, then build", &["build".to_owned()]),
            vec![15..20]
        );
        assert_eq!(
            word_ranges(
                "Done. Test, build wasm and test build",
                &["test build wasm".to_owned()]
            ),
            vec![6..22]
        );
        assert_eq!(
            word_ranges(
                "Ctrl Enter replaces Alt Enter",
                &["ctrl enter repla".to_owned()]
            ),
            vec![0..19]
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
