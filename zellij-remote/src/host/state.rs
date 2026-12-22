//! The AI tasks and Claude sessions as the command palette keeps them in its cache folder
//! (`ai_tasks.kdl`, `claude_sessions.kdl`; see `tasks` and `claude_sessions` in the palette, which
//! define the format), and the state sent to devices (see remote/docs/PROTOCOL.md).
//!
//! Tasks are changed in place in the KDL document, so that what the bridge does not know about
//! (eg. fields a newer palette added) is kept. Like the palette, it reads the file again right
//! before changing it, and replaces it in one go.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use kdl::{KdlDocument, KdlEntry, KdlNode, KdlValue};
use serde::Deserialize;
use serde_json::{json, Value};

pub const TASKS_FILE: &str = "ai_tasks.kdl";
pub const SESSIONS_FILE: &str = "claude_sessions.kdl";
const DEFAULT_AGENT: &str = "claude";
/// As in the palette: a scheduled task due longer ago than this is not run automatically.
const MISSED_AFTER_SECONDS: u64 = 10 * 60;
/// How much of a prompt goes into the state (the apps show the start of it).
const MAX_PROMPT_CHARS: usize = 2000;
const MAX_TITLE_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Task {
    pub id: u64,
    pub prompt: String,
    pub cwd: String,
    pub agent: String,
    pub at: Option<u64>,
    pub usage_below: Option<u8>,
    pub last_run: Option<u64>,
    pub last_session: Option<String>,
    pub last_pane: Option<u32>,
    pub run_status: Option<String>,
    pub exit_code: Option<i32>,
    pub run_updated: Option<u64>,
    pub finished_before: bool,
    pub notify_every_turn: bool,
}

impl Task {
    fn is_pending(&self, now: u64) -> bool {
        match self.at {
            Some(at) => at <= now && self.last_run.map_or(true, |run| run < at),
            None => false,
        }
    }

    /// What the apps show it as.
    pub fn state(&self, now: u64) -> &'static str {
        match self.run_status.as_deref() {
            Some("running") => return "running",
            Some("done" | "failed") => return "idle",
            _ => {},
        }
        if self.is_pending(now) {
            if self.usage_below.is_some() {
                return "waiting_usage";
            }
            let missed = self.at.map_or(false, |at| at + MISSED_AFTER_SECONDS < now);
            return if missed { "missed" } else { "scheduled" };
        }
        if self.at.map_or(false, |at| at > now) {
            return if self.usage_below.is_some() {
                "waiting_usage"
            } else {
                "scheduled"
            };
        }
        if self.run_status.is_some() || self.last_run.is_some() {
            "ended"
        } else {
            "not_started"
        }
    }

    /// The name of the tab it runs in, which is what notifications call it.
    pub fn short_name(&self) -> String {
        let line = self.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.chars().count() > 60 {
            format!("{}…", line.chars().take(59).collect::<String>())
        } else {
            line
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Session {
    pub id: String,
    pub cwd: String,
    pub zellij_session: Option<String>,
    pub pane: Option<u32>,
    pub state: String,
    pub end_reason: Option<String>,
    pub activity: Option<String>,
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    pub started: u64,
    pub updated: u64,
    pub transcript: Option<String>,
    pub task_run: Option<(u64, u64)>,
    /// The process of a running Claude whose console can be typed into (see `console_input`)
    pub console_pid: Option<u32>,
}

impl Session {
    pub fn is_live(&self) -> bool {
        self.state != "ended"
    }

    /// Where a message to it is typed: its Zellij pane, else the console of the terminal it runs
    /// in (on Windows, see `console_input`), else nowhere.
    pub fn input(&self) -> Option<SessionInput<'_>> {
        if !self.is_live() {
            return None;
        }
        match (&self.zellij_session, self.pane, self.console_pid) {
            (Some(session), Some(pane), _) => Some(SessionInput::Pane(session, pane)),
            (_, _, Some(pid)) if cfg!(windows) => Some(SessionInput::Console(pid)),
            _ => None,
        }
    }
}

/// Where a message to a session is typed (see `Session::input`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionInput<'a> {
    Pane(&'a str, u32),
    Console(u32),
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// An id unique across sessions, like the palette's (the creation time, in nanoseconds).
pub fn new_task_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64)
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn parse_document(text: &str, path: &Path) -> Result<KdlDocument> {
    text.parse()
        .map_err(|e| anyhow!("{} has an error: {}", path.display(), e))
}

fn text(children: &KdlDocument, key: &str) -> Option<String> {
    children
        .get_arg(key)
        .and_then(|value| value.as_string())
        .map(str::to_owned)
}

fn number(children: &KdlDocument, key: &str) -> Option<u64> {
    children
        .get_arg(key)
        .and_then(|value| value.as_i64())
        .map(|n| n as u64)
}

fn flag(children: &KdlDocument, key: &str) -> bool {
    children
        .get_arg(key)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

fn task_id_of(node: &KdlNode) -> Option<u64> {
    if node.name().value() != "task" {
        return None;
    }
    node.entries()
        .first()
        .and_then(|entry| entry.value().as_i64())
        .map(|id| id as u64)
}

pub fn parse_tasks(document: &KdlDocument) -> Vec<Task> {
    let mut tasks = vec![];
    for node in document.nodes() {
        let (Some(id), Some(children)) = (task_id_of(node), node.children()) else {
            continue;
        };
        tasks.push(Task {
            id,
            prompt: text(children, "prompt").unwrap_or_default(),
            cwd: text(children, "cwd").unwrap_or_default(),
            agent: text(children, "agent").unwrap_or_else(|| DEFAULT_AGENT.to_owned()),
            at: number(children, "at"),
            usage_below: number(children, "usage_below").map(|n| n.min(100) as u8),
            last_run: number(children, "last_run"),
            last_session: text(children, "last_session"),
            last_pane: number(children, "last_pane").map(|n| n as u32),
            run_status: text(children, "run_status"),
            exit_code: children
                .get_arg("run_exit_code")
                .and_then(|value| value.as_i64())
                .map(|code| code as i32),
            run_updated: number(children, "run_updated"),
            finished_before: flag(children, "finished_before"),
            notify_every_turn: flag(children, "notify_every_turn"),
        });
    }
    tasks
}

pub fn parse_sessions(document: &KdlDocument) -> Vec<Session> {
    let mut sessions = vec![];
    for node in document.nodes() {
        if node.name().value() != "session" {
            continue;
        }
        let Some(id) = node
            .entries()
            .first()
            .and_then(|entry| entry.value().as_string())
        else {
            continue;
        };
        let Some(children) = node.children() else {
            continue;
        };
        sessions.push(Session {
            id: id.to_owned(),
            cwd: text(children, "cwd").unwrap_or_default(),
            zellij_session: text(children, "zellij_session"),
            pane: number(children, "pane").map(|n| n as u32),
            state: text(children, "state").unwrap_or_else(|| "idle".to_owned()),
            end_reason: text(children, "end_reason"),
            activity: text(children, "activity"),
            first_prompt: text(children, "first_prompt"),
            last_prompt: text(children, "last_prompt"),
            started: number(children, "started").unwrap_or(0),
            updated: number(children, "updated").unwrap_or(0),
            transcript: text(children, "transcript"),
            task_run: children.get("task_run").and_then(|node| {
                let n = |i: usize| Some(node.entries().get(i)?.value().as_i64()? as u64);
                Some((n(0)?, n(1)?))
            }),
            console_pid: None,
        });
    }
    sessions
}

/// The palette's files, read from its cache folder.
pub struct Files {
    pub cache_dir: PathBuf,
}

impl Files {
    fn tasks_path(&self) -> PathBuf {
        self.cache_dir.join(TASKS_FILE)
    }

    pub fn load_tasks(&self) -> Result<Vec<Task>> {
        let path = self.tasks_path();
        match read_optional(&path)? {
            Some(text) => Ok(parse_tasks(&parse_document(&text, &path)?)),
            None => Ok(vec![]),
        }
    }

    pub fn load_sessions(&self) -> Result<Vec<Session>> {
        let path = self.cache_dir.join(SESSIONS_FILE);
        match read_optional(&path)? {
            Some(text) => Ok(parse_sessions(&parse_document(&text, &path)?)),
            None => Ok(vec![]),
        }
    }

    /// When the files last changed, to tell whether to read them again.
    pub fn modified(&self) -> (Option<SystemTime>, Option<SystemTime>) {
        let modified = |name: &str| {
            fs::metadata(self.cache_dir.join(name))
                .and_then(|m| m.modified())
                .ok()
        };
        (modified(TASKS_FILE), modified(SESSIONS_FILE))
    }

    /// Changes the tasks file as it is on disk. Nothing is saved if it cannot be read (eg. it was
    /// edited by hand and has a mistake), so that the tasks in it are not lost.
    pub fn update_tasks<T>(&self, change: impl FnOnce(&mut KdlDocument) -> Result<T>) -> Result<T> {
        let path = self.tasks_path();
        let mut document = match read_optional(&path)? {
            Some(text) => parse_document(&text, &path)?,
            None => "// AI tasks of the Zellij command palette\n"
                .parse()
                .expect("a comment is a valid document"),
        };
        let result = change(&mut document)?;
        fs::create_dir_all(&self.cache_dir)?;
        // (not the palette's temporary file, which it may be writing right now)
        let temporary = self.cache_dir.join(format!("{}.bridge.tmp", TASKS_FILE));
        fs::write(&temporary, document.to_string())
            .and_then(|_| fs::rename(&temporary, &path))
            .with_context(|| format!("failed to save {}", path.display()))?;
        Ok(result)
    }
}

/// What a device may set on a task (see `task.upsert`).
#[derive(Debug, Clone, Deserialize)]
pub struct TaskInput {
    #[serde(default)]
    pub id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub at: Option<u64>,
    #[serde(default)]
    pub usage_below: Option<u8>,
    #[serde(default)]
    pub notify_every_turn: bool,
}

fn task_node_mut(document: &mut KdlDocument, id: u64) -> Option<&mut KdlNode> {
    document
        .nodes_mut()
        .iter_mut()
        .find(|node| task_id_of(node) == Some(id))
}

/// Sets (or with `None`, removes) a field of a task.
fn set_field(node: &mut KdlNode, key: &str, value: Option<KdlValue>) {
    let children = node.ensure_children();
    children
        .nodes_mut()
        .retain(|child| child.name().value() != key);
    if let Some(value) = value {
        let mut child = KdlNode::new(key);
        child.push(KdlEntry::new(value));
        children.nodes_mut().push(child);
    }
}

fn string(value: &str) -> Option<KdlValue> {
    Some(KdlValue::String(value.to_owned()))
}

fn int(value: u64) -> Option<KdlValue> {
    Some(KdlValue::Base10(value as i64))
}

/// Adds the task, or changes the one with its id (keeping how it ran). Returns its id.
pub fn upsert_task(document: &mut KdlDocument, input: &TaskInput, home: &str) -> Result<u64> {
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        bail!("the prompt is empty");
    }
    if input.usage_below.map_or(false, |below| below > 100) {
        bail!("usage_below is a percentage");
    }
    let id = match &input.id {
        Some(id) => id.parse::<u64>().map_err(|_| anyhow!("invalid task id"))?,
        None => new_task_id(),
    };
    if task_node_mut(document, id).is_none() {
        if input.id.is_some() {
            bail!("no such task");
        }
        let mut node = KdlNode::new("task");
        node.push(KdlEntry::new(KdlValue::Base10(id as i64)));
        node.ensure_children();
        document.nodes_mut().push(node);
    }
    let node = task_node_mut(document, id).expect("just added");
    let cwd = input
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .unwrap_or(home);
    let agent = input
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
        .unwrap_or(DEFAULT_AGENT);
    set_field(node, "prompt", string(prompt));
    set_field(node, "cwd", string(cwd));
    set_field(node, "agent", string(agent));
    set_field(node, "at", input.at.and_then(int));
    set_field(
        node,
        "usage_below",
        input.usage_below.and_then(|below| int(below as u64)),
    );
    set_field(
        node,
        "notify_every_turn",
        input.notify_every_turn.then_some(KdlValue::Bool(true)),
    );
    document.fmt();
    Ok(id)
}

pub fn delete_task(document: &mut KdlDocument, id: u64) -> Result<()> {
    let before = document.nodes().len();
    document
        .nodes_mut()
        .retain(|node| task_id_of(node) != Some(id));
    if document.nodes().len() == before {
        bail!("no such task");
    }
    Ok(())
}

/// Makes the task due now, so that the palette of a running Zellij session runs it on its next
/// check (with the hooks that report how it goes, which only the palette knows how to set up). A
/// task waiting for usage stops waiting.
pub fn run_task_now(document: &mut KdlDocument, id: u64, now: u64) -> Result<()> {
    let node = task_node_mut(document, id).ok_or_else(|| anyhow!("no such task"))?;
    let children = node.ensure_children();
    let last_run = number(children, "last_run");
    // (a run is due when it was scheduled after the last one)
    let at = last_run.map_or(now, |run| now.max(run + 1));
    set_field(node, "at", int(at));
    set_field(node, "usage_below", None);
    document.fmt();
    Ok(())
}

/// Titles of Claude sessions, read from their transcripts (as Claude Code shows them: the one the
/// session was renamed to, else the last one it made up), read again only when a session changed.
#[derive(Default)]
pub struct Titles {
    known: HashMap<String, (u64, Option<String>)>,
}

impl Titles {
    pub fn get(&mut self, session: &Session) -> Option<String> {
        let transcript = session.transcript.as_deref()?;
        if let Some((updated, title)) = self.known.get(&session.id) {
            if *updated == session.updated {
                return title.clone();
            }
        }
        let title = session_title(Path::new(transcript));
        self.known
            .insert(session.id.clone(), (session.updated, title.clone()));
        title
    }

    pub fn forget_others(&mut self, sessions: &[Session]) {
        self.known
            .retain(|id, _| sessions.iter().any(|session| &session.id == id));
    }
}

fn session_title(transcript: &Path) -> Option<String> {
    let mut reader = io::BufReader::new(fs::File::open(transcript).ok()?);
    let (mut custom, mut generated) = (None, None);
    let mut line = vec![];
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {},
        }
        // (the type comes first, so that the other entries are not parsed)
        let (slot, key) = if line.starts_with(br#"{"type":"custom-title""#) {
            (&mut custom, "customTitle")
        } else if line.starts_with(br#"{"type":"ai-title""#) {
            (&mut generated, "aiTitle")
        } else {
            continue;
        };
        let Ok(entry) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        if let Some(title) = entry.get(key).and_then(|t| t.as_str()) {
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            if !title.is_empty() {
                *slot = Some(title.chars().take(MAX_TITLE_CHARS).collect());
            }
        }
    }
    custom.or(generated)
}

fn clip(text: &Option<String>) -> Value {
    match text {
        Some(text) => Value::String(text.chars().take(MAX_PROMPT_CHARS).collect()),
        None => Value::Null,
    }
}

/// The state sent to devices (see remote/docs/PROTOCOL.md).
pub fn state_json(
    host: &Value,
    tasks: &[Task],
    sessions: &[Session],
    titles: &mut Titles,
    now: u64,
) -> Value {
    let tasks: Vec<Value> = tasks
        .iter()
        .map(|task| {
            let session = sessions.iter().find(|session| {
                session.task_run.map(|(id, _)| id) == Some(task.id)
                    && session.task_run.map(|(_, run)| run) == task.last_run
            });
            json!({
                "id": task.id.to_string(),
                "prompt": clip(&Some(task.prompt.clone())),
                "cwd": task.cwd,
                "agent": task.agent,
                "at": task.at,
                "usage_below": task.usage_below,
                "notify_every_turn": task.notify_every_turn,
                "last_run": task.last_run,
                "last_session": task.last_session,
                "last_pane": task.last_pane,
                "run_status": task.run_status,
                "exit_code": task.exit_code,
                "run_updated": task.run_updated,
                "state": task.state(now),
                "session_id": session.map(|session| session.id.clone()),
            })
        })
        .collect();
    let sessions: Vec<Value> = sessions
        .iter()
        .map(|session| {
            json!({
                "id": session.id,
                "cwd": session.cwd,
                "title": titles.get(session),
                "zellij_session": session.zellij_session,
                "pane": session.pane,
                // (not in a Zellij pane, but what is sent is typed into its terminal)
                "console": matches!(session.input(), Some(SessionInput::Console(_))),
                "state": session.state,
                "end_reason": session.end_reason,
                "activity": session.activity,
                "first_prompt": clip(&session.first_prompt),
                "last_prompt": clip(&session.last_prompt),
                "started": session.started,
                "updated": session.updated,
                "task_id": session.task_run.map(|(id, _)| id.to_string()),
            })
        })
        .collect();
    json!({
        "host": host,
        "updated": now,
        "tasks": tasks,
        "sessions": sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PALETTE_TASKS: &str = r#"// AI tasks of the Zellij command palette
task 1791794274625615800 {
    prompt "wefwefwef"
    cwd "C:\\Users\\tests\\source\\repos\\zellij\\"
    agent "claude"
}
task 1791795934932343100 {
    prompt "asdas\nasd"
    cwd "/src"
    agent "claude"
    at 1791969300
    last_run 1791969301
    last_session "wise-cactus"
    last_pane 12
    run_status "exited"
    run_exit_code 1
    run_updated 1791969400
    finished_before true
    future_field "kept"
}
"#;

    fn document(text: &str) -> KdlDocument {
        text.parse().unwrap()
    }

    #[test]
    fn tasks_are_read_as_the_palette_writes_them() {
        let tasks = parse_tasks(&document(PALETTE_TASKS));
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, 1791794274625615800);
        assert_eq!(tasks[0].cwd, "C:\\Users\\tests\\source\\repos\\zellij\\");
        assert_eq!(tasks[0].state(1791969000), "not_started");
        let task = &tasks[1];
        assert_eq!(task.prompt, "asdas\nasd");
        assert_eq!(task.run_status.as_deref(), Some("exited"));
        assert_eq!(task.exit_code, Some(1));
        assert_eq!(task.last_pane, Some(12));
        assert!(task.finished_before);
        assert_eq!(task.state(1791969500), "ended");
    }

    #[test]
    fn the_state_of_a_task_follows_its_schedule_and_runs() {
        let task = |at, usage_below, last_run, run_status: Option<&str>| Task {
            at,
            usage_below,
            last_run,
            run_status: run_status.map(str::to_owned),
            ..Default::default()
        };
        let now = 10_000;
        assert_eq!(task(Some(11_000), None, None, None).state(now), "scheduled");
        assert_eq!(task(Some(9_900), None, None, None).state(now), "scheduled");
        assert_eq!(task(Some(1_000), None, None, None).state(now), "missed");
        assert_eq!(
            task(Some(1_000), Some(50), None, None).state(now),
            "waiting_usage"
        );
        assert_eq!(
            task(Some(1_000), None, Some(1_001), Some("running")).state(now),
            "running"
        );
        assert_eq!(
            task(Some(1_000), None, Some(1_001), Some("done")).state(now),
            "idle"
        );
        assert_eq!(
            task(Some(1_000), None, Some(1_001), Some("exited")).state(now),
            "ended"
        );
    }

    #[test]
    fn tasks_are_changed_in_place() {
        let mut doc = document(PALETTE_TASKS);
        // a change keeps how it ran, and what the bridge does not know about
        let input = TaskInput {
            id: Some("1791795934932343100".to_owned()),
            prompt: "  Fix \"the\" bug  ".to_owned(),
            cwd: None,
            agent: None,
            at: Some(1791999999),
            usage_below: Some(40),
            notify_every_turn: true,
        };
        assert_eq!(
            upsert_task(&mut doc, &input, "/home/me").unwrap(),
            1791795934932343100
        );
        let reparsed = document(&doc.to_string());
        let task = parse_tasks(&reparsed)[1].clone();
        assert_eq!(task.prompt, "Fix \"the\" bug");
        assert_eq!(task.cwd, "/home/me");
        assert_eq!(task.at, Some(1791999999));
        assert_eq!(task.usage_below, Some(40));
        assert!(task.notify_every_turn);
        assert_eq!(task.last_run, Some(1791969301));
        assert_eq!(task.exit_code, Some(1));
        assert!(doc.to_string().contains("future_field \"kept\""));

        // clearing the schedule
        let input = TaskInput {
            at: None,
            usage_below: None,
            notify_every_turn: false,
            ..input
        };
        upsert_task(&mut doc, &input, "/home/me").unwrap();
        let task = parse_tasks(&document(&doc.to_string()))[1].clone();
        assert_eq!((task.at, task.usage_below), (None, None));
        assert!(!task.notify_every_turn);

        // a new task
        let input = TaskInput {
            id: None,
            prompt: "new one".to_owned(),
            cwd: Some("/src".to_owned()),
            agent: Some("claude --model opus".to_owned()),
            at: None,
            usage_below: None,
            notify_every_turn: false,
        };
        let id = upsert_task(&mut doc, &input, "/home/me").unwrap();
        let tasks = parse_tasks(&document(&doc.to_string()));
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[2].id, id);
        assert_eq!(tasks[2].agent, "claude --model opus");

        // a task that is not there
        let input = TaskInput {
            id: Some("5".to_owned()),
            ..input
        };
        assert!(upsert_task(&mut doc, &input, "/").is_err());
        assert!(delete_task(&mut doc, 5).is_err());
        delete_task(&mut doc, id).unwrap();
        assert_eq!(parse_tasks(&document(&doc.to_string())).len(), 2);
    }

    #[test]
    fn running_a_task_now_makes_it_due() {
        let mut doc = document(PALETTE_TASKS);
        run_task_now(&mut doc, 1791794274625615800, 1792000000).unwrap();
        let tasks = parse_tasks(&document(&doc.to_string()));
        assert_eq!(tasks[0].at, Some(1792000000));
        assert_eq!(tasks[0].state(1792000005), "scheduled");
        // the same second as its last run: one second later
        run_task_now(&mut doc, 1791795934932343100, 1791969301).unwrap();
        let tasks = parse_tasks(&document(&doc.to_string()));
        assert_eq!(tasks[1].at, Some(1791969302));
        assert!(run_task_now(&mut doc, 1, 0).is_err());
    }

    #[test]
    fn the_tasks_file_is_created_and_updated() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-state-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let files = Files {
            cache_dir: dir.clone(),
        };
        assert!(files.load_tasks().unwrap().is_empty());
        let input = TaskInput {
            id: None,
            prompt: "hello".to_owned(),
            cwd: Some("/x".to_owned()),
            agent: None,
            at: Some(5),
            usage_below: None,
            notify_every_turn: false,
        };
        let id = files
            .update_tasks(|doc| upsert_task(doc, &input, "/"))
            .unwrap();
        let tasks = files.load_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, id);
        assert_eq!(tasks[0].agent, "claude");
        // a file with a mistake is left alone
        fs::write(dir.join(TASKS_FILE), "task {").unwrap();
        assert!(files
            .update_tasks(|doc| upsert_task(doc, &input, "/"))
            .is_err());
        assert_eq!(fs::read_to_string(dir.join(TASKS_FILE)).unwrap(), "task {");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_state_links_tasks_and_sessions() {
        let tasks = parse_tasks(&document(PALETTE_TASKS));
        let sessions = parse_sessions(&document(
            r#"session "abc" {
    cwd "/src"
    zellij_session "wise-cactus"
    pane 12
    state "needs_input"
    activity "Bash"
    first_prompt "asdas"
    started 1
    updated 2
    last_event 3
    task_run 1791795934932343100 1791969301
}
"#,
        ));
        assert_eq!(
            sessions[0].task_run,
            Some((1791795934932343100, 1791969301))
        );
        let state = state_json(
            &json!({"name": "desk"}),
            &tasks,
            &sessions,
            &mut Titles::default(),
            1791969500,
        );
        assert_eq!(state["tasks"][1]["id"], "1791795934932343100");
        assert_eq!(state["tasks"][1]["session_id"], "abc");
        assert_eq!(state["tasks"][0]["session_id"], Value::Null);
        assert_eq!(state["sessions"][0]["task_id"], "1791795934932343100");
        assert_eq!(state["sessions"][0]["state"], "needs_input");
        assert_eq!(state["sessions"][0]["pane"], 12);
    }

    #[test]
    fn a_message_goes_to_the_pane_else_to_the_console_of_its_terminal() {
        let session = |zellij_session: Option<&str>, pane, console_pid, state: &str| Session {
            id: "a".to_owned(),
            zellij_session: zellij_session.map(str::to_owned),
            pane,
            console_pid,
            state: state.to_owned(),
            ..Default::default()
        };
        assert_eq!(
            session(Some("wise-cactus"), Some(3), Some(42), "idle").input(),
            Some(SessionInput::Pane("wise-cactus", 3))
        );
        assert_eq!(
            session(None, None, Some(42), "working").input(),
            cfg!(windows).then_some(SessionInput::Console(42))
        );
        // (a background job's, or one that ended: nowhere)
        assert_eq!(session(None, None, None, "idle").input(), None);
        assert_eq!(session(None, None, Some(42), "ended").input(), None);
    }
}
