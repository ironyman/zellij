//! Claude Code sessions on this machine, tracked with hooks that the palette installs into Claude
//! Code's user settings (see "Track Claude sessions"). They are listed with the AI tasks.
//!
//! The hooks run `zellij --claude-session-hook <cache folder>` (`HOOK_FLAG`) on the events of every
//! session: it saves what the event says (truncated) and where the session runs (the Zellij
//! session and pane, from the environment Zellij gives its panes) to a file in `EVENTS_DIR`. The
//! palette reads (and removes) these files on every check and folds them into `SESSIONS_FILE`,
//! which every Zellij session shares, like the tasks.
//!
//! Installing changes Claude Code's `settings.json` in three steps, since the plugin cannot reach
//! it: a command copies it into the cache folder (with its path), the palette changes the copy,
//! and a command copies it back - unless the file changed in the meantime.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;

use kdl::{KdlDocument, KdlValue};
use serde_json::{json, Map, Value};
use zellij_tile::prelude::run_command_with_env_variables_and_cwd;

use crate::tasks::{self, HostCacheDir};

const SESSIONS_FILE: &str = "/cache/claude_sessions.kdl";
const EVENTS_DIR: &str = "/cache/claude_session_events";
/// What the hooks run Zellij with. It also tells our hooks apart from others in the settings.
const HOOK_FLAG: &str = "--claude-session-hook";
/// The script in the cache folder that the hooks ran before (by platform, `.ps1` or `.sh`): hooks
/// that still run it are ours too, and are replaced (see `handle_read_result`).
const OLD_HOOK_SCRIPT: &str = "zellij_claude_session_hook";
// the copies of Claude Code's settings (see `start_settings_read`), in the cache folder
const SETTINGS_PATH_FILE: &str = "claude_settings.path";
const SETTINGS_CURRENT_FILE: &str = "claude_settings.current.json";
const SETTINGS_NEW_FILE: &str = "claude_settings.new.json";
/// Ended sessions are forgotten after this long.
const FORGET_ENDED_AFTER_SECONDS: u64 = 7 * 86400;
/// A session that is working sends events all the time (on every tool call): one whose process
/// is not known (see `Session::process`) and that sent none for this long is taken to be gone.
const WORKING_WITHOUT_EVENTS_SECONDS: u64 = 6 * 3600;
/// A session whose process and pane are not known, and that sent no event for this long, is taken
/// to be gone.
const QUIET_WITHOUT_EVENTS_SECONDS: u64 = FORGET_ENDED_AFTER_SECONDS;
/// What the palette runs to find the processes of sessions that are gone (see
/// `start_process_check`).
const PROCESSES_FLAG: &str = "--claude-session-processes";
const PROCESS_CHECK_CONTEXT_KEY: &str = "command_palette_claude_session_processes";
/// What the palette runs to find the sessions the user interrupted (see `start_interrupt_check`).
const INTERRUPTS_FLAG: &str = "--claude-session-interrupts";
const INTERRUPT_CHECK_CONTEXT_KEY: &str = "command_palette_claude_session_interrupts";
/// The activity of a session the user interrupted (see `mark_interrupted`).
pub const INTERRUPTED_ACTIVITY: &str = "interrupted";
/// How long the events the hooks saved are kept (and applied again), see `read_events`.
const KEEP_EVENTS_SECONDS: u64 = 120;
const MAX_SESSIONS: usize = 200;
const MAX_TEXT_CHARS: usize = 500;
const MAX_ERROR_CHARS: usize = 200;

/// The events the hooks are installed for.
pub const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
    "StopFailure",
    "SessionEnd",
];

/// What a session is doing, as far as its hooks told.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionState {
    // working on a prompt
    Working,
    // waiting for the user: a permission, a question...
    NeedsInput,
    // finished its turn (or has not been given anything yet)
    Idle,
    // the session ended (why, if known)
    Ended(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    // the Zellij session and pane it runs in, if it does
    pub zellij_session: Option<String>,
    pub pane: Option<u32>,
    pub state: SessionState,
    // the tool it is running, or what it waits for
    pub activity: Option<String>,
    // the first prompt (what the session is about) and the last one
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    // the title Claude Code gave the session (what it shows in the terminal's title), once it has
    // one: from the hook of the last turn that ended
    pub claude_title: Option<String>,
    // seconds since the epoch
    pub started: u64,
    pub updated: u64,
    // the time of the last event applied (nanoseconds), so that events arriving out of order (the
    // hooks run in the background) do not undo later ones
    pub last_event: u64,
    // the transcript (where Claude Code keeps the conversation), see `start_stats`
    pub transcript: Option<String>,
    // the run of an AI task it is (`(task id, run)`), see `hook_command_for_run`
    pub task_run: Option<(u64, u64)>,
    // the Claude Code process it runs in (pid, start time in seconds since the epoch), as its hook
    // found it: when it is gone, so is the session (see `start_process_check`)
    pub process: Option<(u32, u64)>,
}

/// What a session used and changed so far, added up from its transcript (and its subagents'
/// transcripts) by `start_stats`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionStats {
    // the transcript it was added up from
    pub transcript: Option<String>,
    pub models: Vec<ModelTokens>,
    // by the Edit and Write tools (not by commands Claude ran)
    pub lines_added: u64,
    pub lines_removed: u64,
}

/// The tokens of one model (`<model>/fast` in fast mode).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelTokens {
    pub model: String,
    pub input: u64,
    pub cache_write_5m: u64,
    pub cache_write_1h: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl ModelTokens {
    /// All the input: new, written to the cache and read from it.
    pub fn total_input(&self) -> u64 {
        self.input + self.cache_write_5m + self.cache_write_1h + self.cache_read
    }
    /// What it would cost at API prices, in dollars, if the model's prices are known.
    pub fn cost(&self) -> Option<f64> {
        let (model, fast) = match self.model.strip_suffix("/fast") {
            Some(model) => (model, true),
            None => (self.model.as_str(), false),
        };
        let (input, output, cache_read) = model_prices(model)?;
        let tokens = |count: u64, price: f64| count as f64 * price / 1_000_000.0;
        let cost = tokens(self.input, input)
            + tokens(self.cache_write_5m, input * 1.25)
            + tokens(self.cache_write_1h, input * 2.0)
            + tokens(self.cache_read, cache_read)
            + tokens(self.output, output);
        // (fast mode is twice the price)
        Some(if fast { cost * 2.0 } else { cost })
    }
}

/// API prices in dollars per million tokens - input, output and cache reads - by model id (eg.
/// "claude-opus-5-5", maybe with a date or "[1m]" after it). Cache writes are 1.25 times the
/// input price for 5 minutes, twice for an hour.
fn model_prices(model: &str) -> Option<(f64, f64, f64)> {
    const PRICES: &[(&str, (f64, f64, f64))] = &[
        ("claude-fable-5-1", (10.0, 50.0, 0.25)),
        ("claude-mythos-5-1", (10.0, 50.0, 0.25)),
        ("claude-fable-5", (10.0, 50.0, 1.0)),
        ("claude-mythos-5", (10.0, 50.0, 1.0)),
        ("claude-opus-5-5", (4.0, 20.0, 0.2)),
        ("claude-opus-5", (5.0, 25.0, 0.5)),
        ("claude-opus-4-8", (5.0, 25.0, 0.5)),
        ("claude-opus-4-7", (5.0, 25.0, 0.5)),
        ("claude-opus-4-6", (5.0, 25.0, 0.5)),
        ("claude-opus-4-5", (5.0, 25.0, 0.5)),
        ("claude-opus-4", (15.0, 75.0, 1.5)),
        ("claude-sonnet-5-5", (2.0, 10.0, 0.2)),
        ("claude-sonnet-5", (2.0, 10.0, 0.2)),
        ("claude-sonnet-4", (3.0, 15.0, 0.3)),
        ("claude-haiku-4-5", (1.0, 5.0, 0.1)),
        // (Codex: OpenAI's prices for GPT-5, an estimate for the models after it)
        ("gpt-5", (1.25, 10.0, 0.125)),
    ];
    // the longest id that starts it, so that "claude-opus-5-5" is not taken for "claude-opus-5"
    PRICES
        .iter()
        .filter(|(id, _)| model.starts_with(id))
        .max_by_key(|(id, _)| id.len())
        .map(|(_, prices)| *prices)
}

impl SessionStats {
    pub fn tokens_in(&self) -> u64 {
        self.models.iter().map(ModelTokens::total_input).sum()
    }
    pub fn tokens_out(&self) -> u64 {
        self.models.iter().map(|m| m.output).sum()
    }
    /// The cost at API prices, and whether that is all of it (the prices of some models may not
    /// be known).
    pub fn cost(&self) -> (f64, bool) {
        let costs: Vec<Option<f64>> = self
            .models
            .iter()
            .filter(|m| m.total_input() + m.output > 0)
            .map(ModelTokens::cost)
            .collect();
        (
            costs.iter().flatten().sum(),
            costs.iter().all(Option::is_some),
        )
    }
}

/// A count, short: 950, 12k, 3.4M.
pub fn format_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=9_999 => format!("{:.1}k", count as f64 / 1_000.0),
        10_000..=999_999 => format!("{}k", count / 1_000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

impl Session {
    pub fn is_live(&self) -> bool {
        !matches!(self.state, SessionState::Ended(_))
    }
    /// What the session is about: the title Claude Code gave it, or else (until it has one) its
    /// first prompt, on one line.
    pub fn title(&self) -> String {
        match self.claude_title.as_ref().or(self.first_prompt.as_ref()) {
            Some(title) => one_line(title),
            None => "Claude session".to_owned(),
        }
    }
    pub fn tab_name(&self) -> String {
        tasks::tab_name_for(&self.title())
    }
}

impl Session {
    /// Why the session ended, or why its last turn did not finish (an API error), to show.
    pub fn outcome(&self) -> Option<String> {
        match &self.state {
            SessionState::Ended(reason) => Some(format!(
                "ended: {}",
                describe_end_reason(reason.as_deref().unwrap_or("other"))
            )),
            SessionState::Idle => self
                .activity
                .as_ref()
                .filter(|a| a.starts_with("API error"))
                .cloned(),
            _ => None,
        }
    }
}

/// An end reason as people read it: those of Claude Code's `SessionEnd`, and ours (see `end`).
pub fn describe_end_reason(reason: &str) -> String {
    match reason {
        "clear" => "/clear (continued as a new session)",
        "resume" => "/resume (switched to another session)",
        "logout" => "logged out",
        "prompt_input_exit" => "exited",
        "bypass_permissions_disabled" => "bypass permissions disabled",
        "other" => "exited",
        "pane closed" => "its pane was closed",
        "Zellij session exited" => "its Zellij session exited",
        "process exited" => {
            "Claude exited without ending the session (killed, or its terminal was closed)"
        },
        "no events" => "no events for a long time (presumed gone)",
        other => other,
    }
    .to_owned()
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// One event, as the hook script saved it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HookEvent {
    // nanoseconds since the epoch
    pub time: u64,
    pub name: String,
    pub session_id: String,
    pub cwd: Option<String>,
    pub zellij_session: Option<String>,
    pub pane: Option<u32>,
    pub tool: Option<String>,
    pub prompt: Option<String>,
    pub notification_type: Option<String>,
    pub message: Option<String>,
    pub reason: Option<String>,
    pub transcript: Option<String>,
    // the run of an AI task, if the hook was installed for one
    pub task_run: Option<(u64, u64)>,
    // the session's title as Claude Code shows it (only on `Stop` and `StopFailure`)
    pub title: Option<String>,
    // the Claude Code process (pid, start time), not on tool calls
    pub process: Option<(u32, u64)>,
    // the API error a turn ended on (`StopFailure`: its kind, and details if any)
    pub error: Option<String>,
}

/// Reads an event file: named `<time in nanoseconds>-<pid>.evt`, holding `key value` lines (where
/// the session runs, and its title), `--`, then the hook's input (JSON, maybe cut short).
pub fn parse_event(file_name: &str, contents: &str) -> Option<HookEvent> {
    let time: u64 = file_name
        .strip_suffix(".evt")?
        .split('-')
        .next()?
        .parse()
        .ok()?;
    let (header, json) = contents.split_once("\n--\n")?;
    let mut event = HookEvent {
        time,
        ..Default::default()
    };
    for line in header.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        match key {
            "zellij_session" if !value.is_empty() => event.zellij_session = Some(value.to_owned()),
            "zellij_pane" => event.pane = value.parse().ok(),
            "task_run" => {
                event.task_run = value
                    .split_once('-')
                    .and_then(|(id, run)| Some((id.parse().ok()?, run.parse().ok()?)))
            },
            "title" if !value.is_empty() => event.title = Some(value.to_owned()),
            "process" => {
                event.process = value
                    .split_once(' ')
                    .and_then(|(pid, start)| Some((pid.parse().ok()?, start.parse().ok()?)))
            },
            _ => {},
        }
    }
    event.name = json_string_field(json, "hook_event_name")?;
    event.session_id = json_string_field(json, "session_id").filter(|id| !id.is_empty())?;
    event.cwd = json_string_field(json, "cwd");
    event.transcript = json_string_field(json, "transcript_path").filter(|t| !t.is_empty());
    event.tool = json_string_field(json, "tool_name");
    event.prompt = json_string_field(json, "prompt").map(|p| truncate_chars(&p, MAX_TEXT_CHARS));
    event.notification_type = json_string_field(json, "notification_type");
    event.message = json_string_field(json, "message").map(|m| truncate_chars(&m, MAX_TEXT_CHARS));
    event.reason = json_string_field(json, "reason").or_else(|| json_string_field(json, "source"));
    // (only there: the input of other events may hold an `error` of a tool's)
    if event.name == "StopFailure" {
        let kind = json_string_field(json, "error").filter(|e| !e.trim().is_empty());
        let details = json_string_field(json, "error_details")
            .map(|d| one_line(&d))
            .filter(|d| !d.is_empty());
        event.error = match (kind, details) {
            (Some(kind), Some(details)) => Some(format!("{}: {}", kind, details)),
            (kind, details) => kind.or(details),
        }
        .map(|error| truncate_chars(&error, MAX_ERROR_CHARS));
    }
    Some(event)
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The string value of `key` in a JSON object that may be cut short (so it cannot be parsed as a
/// whole): the first `"key": "..."` that is a key (it follows `{` or `,`). A value that was cut
/// short is returned as far as it goes.
pub fn json_string_field(json: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{}\"", key);
    let mut from = 0;
    while let Some(found) = json[from..].find(&pattern) {
        let start = from + found;
        from = start + pattern.len();
        let is_key = json[..start].trim_end().ends_with(|c| c == '{' || c == ',');
        let rest = json[from..].trim_start();
        let Some(rest) = rest.strip_prefix(':').filter(|_| is_key) else {
            continue;
        };
        let rest = rest.trim_start().strip_prefix('"')?;
        return Some(decode_json_string(rest));
    }
    None
}

/// The contents of a JSON string up to its closing quote (or the end), unescaped.
fn decode_json_string(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('b') | Some('f') => {},
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    let Ok(code) = u32::from_str_radix(&hex, 16) else {
                        break;
                    };
                    // a surrogate pair
                    let code = if (0xD800..0xDC00).contains(&code) {
                        let mut rest = chars.clone();
                        let low = match (rest.next(), rest.next()) {
                            (Some('\\'), Some('u')) => {
                                let hex: String = rest.by_ref().take(4).collect();
                                u32::from_str_radix(&hex, 16).ok()
                            },
                            _ => None,
                        };
                        match low.filter(|low| (0xDC00..0xE000).contains(low)) {
                            Some(low) => {
                                chars = rest;
                                0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00)
                            },
                            None => 0xFFFD,
                        }
                    } else {
                        code
                    };
                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                },
                Some(other) => out.push(other),
                None => break,
            },
            c => out.push(c),
        }
    }
    out
}

/// Reads the events the hooks saved, oldest first, removing those older than `KEEP_EVENTS_SECONDS`.
///
/// They are kept for a while rather than removed once read: every Zellij session's palette reads
/// them and saves the sessions file, and one may save over what another just saved (or fail to
/// save) - an event read only once would then be lost for good (eg. a `Stop`, leaving the session
/// working forever). Applying an event again changes nothing (see `apply`).
pub fn read_events(now: u64) -> Vec<HookEvent> {
    let Ok(entries) = fs::read_dir(EVENTS_DIR) else {
        return vec![];
    };
    let mut events = vec![];
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // (`.tmp`: still being written)
        if !name.ends_with(".evt") {
            continue;
        }
        let saved = name
            .split('-')
            .next()
            .and_then(|time| time.parse::<u64>().ok())
            .map(|time| time / 1_000_000_000);
        if saved.map_or(true, |saved| saved + KEEP_EVENTS_SECONDS < now) {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        let contents = fs::read(entry.path())
            .map(|bytes| String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
            .unwrap_or_default();
        if let Some(event) = parse_event(&name, &contents) {
            events.push(event);
        }
    }
    events.sort_by_key(|event| event.time);
    events
}

/// Applies an event to the sessions. Returns whether anything changed: not for an event that is
/// not newer than the last one applied to its session (it arrived late, or was applied already).
pub fn apply(sessions: &mut Vec<Session>, event: &HookEvent) -> bool {
    let seconds = event.time / 1_000_000_000;
    let index = match sessions.iter().position(|s| s.id == event.session_id) {
        Some(index) => index,
        None => {
            sessions.push(Session {
                id: event.session_id.clone(),
                cwd: event.cwd.clone().unwrap_or_default(),
                zellij_session: None,
                pane: None,
                state: SessionState::Idle,
                activity: None,
                first_prompt: None,
                last_prompt: None,
                claude_title: None,
                started: seconds,
                updated: seconds,
                last_event: 0,
                transcript: None,
                task_run: None,
                process: None,
            });
            sessions.len() - 1
        },
    };
    let session = &mut sessions[index];
    if event.time <= session.last_event {
        return false;
    }
    session.last_event = event.time;
    session.updated = seconds;
    if event.transcript.is_some() {
        session.transcript = event.transcript.clone();
    }
    if event.task_run.is_some() {
        session.task_run = event.task_run;
    }
    // (a resumed session runs in another process)
    if event.process.is_some() {
        session.process = event.process;
    }
    if let Some(title) = event.title.as_ref().filter(|t| !t.trim().is_empty()) {
        session.claude_title = Some(title.clone());
    }
    if let Some(cwd) = &event.cwd {
        session.cwd = cwd.clone();
    }
    // a resumed session may run somewhere else now
    if event.name == "SessionStart" || event.pane.is_some() {
        session.zellij_session = event.zellij_session.clone();
        session.pane = event.pane;
    }
    match event.name.as_str() {
        "SessionStart" => {
            session.state = SessionState::Idle;
            session.activity = None;
        },
        "UserPromptSubmit" => {
            session.state = SessionState::Working;
            session.activity = None;
            if let Some(prompt) = event.prompt.as_ref().filter(|p| !p.trim().is_empty()) {
                if session.first_prompt.is_none() {
                    session.first_prompt = Some(prompt.clone());
                }
                session.last_prompt = Some(prompt.clone());
            }
        },
        "PreToolUse" => match event.tool.as_deref() {
            // these wait for the user's answer
            Some(tool @ ("AskUserQuestion" | "ExitPlanMode")) => {
                session.state = SessionState::NeedsInput;
                session.activity = Some(match tool {
                    "AskUserQuestion" => "question".to_owned(),
                    _ => "plan approval".to_owned(),
                });
            },
            tool => {
                session.state = SessionState::Working;
                session.activity = tool.map(str::to_owned);
            },
        },
        "PostToolUse" => {
            session.state = SessionState::Working;
            session.activity = None;
        },
        "Notification" => {
            let message = event.message.as_deref().unwrap_or("");
            let needs_input = match event.notification_type.as_deref() {
                Some(kind) => kind == "permission_prompt" || kind == "elicitation_dialog",
                None => message.contains("permission"),
            };
            if needs_input {
                session.state = SessionState::NeedsInput;
                session.activity = Some(match &event.tool {
                    Some(tool) => format!("permission for {}", tool),
                    None if message.is_empty() => "permission".to_owned(),
                    None => one_line(message),
                });
            }
        },
        "Stop" => {
            session.state = SessionState::Idle;
            session.activity = None;
        },
        // the turn ended on an API error (eg. a rate limit)
        "StopFailure" => {
            session.state = SessionState::Idle;
            session.activity = Some(match &event.error {
                Some(error) => format!("API error ({})", error),
                None => "API error".to_owned(),
            });
        },
        "SessionEnd" => {
            session.state = SessionState::Ended(event.reason.clone());
            session.activity = None;
        },
        _ => return false,
    }
    true
}

/// Marks a session that is gone (eg. its pane was closed) as ended.
pub fn end(sessions: &mut [Session], id: &str, reason: &str, now: u64) {
    if let Some(session) = sessions.iter_mut().find(|s| s.id == id) {
        session.state = SessionState::Ended(Some(reason.to_owned()));
        session.activity = None;
        session.updated = now;
        session.last_event = session.last_event.max(now * 1_000_000_000);
    }
}

/// The live sessions that are taken to be gone because they have been quiet for too long, and
/// why: only those whose process is not known (their hooks ran before it was saved) - that were
/// working without sending events, or that are not in a pane either (so that nothing else tells).
pub fn quiet_sessions(sessions: &[Session], now: u64) -> Vec<(String, &'static str)> {
    sessions
        .iter()
        .filter(|s| s.is_live() && s.process.is_none())
        .filter(|s| {
            let quiet = now.saturating_sub(s.updated);
            match s.state {
                SessionState::Working => quiet > WORKING_WITHOUT_EVENTS_SECONDS,
                _ => s.pane.is_none() && quiet > QUIET_WITHOUT_EVENTS_SECONDS,
            }
        })
        .map(|s| (s.id.clone(), "no events"))
        .collect()
}

/// Asks Zellij which of the processes of live sessions are gone (see `Session::process`), if any
/// is known. Returns whether it did. The result should be passed to `handle_process_check_result`.
pub fn start_process_check(sessions: &[Session]) -> bool {
    let mut processes: Vec<String> = sessions
        .iter()
        .filter(|s| s.is_live())
        .filter_map(|s| s.process)
        .map(|(pid, start)| format!("{}:{}", pid, start))
        .collect();
    processes.sort();
    processes.dedup();
    if processes.is_empty() {
        return false;
    }
    let mut command = vec!["zellij", PROCESSES_FLAG];
    command.extend(processes.iter().map(String::as_str));
    let mut context = BTreeMap::new();
    context.insert(PROCESS_CHECK_CONTEXT_KEY.to_owned(), String::new());
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
    true
}

/// The processes that are gone, if this result belongs to `start_process_check` (none if the
/// check failed: only what Zellij said is gone is).
pub fn handle_process_check_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Vec<(u32, u64)>> {
    context.get(PROCESS_CHECK_CONTEXT_KEY)?;
    if exit_code != Some(0) {
        return Some(vec![]);
    }
    Some(parse_gone_processes(&String::from_utf8_lossy(stdout)))
}

/// Reads the `gone <pid>:<start time>` lines of `zellij --claude-session-processes`.
pub fn parse_gone_processes(output: &str) -> Vec<(u32, u64)> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("gone "))
        .filter_map(|process| {
            let (pid, start) = process.split_once(':')?;
            Some((pid.parse().ok()?, start.parse().ok()?))
        })
        .collect()
}

/// Asks Zellij which of the sessions that are working (or waiting for the user) were interrupted
/// by the user since: Claude Code runs no hook then (not `Stop`), but writes it to the transcript.
/// Returns whether it did (not when no such session has a known transcript). The result should
/// be passed to `handle_interrupt_check_result`.
pub fn start_interrupt_check(sessions: &[Session]) -> bool {
    let mut transcripts: Vec<&str> = sessions
        .iter()
        .filter(|s| matches!(s.state, SessionState::Working | SessionState::NeedsInput))
        .filter_map(|s| s.transcript.as_deref())
        .collect();
    transcripts.sort();
    transcripts.dedup();
    if transcripts.is_empty() {
        return false;
    }
    let mut command = vec!["zellij", INTERRUPTS_FLAG];
    command.extend(transcripts);
    let mut context = BTreeMap::new();
    context.insert(INTERRUPT_CHECK_CONTEXT_KEY.to_owned(), String::new());
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
    true
}

/// The transcripts that end with the user interrupting Claude, and when (nanoseconds since the
/// epoch), if this result belongs to `start_interrupt_check` (none if the check failed).
pub fn handle_interrupt_check_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Vec<(u64, String)>> {
    context.get(INTERRUPT_CHECK_CONTEXT_KEY)?;
    if exit_code != Some(0) {
        return Some(vec![]);
    }
    Some(parse_interrupts(&String::from_utf8_lossy(stdout)))
}

/// Reads the `interrupted <time> <transcript>` lines of `zellij --claude-session-interrupts`.
pub fn parse_interrupts(output: &str) -> Vec<(u64, String)> {
    output
        .lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("interrupted "))
        .filter_map(|rest| {
            let (time, transcript) = rest.split_once(' ')?;
            Some((time.parse().ok()?, transcript.to_owned()))
        })
        .collect()
}

/// Makes the sessions that were working (or waiting for the user) idle when their transcript
/// says the user interrupted them after their last event (an interruption before it belongs to
/// an earlier turn: the user went on since). Returns whether any changed.
pub fn mark_interrupted(sessions: &mut [Session], interrupts: &[(u64, String)]) -> bool {
    let mut changed = false;
    for session in sessions
        .iter_mut()
        .filter(|s| matches!(s.state, SessionState::Working | SessionState::NeedsInput))
    {
        let Some(time) = interrupts
            .iter()
            .find(|(_, transcript)| session.transcript.as_deref() == Some(transcript.as_str()))
            .map(|(time, _)| *time)
            .filter(|time| *time > session.last_event)
        else {
            continue;
        };
        session.state = SessionState::Idle;
        session.activity = Some(INTERRUPTED_ACTIVITY.to_owned());
        session.last_event = time;
        session.updated = session.updated.max(time / 1_000_000_000);
        changed = true;
    }
    changed
}

/// Ends the live sessions whose process is gone. Returns whether any was.
pub fn end_gone_processes(sessions: &mut [Session], gone: &[(u32, u64)], now: u64) -> bool {
    let ids: Vec<String> = sessions
        .iter()
        .filter(|s| s.is_live() && s.process.map_or(false, |p| gone.contains(&p)))
        .map(|s| s.id.clone())
        .collect();
    for id in &ids {
        end(sessions, id, "process exited", now);
    }
    !ids.is_empty()
}

/// Forgets what is not worth listing: sessions that ended without a prompt (eg. `claude -p
/// /usage`, which the usage meters run), sessions that ended long ago, and the oldest ones past
/// `MAX_SESSIONS`.
pub fn prune(sessions: &mut Vec<Session>, now: u64) {
    sessions.retain(|s| {
        s.is_live() || (s.first_prompt.is_some() && s.updated + FORGET_ENDED_AFTER_SECONDS > now)
    });
    if sessions.len() > MAX_SESSIONS {
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated));
        sessions.truncate(MAX_SESSIONS);
    }
}

/// The command that continues a session in a new pane: `claude --resume <id>`, as a fork (a new
/// session with the same history) if it may still be running somewhere, so that two Claudes do
/// not write to one session.
pub fn resume_command(session: &Session, fork: bool) -> (String, Vec<String>) {
    let mut args = vec!["--resume".to_owned(), session.id.clone()];
    if fork {
        args.push("--fork-session".to_owned());
    }
    (tasks::DEFAULT_AGENT.to_owned(), args)
}

pub fn load() -> Vec<Session> {
    try_load().unwrap_or_else(|e| {
        eprintln!("{}", e);
        vec![]
    })
}

fn try_load() -> Result<Vec<Session>, String> {
    match fs::read_to_string(SESSIONS_FILE) {
        Ok(contents) => from_kdl(&contents)
            .map_err(|e| format!("the sessions file ({}) has an error: {}", SESSIONS_FILE, e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!(
            "failed to read the sessions file ({}): {}",
            SESSIONS_FILE, e
        )),
    }
}

/// Changes the sessions as they are on disk (other Zellij sessions change them too), returning
/// them as saved.
pub fn update(change: impl FnOnce(&mut Vec<Session>)) -> Result<Vec<Session>, String> {
    let mut sessions = try_load()?;
    change(&mut sessions);
    let temporary = format!("{}.tmp", SESSIONS_FILE);
    fs::write(&temporary, to_kdl(&sessions))
        .and_then(|_| fs::rename(&temporary, SESSIONS_FILE))
        .map_err(|e| format!("failed to save the Claude sessions: {}", e))?;
    Ok(sessions)
}

pub fn to_kdl(sessions: &[Session]) -> String {
    let string = |s: &str| KdlValue::String(s.to_owned()).to_string();
    let mut kdl = String::from("// Claude Code sessions tracked by the Zellij command palette\n");
    for s in sessions {
        kdl.push_str(&format!("session {} {{\n", string(&s.id)));
        kdl.push_str(&format!("    cwd {}\n", string(&s.cwd)));
        if let Some(zellij_session) = &s.zellij_session {
            kdl.push_str(&format!("    zellij_session {}\n", string(zellij_session)));
        }
        if let Some(pane) = s.pane {
            kdl.push_str(&format!("    pane {}\n", pane));
        }
        let state = match &s.state {
            SessionState::Working => "working",
            SessionState::NeedsInput => "needs_input",
            SessionState::Idle => "idle",
            SessionState::Ended(_) => "ended",
        };
        kdl.push_str(&format!("    state {}\n", string(state)));
        if let SessionState::Ended(Some(reason)) = &s.state {
            kdl.push_str(&format!("    end_reason {}\n", string(reason)));
        }
        if let Some(activity) = &s.activity {
            kdl.push_str(&format!("    activity {}\n", string(activity)));
        }
        if let Some(prompt) = &s.first_prompt {
            kdl.push_str(&format!("    first_prompt {}\n", string(prompt)));
        }
        if let Some(prompt) = &s.last_prompt {
            kdl.push_str(&format!("    last_prompt {}\n", string(prompt)));
        }
        if let Some(title) = &s.claude_title {
            kdl.push_str(&format!("    claude_title {}\n", string(title)));
        }
        kdl.push_str(&format!("    started {}\n", s.started));
        kdl.push_str(&format!("    updated {}\n", s.updated));
        kdl.push_str(&format!("    last_event {}\n", s.last_event));
        if let Some(transcript) = &s.transcript {
            kdl.push_str(&format!("    transcript {}\n", string(transcript)));
        }
        if let Some((task_id, run)) = s.task_run {
            kdl.push_str(&format!("    task_run {} {}\n", task_id, run));
        }
        if let Some((pid, start)) = s.process {
            kdl.push_str(&format!("    process {} {}\n", pid, start));
        }
        kdl.push_str("}\n");
    }
    kdl
}

pub fn from_kdl(kdl: &str) -> Result<Vec<Session>, String> {
    let document: KdlDocument = kdl.parse().map_err(|e| format!("{}", e))?;
    let mut sessions = vec![];
    for node in document.nodes() {
        if node.name().value() != "session" {
            continue;
        }
        let id = node
            .entries()
            .first()
            .and_then(|entry| entry.value().as_string())
            .ok_or("a session has no id")?
            .to_owned();
        let Some(children) = node.children() else {
            continue;
        };
        let text = |key: &str| {
            children
                .get_arg(key)
                .and_then(|value| value.as_string())
                .map(str::to_owned)
        };
        let number = |key: &str| {
            children
                .get_arg(key)
                .and_then(|value| value.as_i64())
                .map(|n| n as u64)
        };
        sessions.push(Session {
            id,
            cwd: text("cwd").unwrap_or_default(),
            zellij_session: text("zellij_session"),
            pane: number("pane").map(|n| n as u32),
            state: match text("state").as_deref() {
                Some("working") => SessionState::Working,
                Some("needs_input") => SessionState::NeedsInput,
                Some("ended") => SessionState::Ended(text("end_reason")),
                _ => SessionState::Idle,
            },
            activity: text("activity"),
            first_prompt: text("first_prompt"),
            last_prompt: text("last_prompt"),
            claude_title: text("claude_title"),
            started: number("started").unwrap_or(0),
            updated: number("updated").unwrap_or(0),
            last_event: number("last_event").unwrap_or(0),
            transcript: text("transcript"),
            task_run: children.get("task_run").and_then(|node| {
                let number = |i: usize| Some(node.entries().get(i)?.value().as_i64()? as u64);
                Some((number(0)?, number(1)?))
            }),
            process: children.get("process").and_then(|node| {
                let number = |i: usize| Some(node.entries().get(i)?.value().as_i64()? as u64);
                Some((number(0)? as u32, number(1)?))
            }),
        });
    }
    Ok(sessions)
}

// The hooks

/// The script that adds up what a session used and changed (see `start_stats`) on Windows. Its
/// arguments: the session's transcript (`?` if not known) and its id, to find the transcript with
/// when it is not known (`<config dir>/projects/*/<id>.jsonl`). It prints `transcript <path>`,
/// `lines <added> <removed>` and a `model <id> <input> <5m writes> <1h writes> <cache reads>
/// <output>` line per model.
const STATS_SCRIPT_PS1: &str = r#"# Adds up what a Claude Code session used (tokens by model) and changed (lines), from its
# transcript and its subagents' - for the AI tasks of the Zellij command palette.
param([string]$Transcript, [string]$Id)
try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding $false } catch {}
if (-not $Transcript -or -not (Test-Path -LiteralPath $Transcript)) {
    $config = if ($env:CLAUDE_CONFIG_DIR) { $env:CLAUDE_CONFIG_DIR } else { Join-Path $env:USERPROFILE '.claude' }
    $Transcript = Get-ChildItem -LiteralPath (Join-Path $config 'projects') -Directory -ErrorAction SilentlyContinue |
        ForEach-Object { Join-Path $_.FullName "$Id.jsonl" } |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (-not $Transcript) { [Console]::Error.WriteLine("no transcript found for session $Id"); exit 2 }
}
$models = @{}
$added = [long]0
$removed = [long]0
$paths = @($Transcript)
$subagents = Join-Path (Join-Path (Split-Path -Parent $Transcript) $Id) 'subagents'
if (Test-Path -LiteralPath $subagents) {
    $paths += @(Get-ChildItem -LiteralPath $subagents -Filter '*.jsonl' | ForEach-Object { $_.FullName })
}
foreach ($path in $paths) {
    $lastId = '-'
    $lastModel = '-'
    $lastUsage = [long[]]@(0, 0, 0, 0, 0)
    $stream = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
    $reader = New-Object IO.StreamReader($stream, [Text.Encoding]::UTF8)
    try {
        while ($null -ne ($line = $reader.ReadLine())) {
            if ($line.Contains('"role":"assistant"') -and $line.Contains('"usage":{')) {
                $msg = if ($line -match '"id":"(msg_[^"]+)"') { $Matches[1] } else { '-' }
                $model = if ($line -match '"model":"([^"]+)"') { $Matches[1] } else { 'unknown' }
                if ($line.Contains('"speed":"fast"')) { $model += '/fast' }
                $u = $line.Substring($line.IndexOf('"usage":{'))
                $get = { param($key) if ($u -match ('"' + $key + '":(\d+)')) { [long]$Matches[1] } else { [long]0 } }
                $write1h = & $get 'ephemeral_1h_input_tokens'
                $usage = [long[]]@((& $get 'input_tokens'), ((& $get 'cache_creation_input_tokens') - $write1h), $write1h, (& $get 'cache_read_input_tokens'), (& $get 'output_tokens'))
                # a reply is written once per content block, each with its usage so far
                if ($msg -ne '-' -and $msg -eq $lastId -and $models.ContainsKey($lastModel)) {
                    for ($k = 0; $k -lt 5; $k++) { $models[$lastModel][$k] -= $lastUsage[$k] }
                }
                if (-not $models.ContainsKey($model)) { $models[$model] = [long[]]@(0, 0, 0, 0, 0) }
                for ($k = 0; $k -lt 5; $k++) { $models[$model][$k] += $usage[$k] }
                $lastId = $msg; $lastModel = $model; $lastUsage = $usage
            } elseif ($line.Contains('"toolUseResult":{')) {
                $r = $line.Substring($line.IndexOf('"toolUseResult":{'))
                if ($r.StartsWith('"toolUseResult":{"type":"create"')) {
                    if ($r -match '"content":"((?:[^"\\]|\\.)*)"') {
                        # (without escaped backslashes, so that "\\n" is not taken for a line break)
                        $c = $Matches[1].Replace('\\', '')
                        if ($c.Length -gt 0) {
                            $added += ([regex]::Matches($c, '\\n')).Count + [int](-not $c.EndsWith('\n'))
                        }
                    }
                } elseif ($r.Contains('"structuredPatch":[')) {
                    $added += ([regex]::Matches($r, '[\[,]"\+')).Count
                    $removed += ([regex]::Matches($r, '[\[,]"-')).Count
                }
            }
        }
    } finally { $reader.Close() }
}
"transcript $Transcript"
"lines $added $removed"
foreach ($m in $models.Keys) { "model $m $($models[$m] -join ' ')" }
"#;

/// The same for everything else.
const STATS_SCRIPT_SH: &str = r#"# Adds up what a Claude Code session used (tokens by model) and changed (lines), from its
# transcript and its subagents' - for the AI tasks of the Zellij command palette.
transcript=$1
id=$2
if [ ! -f "$transcript" ]; then
    transcript=$(ls "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/"$id".jsonl 2>/dev/null | head -n 1)
    [ -n "$transcript" ] || { echo "no transcript found for session $id" >&2; exit 2; }
fi
printf 'transcript %s\n' "$transcript"
LC_ALL=C awk '
function num(s, key) {
    if (match(s, "\"" key "\":[0-9]+")) return substr(s, RSTART + length(key) + 3, RLENGTH - length(key) - 3) + 0
    return 0
}
FNR == 1 { lastid = "-"; lastmodel = "-"; for (k = 1; k <= 5; k++) last[k] = 0 }
index($0, "\"role\":\"assistant\"") && index($0, "\"usage\":{") {
    id = "-"; if (match($0, /"id":"msg_[^"]+"/)) id = substr($0, RSTART + 6, RLENGTH - 7)
    model = "unknown"; if (match($0, /"model":"[^"]+"/)) model = substr($0, RSTART + 9, RLENGTH - 10)
    if (index($0, "\"speed\":\"fast\"")) model = model "/fast"
    u = substr($0, index($0, "\"usage\":{"))
    w = num(u, "ephemeral_1h_input_tokens")
    use[1] = num(u, "input_tokens"); use[2] = num(u, "cache_creation_input_tokens") - w; use[3] = w
    use[4] = num(u, "cache_read_input_tokens"); use[5] = num(u, "output_tokens")
    # a reply is written once per content block, each with its usage so far
    if (id != "-" && id == lastid && (lastmodel in models)) for (k = 1; k <= 5; k++) tok[lastmodel, k] -= last[k]
    models[model] = 1
    for (k = 1; k <= 5; k++) { tok[model, k] += use[k]; last[k] = use[k] }
    lastid = id; lastmodel = model
    next
}
index($0, "\"toolUseResult\":{") {
    r = substr($0, index($0, "\"toolUseResult\":{"))
    if (index(r, "\"toolUseResult\":{\"type\":\"create\"") == 1) {
        if (match(r, /"content":"([^"\\]|\\.)*"/)) {
            c = substr(r, RSTART + 11, RLENGTH - 12)
            gsub(/\\\\/, "", c)
            if (c != "") { t = c; added += gsub(/\\n/, "", t) + (substr(c, length(c) - 1) != "\\n") }
        }
    } else if (index(r, "\"structuredPatch\":[")) {
        t = r; added += gsub(/[\[,]"\+/, "", t); t = r; removed += gsub(/[\[,]"-/, "", t)
    }
}
END {
    printf "lines %d %d\n", added, removed
    for (m in models) printf "model %s %d %d %d %d %d\n", m, tok[m, 1], tok[m, 2], tok[m, 3], tok[m, 4], tok[m, 5]
}' "$transcript" $(ls "$(dirname "$transcript")/$id/subagents/"*.jsonl 2>/dev/null)
"#;

const STATS_SCRIPT: &str = "zellij_claude_session_stats";

fn stats_script_name(windows: bool) -> String {
    format!("{}.{}", STATS_SCRIPT, if windows { "ps1" } else { "sh" })
}

/// Writes the script that adds up a session's stats into the cache folder (again on every start,
/// so that it is up to date). Only the palette runs it, so it is there when it is needed.
pub fn write_stats_script(windows: bool) {
    let _ = fs::create_dir_all(EVENTS_DIR);
    let script = if windows {
        STATS_SCRIPT_PS1
    } else {
        STATS_SCRIPT_SH
    };
    let path = format!("/cache/{}", stats_script_name(windows));
    if fs::read_to_string(&path).ok().as_deref() != Some(script) {
        if let Err(e) = fs::write(&path, script) {
            eprintln!("Failed to write {}: {}", path, e);
        }
    }
}

/// The hook command for the Claude of an AI task's run (see `tasks::claude_hooks`): it tells the
/// run apart, so that the task is linked to its session.
pub fn hook_command_for_run(cache_dir: &HostCacheDir, task_id: u64, run: u64) -> String {
    format!("{} {}-{}", hook_command(cache_dir), task_id, run)
}

const STATS_CONTEXT_KEY: &str = "command_palette_claude_session_stats";

/// Adds up what a session used and changed, from its transcript (found from its id if not
/// known). The result should be passed to `handle_stats_result`.
pub fn start_stats(session_id: &str, transcript: Option<&str>, windows: bool) {
    let transcript = transcript.unwrap_or("?");
    let script = stats_script_name(windows);
    let command: Vec<&str> = if windows {
        vec![
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script,
            transcript,
            session_id,
        ]
    } else {
        vec!["sh", &script, transcript, session_id]
    };
    let mut context = BTreeMap::new();
    context.insert(STATS_CONTEXT_KEY.to_owned(), session_id.to_owned());
    run_command_with_env_variables_and_cwd(
        &command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

/// The stats of a session (by id), if this result belongs to `start_stats`.
pub fn handle_stats_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<(String, Result<SessionStats, String>)> {
    let session_id = context.get(STATS_CONTEXT_KEY)?.clone();
    let result = match exit_code {
        Some(0) => Ok(parse_stats(&String::from_utf8_lossy(stdout))),
        _ => Err(first_line(stderr)),
    };
    Some((session_id, result))
}

/// Reads what the stats script printed.
pub fn parse_stats(output: &str) -> SessionStats {
    let mut stats = SessionStats::default();
    for line in output.lines() {
        let line = line.trim_end();
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let number = |n: &str| n.parse::<i64>().unwrap_or(0).max(0) as u64;
        match key {
            "transcript" => stats.transcript = Some(value.to_owned()),
            "lines" => {
                let mut numbers = value.split(' ').map(number);
                stats.lines_added = numbers.next().unwrap_or(0);
                stats.lines_removed = numbers.next().unwrap_or(0);
            },
            "model" => {
                let mut fields = value.split(' ');
                let model = fields.next().unwrap_or("unknown").to_owned();
                let mut numbers = fields.map(number);
                let mut next = || numbers.next().unwrap_or(0);
                stats.models.push(ModelTokens {
                    model,
                    input: next(),
                    cache_write_5m: next(),
                    cache_write_1h: next(),
                    cache_read: next(),
                    output: next(),
                });
            },
            _ => {},
        }
    }
    // the most used first
    stats
        .models
        .sort_by_key(|m| std::cmp::Reverse(m.total_input() + m.output));
    stats
}

/// The command the hooks run: Zellij (from the PATH) saves the event in the cache folder, which it
/// creates if needed - so that, unlike a script there, it is never missing.
pub fn hook_command(cache_dir: &HostCacheDir) -> String {
    // (without a trailing separator, which would escape the closing quote on Windows)
    let folder = cache_dir.path.trim_end_matches(['/', '\\']);
    format!("zellij {} \"{}\"", HOOK_FLAG, folder)
}

fn hook_command_of(hook: &Value) -> Option<&str> {
    hook.get("command").and_then(Value::as_str)
}

fn is_our_hook(hook: &Value) -> bool {
    hook_command_of(hook).map_or(false, |command| {
        command.contains(HOOK_FLAG) || command.contains(OLD_HOOK_SCRIPT)
    })
}

/// Whether our hooks are installed the way an older version did: some still run the old script,
/// or an event they are installed for now was not yet (eg. `StopFailure`).
fn has_old_hooks(settings: &Value) -> bool {
    if !is_installed(settings) {
        return false;
    }
    let is_hooked = |event: &str| {
        settings
            .get("hooks")
            .and_then(|hooks| hooks.get(event))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|group| group.get("hooks").and_then(Value::as_array))
            .flatten()
            .any(is_our_hook)
    };
    our_hooks(settings).any(|command| !command.contains(HOOK_FLAG))
        || HOOK_EVENTS.iter().any(|event| !is_hooked(event))
}

/// The commands of our hooks in Claude Code's settings.
fn our_hooks(settings: &Value) -> impl Iterator<Item = &str> {
    settings
        .get("hooks")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|hooks| hooks.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|group| group.get("hooks").and_then(Value::as_array))
        .flatten()
        .filter(|hook| is_our_hook(hook))
        .filter_map(hook_command_of)
}

/// Whether Claude Code's settings have our hooks.
pub fn is_installed(settings: &Value) -> bool {
    our_hooks(settings).next().is_some()
}

/// Removes our hooks from Claude Code's settings (and what is left empty by that).
pub fn uninstall(settings: &mut Value) {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                list.retain(|hook| !is_our_hook(hook));
            }
        }
        groups.retain(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .map_or(true, |list| !list.is_empty())
        });
    }
    hooks.retain(|_, groups| groups.as_array().map_or(true, |groups| !groups.is_empty()));
    if hooks.is_empty() {
        if let Some(settings) = settings.as_object_mut() {
            settings.remove("hooks");
        }
    }
}

/// Adds our hooks to Claude Code's settings (replacing ones installed before, eg. with another
/// path). They run in the background (`async`), so that they never hold Claude up.
pub fn install(settings: &mut Value, command: &str) -> Result<(), String> {
    uninstall(settings);
    let Some(settings) = settings.as_object_mut() else {
        return Err("Claude Code's settings.json is not a JSON object".to_owned());
    };
    let hooks = settings
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks) = hooks.as_object_mut() else {
        return Err("\"hooks\" in Claude Code's settings.json is not an object".to_owned());
    };
    for event in HOOK_EVENTS {
        let groups = hooks
            .entry(event.to_string())
            .or_insert_with(|| Value::Array(vec![]));
        let Some(groups) = groups.as_array_mut() else {
            return Err(format!(
                "hooks.{} in Claude Code's settings.json is not a list",
                event
            ));
        };
        let hook = json!({"type": "command", "command": command, "async": true});
        let group = if event.ends_with("ToolUse") {
            json!({"matcher": "*", "hooks": [hook]})
        } else {
            json!({"hooks": [hook]})
        };
        groups.push(group);
    }
    Ok(())
}

// Reading and writing Claude Code's settings

/// What is done with Claude Code's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsOp {
    // find out whether the hooks are installed
    Check,
    Install,
    Uninstall,
}

impl SettingsOp {
    fn name(self) -> &'static str {
        match self {
            SettingsOp::Check => "check",
            SettingsOp::Install => "install",
            SettingsOp::Uninstall => "uninstall",
        }
    }
    fn from_name(name: &str) -> Option<SettingsOp> {
        [
            SettingsOp::Check,
            SettingsOp::Install,
            SettingsOp::Uninstall,
        ]
        .into_iter()
        .find(|op| op.name() == name)
    }
}

const READ_CONTEXT_KEY: &str = "command_palette_claude_settings_read";
const WRITE_CONTEXT_KEY: &str = "command_palette_claude_settings_write";

fn run_in_cache_dir(command: &[&str], key: &str, op: SettingsOp) {
    let mut context = BTreeMap::new();
    context.insert(key.to_owned(), op.name().to_owned());
    run_command_with_env_variables_and_cwd(
        command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

/// Copies Claude Code's settings (`$CLAUDE_CONFIG_DIR` or `~/.claude`, `settings.json`) into the
/// cache folder, with its path. The result should be passed to `handle_read_result`.
pub fn start_settings_read(op: SettingsOp, windows: bool) {
    let _ = fs::remove_file(format!("/cache/{}", SETTINGS_CURRENT_FILE));
    if windows {
        let script = format!(
            "$ErrorActionPreference = 'Stop'; \
             $d = if ($env:CLAUDE_CONFIG_DIR) {{ $env:CLAUDE_CONFIG_DIR }} else {{ Join-Path $env:USERPROFILE '.claude' }}; \
             $p = Join-Path $d 'settings.json'; \
             [IO.File]::WriteAllText((Join-Path (Get-Location).Path '{path}'), $p); \
             if (Test-Path -LiteralPath $p) {{ Copy-Item -LiteralPath $p -Destination '{current}' -Force }}",
            path = SETTINGS_PATH_FILE,
            current = SETTINGS_CURRENT_FILE,
        );
        run_in_cache_dir(
            &[
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ],
            READ_CONTEXT_KEY,
            op,
        );
    } else {
        let script = format!(
            "p=\"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}/settings.json\"; \
             printf '%s' \"$p\" > {path} && if [ -f \"$p\" ]; then cp \"$p\" {current}; fi",
            path = SETTINGS_PATH_FILE,
            current = SETTINGS_CURRENT_FILE,
        );
        run_in_cache_dir(&["sh", "-c", &script], READ_CONTEXT_KEY, op);
    }
}

/// Copies the changed settings back - unless the file changed since it was read (exit code 3),
/// keeping the previous version next to it (`settings.json.zellij-backup`).
fn start_settings_write(op: SettingsOp, windows: bool) {
    if windows {
        let script = format!(
            "$ErrorActionPreference = 'Stop'; \
             $p = [IO.File]::ReadAllText((Join-Path (Get-Location).Path '{path}')); \
             $had = Test-Path -LiteralPath '{current}'; $has = Test-Path -LiteralPath $p; \
             if ($had -ne $has) {{ exit 3 }}; \
             if ($has -and (Get-FileHash -LiteralPath $p).Hash -ne (Get-FileHash -LiteralPath '{current}').Hash) {{ exit 3 }}; \
             $null = New-Item -ItemType Directory -Force -Path (Split-Path -Parent $p); \
             if ($has) {{ Copy-Item -LiteralPath $p -Destination ($p + '.zellij-backup') -Force }}; \
             Copy-Item -LiteralPath '{new}' -Destination $p -Force",
            path = SETTINGS_PATH_FILE,
            current = SETTINGS_CURRENT_FILE,
            new = SETTINGS_NEW_FILE,
        );
        run_in_cache_dir(
            &[
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ],
            WRITE_CONTEXT_KEY,
            op,
        );
    } else {
        let script = format!(
            "p=$(cat {path}) || exit 1; \
             if [ -f {current} ]; then cmp -s \"$p\" {current} || exit 3; elif [ -e \"$p\" ]; then exit 3; fi; \
             mkdir -p \"$(dirname \"$p\")\" && \
             {{ [ ! -f \"$p\" ] || cp \"$p\" \"$p.zellij-backup\"; }} && \
             cp {new} \"$p\"",
            path = SETTINGS_PATH_FILE,
            current = SETTINGS_CURRENT_FILE,
            new = SETTINGS_NEW_FILE,
        );
        run_in_cache_dir(&["sh", "-c", &script], WRITE_CONTEXT_KEY, op);
    }
}

/// How an operation on Claude Code's settings went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsOutcome {
    // whether the hooks are installed, and what to tell (nothing for a check)
    Done {
        installed: bool,
        message: Option<String>,
    },
    // still writing
    Pending,
    Failed(String),
}

/// Handles the result of `start_settings_read`, if this is one: changes the settings as `op`
/// asks and starts writing them back.
pub fn handle_read_result(
    exit_code: Option<i32>,
    stderr: &[u8],
    context: &BTreeMap<String, String>,
    cache_dir: &HostCacheDir,
) -> Option<SettingsOutcome> {
    let op = SettingsOp::from_name(context.get(READ_CONTEXT_KEY)?)?;
    if exit_code != Some(0) {
        return Some(SettingsOutcome::Failed(format!(
            "failed to read Claude Code's settings: {}",
            first_line(stderr)
        )));
    }
    let path = fs::read_to_string(format!("/cache/{}", SETTINGS_PATH_FILE)).unwrap_or_default();
    let mut settings = match fs::read(format!("/cache/{}", SETTINGS_CURRENT_FILE)) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let text = text.trim_start_matches('\u{feff}');
            if text.trim().is_empty() {
                Value::Object(Map::new())
            } else {
                match serde_json::from_str::<Value>(text) {
                    Ok(settings) => settings,
                    Err(e) => {
                        return Some(SettingsOutcome::Failed(format!(
                            "{} has an error, not changing it: {}",
                            path, e
                        )))
                    },
                }
            }
        },
        Err(_) => Value::Object(Map::new()),
    };
    let installed = is_installed(&settings);
    let command = hook_command(cache_dir);
    let up_to_date = installed && {
        let mut reinstalled = settings.clone();
        install(&mut reinstalled, &command).is_ok() && reinstalled == settings
    };
    match op {
        // hooks that still run the old script (which may go missing), or that miss an event, are
        // replaced once
        SettingsOp::Check if has_old_hooks(&settings) => {
            if let Err(e) = install(&mut settings, &command) {
                return Some(SettingsOutcome::Failed(e));
            }
        },
        SettingsOp::Check => {
            return Some(SettingsOutcome::Done {
                installed,
                message: None,
            })
        },
        SettingsOp::Install if up_to_date => {
            return Some(SettingsOutcome::Done {
                installed,
                message: Some("Claude sessions are tracked already".to_owned()),
            })
        },
        SettingsOp::Uninstall if !installed => {
            return Some(SettingsOutcome::Done {
                installed,
                message: Some("Claude sessions are not tracked".to_owned()),
            })
        },
        SettingsOp::Install => {
            if let Err(e) = install(&mut settings, &command) {
                return Some(SettingsOutcome::Failed(e));
            }
        },
        SettingsOp::Uninstall => uninstall(&mut settings),
    }
    let mut text = match serde_json::to_string_pretty(&settings) {
        Ok(text) => text,
        Err(e) => return Some(SettingsOutcome::Failed(e.to_string())),
    };
    text.push('\n');
    if let Err(e) = fs::write(format!("/cache/{}", SETTINGS_NEW_FILE), text) {
        return Some(SettingsOutcome::Failed(format!(
            "failed to write Claude Code's settings: {}",
            e
        )));
    }
    start_settings_write(op, cache_dir.windows);
    Some(SettingsOutcome::Pending)
}

/// Handles the result of `start_settings_write`, if this is one.
pub fn handle_write_result(
    exit_code: Option<i32>,
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<SettingsOutcome> {
    let op = SettingsOp::from_name(context.get(WRITE_CONTEXT_KEY)?)?;
    let path = fs::read_to_string(format!("/cache/{}", SETTINGS_PATH_FILE)).unwrap_or_default();
    Some(match exit_code {
        Some(0) => SettingsOutcome::Done {
            installed: op != SettingsOp::Uninstall,
            message: Some(match op {
                SettingsOp::Install => format!(
                    "Tracking Claude sessions (hooks in {}) - sessions started from now on",
                    path
                ),
                // (a check that replaced the hooks running the old script)
                SettingsOp::Check => format!(
                    "Updated the hooks that track Claude sessions (in {}) to run Zellij",
                    path
                ),
                SettingsOp::Uninstall => format!(
                    "Stopped tracking Claude sessions (hooks removed from {})",
                    path
                ),
            }),
        },
        Some(3) => SettingsOutcome::Failed(format!(
            "{} changed while it was being updated, try again",
            path
        )),
        _ => SettingsOutcome::Failed(format!(
            "failed to save Claude Code's settings: {}",
            first_line(stderr)
        )),
    })
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("unknown error")
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: u64 = 1_000_000_000;
    const NOW: u64 = 1_791_817_200;

    fn event(time: u64, name: &str, json_rest: &str) -> HookEvent {
        let json = format!(
            r#"{{"session_id":"abc","transcript_path":"C:\\t.jsonl","cwd":"C:\\repo","hook_event_name":"{}"{}}}"#,
            name, json_rest
        );
        let contents = format!(
            "zellij_session main\nzellij_pane 12\ntask_run 7-42\n--\n{}",
            json
        );
        parse_event(&format!("{}-77.evt", time), &contents).unwrap()
    }

    #[test]
    fn fields_are_read_from_json_cut_short() {
        let json = r#"{"session_id": "s1", "prompt": "say \"hi\"\n\u00e9\ud83d\ude00 and {\"cwd\":\"x\"}", "cwd" : "C:\\a", "tool_input": {"cwd": "nested"}, "message": "cut sh"#;
        assert_eq!(json_string_field(json, "session_id").as_deref(), Some("s1"));
        assert_eq!(
            json_string_field(json, "prompt").as_deref(),
            Some("say \"hi\"\né😀 and {\"cwd\":\"x\"}")
        );
        assert_eq!(json_string_field(json, "cwd").as_deref(), Some("C:\\a"));
        assert_eq!(
            json_string_field(json, "message").as_deref(),
            Some("cut sh")
        );
        assert_eq!(json_string_field(json, "tool_name"), None);
        assert_eq!(parse_event("123-4.tmp", "x\n--\n{}"), None);
        let event = event(5 * NS, "PreToolUse", r#","tool_name":"Bash""#);
        assert_eq!(event.zellij_session.as_deref(), Some("main"));
        assert_eq!(event.pane, Some(12));
        assert_eq!(event.tool.as_deref(), Some("Bash"));
        assert_eq!(event.time, 5 * NS);
        assert_eq!(event.title, None);
        let stop = parse_event(
            "6-4.evt",
            "zellij_session main\ntitle OS notification display duration\n--\n\
             {\"session_id\":\"s1\",\"hook_event_name\":\"Stop\"}",
        )
        .unwrap();
        assert_eq!(
            stop.title.as_deref(),
            Some("OS notification display duration")
        );
    }

    #[test]
    fn sessions_whose_process_is_gone_end() {
        let t = NOW * NS;
        let json = r#"{"session_id":"abc","hook_event_name":"SessionStart"}"#;
        let with_process = parse_event(
            &format!("{}-77.evt", t),
            &format!(
                "zellij_session \nzellij_pane \ntask_run \nprocess 4242 1791817000\n--\n{}",
                json
            ),
        )
        .unwrap();
        assert_eq!(with_process.process, Some((4242, 1791817000)));
        let mut sessions = vec![];
        apply(&mut sessions, &with_process);
        // tool calls do not tell the process: it is kept
        apply(
            &mut sessions,
            &event(t + 1, "PreToolUse", r#","tool_name":"Bash""#),
        );
        assert_eq!(sessions[0].process, Some((4242, 1791817000)));
        // saved and read back
        assert_eq!(from_kdl(&to_kdl(&sessions)).unwrap(), sessions);
        assert_eq!(
            parse_gone_processes("gone 4242:1791817000\r\ngone x:1\nsomething else\n"),
            vec![(4242, 1791817000)]
        );
        // another process (eg. the pid was reused) ends nothing
        assert!(!end_gone_processes(&mut sessions, &[(4242, 5)], NOW));
        assert!(sessions[0].is_live());
        assert!(end_gone_processes(
            &mut sessions,
            &[(4242, 1791817000)],
            NOW + 60
        ));
        assert_eq!(
            sessions[0].state,
            SessionState::Ended(Some("process exited".to_owned()))
        );
        // ended sessions are not checked again
        assert!(!end_gone_processes(
            &mut sessions,
            &[(4242, 1791817000)],
            NOW + 120
        ));
    }

    #[test]
    fn why_a_session_ended_or_failed_is_kept() {
        let t = NOW * NS;
        let mut sessions = vec![];
        apply(
            &mut sessions,
            &event(t, "UserPromptSubmit", r#","prompt":"go""#),
        );
        // applying an event again (they are read on every check for a while) changes nothing
        let again = event(t, "UserPromptSubmit", r#","prompt":"go""#);
        assert!(!apply(&mut sessions, &again));
        let failure = event(
            t + 1,
            "StopFailure",
            r#","error":"rate_limit","error_details":"429\nToo many requests","last_assistant_message":"{\"error\":\"no\"}""#,
        );
        assert_eq!(
            failure.error.as_deref(),
            Some("rate_limit: 429 Too many requests")
        );
        apply(&mut sessions, &failure);
        assert_eq!(
            sessions[0].outcome().as_deref(),
            Some("API error (rate_limit: 429 Too many requests)")
        );
        // other events' errors (eg. a tool's) are not taken for it
        let tool = event(t + 2, "PostToolUse", r#","error":"tool failed""#);
        assert_eq!(tool.error, None);
        apply(&mut sessions, &event(t + 3, "Stop", ""));
        assert_eq!(sessions[0].outcome(), None);
        apply(
            &mut sessions,
            &event(t + 4, "SessionEnd", r#","reason":"prompt_input_exit""#),
        );
        assert_eq!(sessions[0].outcome().as_deref(), Some("ended: exited"));
        end(&mut sessions, "abc", "process exited", NOW + 10);
        assert!(sessions[0]
            .outcome()
            .unwrap()
            .starts_with("ended: Claude exited without ending the session"));
        // (an ended session's events, read again, do not bring it back)
        assert!(!apply(&mut sessions, &event(t + 3, "Stop", "")));
    }

    #[test]
    fn sessions_that_went_quiet_are_taken_to_be_gone() {
        let session = |id: &str, state: SessionState, pane: Option<u32>, process| Session {
            id: id.to_owned(),
            cwd: String::new(),
            zellij_session: pane.map(|_| "main".to_owned()),
            pane,
            state,
            activity: None,
            first_prompt: Some("p".to_owned()),
            last_prompt: None,
            claude_title: None,
            started: NOW,
            updated: NOW,
            last_event: NOW * NS,
            transcript: None,
            task_run: None,
            process,
        };
        let sessions = vec![
            session("working", SessionState::Working, None, None),
            session("working-in-pane", SessionState::Working, Some(3), None),
            session("idle", SessionState::Idle, None, None),
            session("idle-in-pane", SessionState::Idle, Some(4), None),
            session("needs-input", SessionState::NeedsInput, None, None),
            // its process is checked instead
            session("known", SessionState::Working, None, Some((1, 2))),
            session("ended", SessionState::Ended(None), None, None),
        ];
        let ids = |now: u64| -> Vec<String> {
            quiet_sessions(&sessions, now)
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        };
        assert!(ids(NOW + 3600).is_empty());
        assert_eq!(
            ids(NOW + WORKING_WITHOUT_EVENTS_SECONDS + 1),
            vec!["working", "working-in-pane"]
        );
        assert_eq!(
            ids(NOW + QUIET_WITHOUT_EVENTS_SECONDS + 1),
            vec!["working", "working-in-pane", "idle", "needs-input"]
        );
    }

    #[test]
    fn sessions_the_user_interrupted_become_idle() {
        let session = |id: &str, state: SessionState| Session {
            id: id.to_owned(),
            cwd: String::new(),
            zellij_session: None,
            pane: None,
            state,
            activity: Some("Bash".to_owned()),
            first_prompt: Some("p".to_owned()),
            last_prompt: None,
            claude_title: None,
            started: NOW,
            updated: NOW,
            last_event: NOW * NS,
            transcript: Some(format!("C:\\t\\{}.jsonl", id)),
            task_run: None,
            process: None,
        };
        let mut sessions = vec![
            session("working", SessionState::Working),
            session("asking", SessionState::NeedsInput),
            // its next prompt came after the interruption
            session("went-on", SessionState::Working),
            session("idle", SessionState::Ended(None)),
        ];
        let output = format!(
            "interrupted {} C:\\t\\working.jsonl\r\ninterrupted {} C:\\t\\asking.jsonl\n\
             interrupted {} C:\\t\\went-on.jsonl\ninterrupted {} C:\\t\\idle.jsonl\nother line\n",
            (NOW + 5) * NS,
            (NOW + 6) * NS,
            NOW * NS - 1,
            (NOW + 5) * NS
        );
        let interrupts = parse_interrupts(&output);
        assert_eq!(interrupts.len(), 4);
        assert_eq!(
            interrupts[0],
            ((NOW + 5) * NS, "C:\\t\\working.jsonl".to_owned())
        );
        assert!(mark_interrupted(&mut sessions, &interrupts));
        assert_eq!(sessions[0].state, SessionState::Idle);
        assert_eq!(sessions[0].activity.as_deref(), Some(INTERRUPTED_ACTIVITY));
        assert_eq!(sessions[0].last_event, (NOW + 5) * NS);
        assert_eq!(sessions[0].updated, NOW + 5);
        assert_eq!(sessions[1].state, SessionState::Idle);
        assert_eq!(sessions[2].state, SessionState::Working);
        assert_eq!(sessions[3].state, SessionState::Ended(None));
        // once only, and the events that came before it do not undo it
        assert!(!mark_interrupted(&mut sessions, &interrupts));
        let before = event(NOW * NS + 1, "PostToolUse", "");
        let mut working = vec![sessions[0].clone()];
        working[0].id = "abc".to_owned();
        assert!(!apply(&mut working, &before));
        assert_eq!(working[0].state, SessionState::Idle);
        let next = event((NOW + 9) * NS, "UserPromptSubmit", r#","prompt":"go on""#);
        assert!(apply(&mut working, &next));
        assert_eq!(working[0].state, SessionState::Working);
    }

    #[test]
    fn sessions_follow_their_events() {
        let mut sessions = vec![];
        let t = NOW * NS;
        apply(
            &mut sessions,
            &event(t, "SessionStart", r#","source":"startup""#),
        );
        assert_eq!(sessions[0].state, SessionState::Idle);
        assert_eq!(sessions[0].pane, Some(12));
        apply(
            &mut sessions,
            &event(t + 1, "UserPromptSubmit", r#","prompt":"fix  the\nbug""#),
        );
        apply(
            &mut sessions,
            &event(t + 3, "PreToolUse", r#","tool_name":"Bash""#),
        );
        assert_eq!(sessions[0].state, SessionState::Working);
        assert_eq!(sessions[0].activity.as_deref(), Some("Bash"));
        // an earlier event that arrived late changes nothing
        assert!(!apply(&mut sessions, &event(t + 2, "Stop", "")));
        apply(
            &mut sessions,
            &event(
                t + 4,
                "Notification",
                r#","notification_type":"permission_prompt","message":"Claude needs your permission to use Bash""#,
            ),
        );
        assert_eq!(sessions[0].state, SessionState::NeedsInput);
        apply(
            &mut sessions,
            &event(t + 5, "PostToolUse", r#","tool_name":"Bash""#),
        );
        assert_eq!(sessions[0].state, SessionState::Working);
        apply(
            &mut sessions,
            &event(t + 6, "PreToolUse", r#","tool_name":"AskUserQuestion""#),
        );
        assert_eq!(sessions[0].activity.as_deref(), Some("question"));
        apply(&mut sessions, &event(t + 7, "Stop", ""));
        // idle notifications do not count as needing input
        apply(
            &mut sessions,
            &event(
                t + 8,
                "Notification",
                r#","notification_type":"idle_prompt""#,
            ),
        );
        assert_eq!(sessions[0].state, SessionState::Idle);
        apply(
            &mut sessions,
            &event(t + 9, "UserPromptSubmit", r#","prompt":"and the tests""#),
        );
        assert_eq!(sessions[0].title(), "fix the bug");
        assert_eq!(sessions[0].last_prompt.as_deref(), Some("and the tests"));
        // once Claude Code gave the session a title (told when a turn ends), it is shown instead
        apply(
            &mut sessions,
            &HookEvent {
                title: Some("Fix the login bug".to_owned()),
                ..event(t + 10, "Stop", "")
            },
        );
        assert_eq!(sessions[0].title(), "Fix the login bug");
        // and kept when a turn ends without one
        apply(&mut sessions, &event(t + 11, "Stop", ""));
        assert_eq!(sessions[0].title(), "Fix the login bug");
        apply(
            &mut sessions,
            &event(t + 12, "SessionEnd", r#","reason":"exit""#),
        );
        assert_eq!(sessions[0].transcript.as_deref(), Some("C:\\t.jsonl"));
        assert_eq!(
            sessions[0].state,
            SessionState::Ended(Some("exit".to_owned()))
        );
        assert_eq!(from_kdl(&to_kdl(&sessions)), Ok(sessions.clone()));
        // kept while worth listing
        prune(&mut sessions, NOW + 60);
        assert_eq!(sessions.len(), 1);
        prune(&mut sessions, NOW + FORGET_ENDED_AFTER_SECONDS + 1);
        assert!(sessions.is_empty());
        // a session that ended without a prompt (eg. `claude -p /usage`) is forgotten right away
        apply(&mut sessions, &event(t, "SessionStart", ""));
        apply(&mut sessions, &event(t + 1, "SessionEnd", ""));
        prune(&mut sessions, NOW);
        assert!(sessions.is_empty());
    }

    #[test]
    fn tokens_are_priced_by_model() {
        let tokens = |model: &str| ModelTokens {
            model: model.to_owned(),
            input: 1_000_000,
            cache_write_5m: 1_000_000,
            cache_write_1h: 1_000_000,
            cache_read: 1_000_000,
            output: 1_000_000,
        };
        // 4 + 5 + 8 + 0.2 + 20
        assert_eq!(tokens("claude-opus-5-5").cost(), Some(37.2));
        assert_eq!(tokens("claude-opus-5-5[1m]").cost(), Some(37.2));
        assert_eq!(tokens("claude-opus-5-5/fast").cost(), Some(74.4));
        // 5 + 6.25 + 10 + 0.5 + 25
        assert_eq!(tokens("claude-opus-5").cost(), Some(46.75));
        assert_eq!(tokens("claude-opus-4-1-20250805").cost(), Some(140.25));
        assert_eq!(tokens("claude-sonnet-4-5-20250929").cost(), Some(28.05));
        // (Codex: GPT-5's prices) 1.25 + 1.5625 + 2.5 + 0.125 + 10
        assert_eq!(tokens("gpt-5.3-codex").cost(), Some(15.4375));
        assert_eq!(tokens("gemini-3").cost(), None);
        let stats = SessionStats {
            models: vec![tokens("claude-haiku-4-5"), tokens("unknown")],
            lines_added: 1,
            lines_removed: 0,
            transcript: None,
        };
        let parsed = parse_stats(
            "transcript C:\\a b\\s.jsonl\r\nlines 12 3\nmodel x/fast 0 0 0 0 7\nmodel claude-opus-5-5 1 2 3 4 5\n",
        );
        assert_eq!(parsed.transcript.as_deref(), Some("C:\\a b\\s.jsonl"));
        assert_eq!((parsed.lines_added, parsed.lines_removed), (12, 3));
        // the most used first
        assert_eq!(parsed.models[0].model, "claude-opus-5-5");
        assert_eq!(parsed.models[0].cache_read, 4);
        // (the unknown model is left out of the cost, which is then a lower bound)
        let (cost, complete) = stats.cost();
        assert_eq!(((cost * 100.0).round(), complete), (935.0, false));
        assert_eq!(
            (stats.tokens_in(), stats.tokens_out()),
            (8_000_000, 2_000_000)
        );
        assert_eq!(format_count(950), "950");
        assert_eq!(format_count(1_250), "1.2k");
        assert_eq!(format_count(45_600), "45k");
    }

    #[test]
    fn hooks_install_and_uninstall_cleanly() {
        let original: Value = serde_json::from_str(
            r#"{"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"notify.sh"}]}]},"zeta":1}"#,
        )
        .unwrap();
        let mut settings = original.clone();
        assert!(!is_installed(&settings));
        let cache_dir = HostCacheDir {
            path: "C:\\Users\\me\\cache\\".to_owned(),
            windows: true,
        };
        let command = hook_command(&cache_dir);
        assert_eq!(
            command,
            "zellij --claude-session-hook \"C:\\Users\\me\\cache\""
        );
        install(&mut settings, &command).unwrap();
        assert!(is_installed(&settings));
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(
            settings["hooks"]["SessionEnd"][0]["hooks"][0]["async"],
            true
        );
        // the order of the keys is kept
        let keys: Vec<&String> = settings.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["model", "hooks", "zeta"]);
        // installing again replaces them
        let installed = settings.clone();
        install(&mut settings, &command).unwrap();
        assert_eq!(settings, installed);
        uninstall(&mut settings);
        assert_eq!(settings, original);
        assert!(!has_old_hooks(&settings));
        // hooks that run the old script are ours too, and are replaced
        let mut empty = json!({});
        install(&mut empty, "sh x/zellij_claude_session_hook.sh").unwrap();
        assert!(is_installed(&empty) && has_old_hooks(&empty));
        install(&mut empty, &command).unwrap();
        assert!(!has_old_hooks(&empty));
        assert_eq!(empty["hooks"]["Stop"].as_array().unwrap().len(), 1);
        // installed before an event was hooked
        let mut older = empty.clone();
        older["hooks"]
            .as_object_mut()
            .unwrap()
            .remove("StopFailure");
        assert!(has_old_hooks(&older));
        install(&mut older, &command).unwrap();
        assert_eq!(older, empty);
        uninstall(&mut empty);
        assert_eq!(empty, json!({}));
        assert!(install(&mut json!([]), "x").is_err());
    }
}
