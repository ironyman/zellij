//! Claude Code sessions as Claude Code itself records them, with no hook:
//!
//! - `~/.claude/sessions/<pid>.json`, one for each running Claude, says which conversation it
//!   holds (`sessionId`), where (`cwd`), and whether it is working (`status`: `busy`, `idle`,
//!   `waiting`);
//! - the process's environment says which Zellij session and pane it runs in
//!   (`ZELLIJ_SESSION_NAME`, `ZELLIJ_PANE_ID`, which Zellij gives every pane);
//! - the transcript, `~/.claude/projects/<folder>/<sessionId>.jsonl`, has the prompts, and
//!   whether the last turn was interrupted;
//! - recent transcripts that no running Claude holds are the ended sessions.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::state::{Session, Task};

/// How far back ended sessions go.
const ENDED_WITHIN: Duration = Duration::from_secs(2 * 24 * 60 * 60);
const MAX_ENDED: usize = 30;
/// How often the transcripts are looked through again for ended sessions.
const ENDED_RESCAN: Duration = Duration::from_secs(30);
/// How much of a transcript is read for its first prompt, and for its last.
const HEAD_BYTES: u64 = 256 * 1024;
const TAIL_BYTES: u64 = 256 * 1024;
/// How far back the last prompt is looked for, when a long turn has pushed it out of the tail.
const MAX_TAIL_BYTES: u64 = 16 * 1024 * 1024;

/// What `~/.claude/sessions/<pid>.json` says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFile {
    pub pid: u32,
    pub id: String,
    pub cwd: String,
    pub status: String,
    pub started_ms: u64,
    pub updated_ms: u64,
    /// `interactive` (a terminal's), `bg` (a background job's), ...
    pub kind: String,
}

pub fn parse_session_file(text: &str) -> Option<SessionFile> {
    let value: Value = serde_json::from_str(text).ok()?;
    // (handed over to a background job, which goes on with the conversation as another session:
    // Claude Code no longer updates the file, whose status stays as it was then)
    if value["parkedJobId"].as_str().is_some() {
        return None;
    }
    Some(SessionFile {
        pid: value["pid"].as_u64()? as u32,
        id: value["sessionId"].as_str()?.to_owned(),
        cwd: value["cwd"].as_str().unwrap_or_default().to_owned(),
        status: value["status"].as_str().unwrap_or("idle").to_owned(),
        started_ms: value["startedAt"].as_u64().unwrap_or(0),
        updated_ms: value["statusUpdatedAt"]
            .as_u64()
            .or_else(|| value["updatedAt"].as_u64())
            .unwrap_or(0),
        kind: value["kind"].as_str().unwrap_or("interactive").to_owned(),
    })
}

/// A session's state, as the apps know it, from its file's `status`.
pub fn state_of(status: &str) -> &'static str {
    match status {
        "busy" | "working" | "running" => "working",
        "waiting" | "blocked" | "needs_input" => "needs_input",
        _ => "idle",
    }
}

/// The Zellij session and pane a process runs in, from its environment.
pub fn pane_of_env<'a>(env: impl IntoIterator<Item = &'a str>) -> (Option<String>, Option<u32>) {
    let (mut session, mut pane) = (None, None);
    for entry in env {
        if let Some(name) = entry.strip_prefix("ZELLIJ_SESSION_NAME=") {
            session = Some(name.to_owned()).filter(|name| !name.is_empty());
        } else if let Some(id) = entry.strip_prefix("ZELLIJ_PANE_ID=") {
            pane = id.parse().ok();
        }
    }
    (session, pane)
}

/// Claude's folder for a working directory's transcripts: every character but ASCII letters and
/// digits becomes `-` (`C:\src\app` is `C--src-app`).
pub fn project_folder_name(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// What a transcript says about its session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TranscriptFacts {
    pub cwd: Option<String>,
    pub first_prompt: Option<String>,
    pub last_prompt: Option<String>,
    pub interrupted: bool,
    /// Started by a program through the SDK (eg. `claude -p`, a subagent of a tool), not by
    /// someone at a terminal
    pub automated: bool,
    /// Continued as another session (its last entry says so, `continued-in`: eg. it was handed
    /// over to a background job), which is listed itself
    pub continued: bool,
}

/// A prompt the user typed, from a transcript line (not a tool result, a command's output or
/// what Claude Code adds by itself).
fn prompt_of(entry: &Value) -> Option<String> {
    let added = |key: &str| entry[key].as_bool() == Some(true);
    // (the summary a compacted conversation goes on from is not a prompt either)
    if entry["type"] != "user"
        || added("isMeta")
        || added("isCompactSummary")
        || added("isVisibleInTranscriptOnly")
    {
        return None;
    }
    let content = &entry["message"]["content"];
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let text = text.trim();
    if text.is_empty() || text.starts_with('<') || text.starts_with("[Request interrupted") {
        return None;
    }
    Some(text.to_owned())
}

fn is_interruption(entry: &Value) -> bool {
    if entry["type"] != "user" {
        return false;
    }
    let content = &entry["message"]["content"];
    let says = |text: &str| text.starts_with("[Request interrupted by user");
    match content {
        Value::String(text) => says(text),
        Value::Array(blocks) => blocks
            .iter()
            .any(|block| block["text"].as_str().is_some_and(says)),
        _ => false,
    }
}

/// What the start (`head`) and the end (`tail`) of a transcript say. A line cut by where the
/// tail starts is skipped.
pub fn transcript_facts(head: &[u8], tail: &[u8], tail_is_whole: bool) -> TranscriptFacts {
    let mut facts = TranscriptFacts::default();
    for line in head.split(|b| *b == b'\n') {
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if facts.cwd.is_none() {
            facts.cwd = entry["cwd"].as_str().map(str::to_owned);
        }
        if facts.first_prompt.is_none() && entry["type"] == "user" {
            facts.automated |= entry["entrypoint"]
                .as_str()
                .is_some_and(|e| e.starts_with("sdk"))
                || entry["promptSource"] == "sdk";
            facts.first_prompt = prompt_of(&entry);
        }
        if facts.cwd.is_some() && facts.first_prompt.is_some() {
            break;
        }
    }
    let mut lines = tail.split(|b| *b == b'\n');
    if !tail_is_whole {
        lines.next();
    }
    for line in lines {
        let Ok(entry) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if let Some(prompt) = prompt_of(&entry) {
            facts.last_prompt = Some(prompt);
            facts.interrupted = false;
            facts.continued = false;
        } else if entry["type"] == "continued-in" {
            facts.continued = true;
        } else if is_interruption(&entry) {
            facts.interrupted = true;
        } else if entry["type"] == "assistant" {
            facts.interrupted = false;
        }
    }
    facts
}

fn read_transcript_facts(path: &Path, len: u64) -> Option<TranscriptFacts> {
    let mut file = fs::File::open(path).ok()?;
    let mut head = vec![];
    (&mut file).take(HEAD_BYTES).read_to_end(&mut head).ok()?;
    let mut tail_bytes = TAIL_BYTES;
    loop {
        let tail_start = len.saturating_sub(tail_bytes);
        file.seek(SeekFrom::Start(tail_start)).ok()?;
        let mut tail = vec![];
        (&mut file)
            .take(len - tail_start)
            .read_to_end(&mut tail)
            .ok()?;
        let facts = transcript_facts(&head, &tail, tail_start == 0);
        if facts.last_prompt.is_some() || tail_start == 0 || tail_bytes >= MAX_TAIL_BYTES {
            return Some(facts);
        }
        tail_bytes *= 4;
    }
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn session_files(dir: &Path) -> Vec<SessionFile> {
    let Ok(entries) = fs::read_dir(dir) else {
        return vec![];
    };
    entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter_map(|text| parse_session_file(&text))
        .collect()
}

/// Claude Code's sessions, read again on each `load`.
pub struct LiveSessions {
    claude_dir: PathBuf,
    /// pid → (Zellij session, pane); `None` once the process is gone
    panes: HashMap<u32, Option<(Option<String>, Option<u32>)>>,
    /// transcript → (its length when read, what it said)
    facts: HashMap<PathBuf, (u64, TranscriptFacts)>,
    transcripts: HashMap<String, PathBuf>,
    ended: Vec<Session>,
    ended_scanned: Option<Instant>,
}

impl LiveSessions {
    pub fn new(claude_dir: PathBuf) -> Self {
        LiveSessions {
            claude_dir,
            panes: HashMap::new(),
            facts: HashMap::new(),
            transcripts: HashMap::new(),
            ended: vec![],
            ended_scanned: None,
        }
    }

    /// `~/.claude`, or `CLAUDE_CONFIG_DIR`.
    pub fn default_dir() -> Option<PathBuf> {
        std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .or_else(|| std::env::var_os("HOME"))
                    .map(|home| PathBuf::from(home).join(".claude"))
            })
    }

    pub fn load(&mut self) -> Vec<Session> {
        let files = session_files(&self.claude_dir.join("sessions"));
        self.look_up_panes(&files);
        let mut sessions = vec![];
        for file in &files {
            // (a file left behind by a Claude that is gone)
            let Some(Some((zellij_session, pane))) = self.panes.get(&file.pid).cloned() else {
                continue;
            };
            if sessions.iter().any(|s: &Session| s.id == file.id) {
                continue;
            }
            let transcript = self.transcript_of(&file.id, &file.cwd);
            let facts = transcript
                .as_deref()
                .and_then(|path| self.facts_of(path))
                .unwrap_or_default();
            let state = state_of(&file.status);
            sessions.push(Session {
                id: file.id.clone(),
                cwd: file.cwd.clone(),
                zellij_session,
                pane,
                state: state.to_owned(),
                end_reason: None,
                activity: (state == "idle" && facts.interrupted).then(|| "interrupted".to_owned()),
                first_prompt: facts.first_prompt,
                last_prompt: facts.last_prompt,
                started: file.started_ms / 1000,
                updated: file.updated_ms / 1000,
                transcript: transcript.map(|path| path.to_string_lossy().into_owned()),
                task_run: None,
                // (a terminal's Claude: one can type into its console; a background job's has
                // none worth typing into)
                console_pid: (file.kind == "interactive").then_some(file.pid),
            });
        }
        self.rescan_ended(&sessions);
        sessions.extend(
            self.ended
                .iter()
                .filter(|ended| !sessions.iter().any(|live| live.id == ended.id))
                .cloned()
                .collect::<Vec<_>>(),
        );
        sessions
    }

    /// Whether each process still runs - checked every time: a Claude killed with its terminal
    /// (eg. when its Zellij session ends) may leave its file behind - and, for those first seen,
    /// which Zellij pane it runs in. A process that started well after its file (another that got
    /// the pid since) counts as gone.
    fn look_up_panes(&mut self, files: &[SessionFile]) {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        self.panes
            .retain(|pid, _| files.iter().any(|file| file.pid == *pid));
        if files.is_empty() {
            return;
        }
        let pids: Vec<Pid> = files.iter().map(|file| Pid::from_u32(file.pid)).collect();
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing(),
        );
        let alive: HashSet<u32> = files
            .iter()
            .filter(|file| {
                system
                    .process(Pid::from_u32(file.pid))
                    .is_some_and(|process| {
                        file.started_ms == 0 || process.start_time() <= file.started_ms / 1000 + 60
                    })
            })
            .map(|file| file.pid)
            .collect();
        let known = |panes: &HashMap<u32, Option<(Option<String>, Option<u32>)>>, pid: u32| {
            matches!(panes.get(&pid), Some(Some(_)))
        };
        let new: Vec<Pid> = alive
            .iter()
            .filter(|pid| !known(&self.panes, **pid))
            .map(|pid| Pid::from_u32(*pid))
            .collect();
        if !new.is_empty() {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&new),
                false,
                ProcessRefreshKind::nothing().with_environ(UpdateKind::Always),
            );
        }
        for file in files {
            if !alive.contains(&file.pid) {
                self.panes.insert(file.pid, None);
                continue;
            }
            if known(&self.panes, file.pid) {
                continue;
            }
            let pane = system.process(Pid::from_u32(file.pid)).map(|process| {
                let env: Vec<String> = process
                    .environ()
                    .iter()
                    .map(|e| e.to_string_lossy().into_owned())
                    .collect();
                pane_of_env(env.iter().map(String::as_str))
            });
            self.panes.insert(file.pid, pane);
        }
    }

    fn transcript_of(&mut self, id: &str, cwd: &str) -> Option<PathBuf> {
        if let Some(path) = self.transcripts.get(id).filter(|path| path.exists()) {
            return Some(path.clone());
        }
        let projects = self.claude_dir.join("projects");
        let file = format!("{}.jsonl", id);
        let guess = projects.join(project_folder_name(cwd)).join(&file);
        let found = if guess.exists() {
            Some(guess)
        } else {
            fs::read_dir(&projects)
                .ok()?
                .flatten()
                .map(|entry| entry.path().join(&file))
                .find(|path| path.exists())
        };
        if let Some(path) = &found {
            self.transcripts.insert(id.to_owned(), path.clone());
        }
        found
    }

    fn facts_of(&mut self, path: &Path) -> Option<TranscriptFacts> {
        let len = fs::metadata(path).ok()?.len();
        if let Some((read_len, facts)) = self.facts.get(path) {
            if *read_len == len {
                return Some(facts.clone());
            }
        }
        let facts = read_transcript_facts(path, len)?;
        self.facts.insert(path.to_owned(), (len, facts.clone()));
        Some(facts)
    }

    /// The recent transcripts no running Claude holds.
    fn rescan_ended(&mut self, live: &[Session]) {
        if self
            .ended_scanned
            .is_some_and(|scanned| scanned.elapsed() < ENDED_RESCAN)
        {
            self.ended
                .retain(|ended| !live.iter().any(|l| l.id == ended.id));
            return;
        }
        self.ended_scanned = Some(Instant::now());
        let now = SystemTime::now();
        let mut recent: Vec<(SystemTime, PathBuf)> = vec![];
        if let Ok(folders) = fs::read_dir(self.claude_dir.join("projects")) {
            for folder in folders.flatten() {
                let Ok(files) = fs::read_dir(folder.path()) else {
                    continue;
                };
                for file in files.flatten() {
                    let path = file.path();
                    if path.extension().is_none_or(|e| e != "jsonl") {
                        continue;
                    }
                    let Some(modified) = file.metadata().ok().and_then(|m| m.modified().ok())
                    else {
                        continue;
                    };
                    if now
                        .duration_since(modified)
                        .is_ok_and(|age| age <= ENDED_WITHIN)
                    {
                        recent.push((modified, path));
                    }
                }
            }
        }
        recent.sort_by(|a, b| b.0.cmp(&a.0));
        let mut ended = vec![];
        for (modified, path) in recent {
            let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            if live.iter().any(|l| l.id == id) {
                continue;
            }
            let Some(facts) = self.facts_of(&path) else {
                continue;
            };
            // (a conversation with no prompt, eg. one only opened, or a program's)
            // (or one that went on as another session, listed itself)
            if facts.first_prompt.is_none() || facts.automated || facts.continued {
                continue;
            }
            let updated = millis(modified) / 1000;
            ended.push(Session {
                id: id.clone(),
                cwd: facts.cwd.clone().unwrap_or_default(),
                zellij_session: None,
                pane: None,
                state: "ended".to_owned(),
                end_reason: None,
                activity: None,
                first_prompt: facts.first_prompt,
                last_prompt: facts.last_prompt,
                started: updated,
                updated,
                transcript: Some(path.to_string_lossy().into_owned()),
                task_run: None,
                console_pid: None,
            });
            self.transcripts.insert(id, path);
            if ended.len() >= MAX_ENDED {
                break;
            }
        }
        self.ended = ended;
        // (forget what was read of transcripts no longer listed)
        let listed: Vec<PathBuf> = self.transcripts.values().cloned().collect();
        self.facts.retain(|path, _| listed.contains(path));
    }
}

/// Which AI task run each session is: the one that ran in its pane, if it started after the run
/// did (the hook used to tell; the task keeps the Zellij session and pane it ran in).
pub fn link_task_runs(sessions: &mut [Session], tasks: &[Task]) {
    for session in sessions.iter_mut().filter(|s| s.is_live()) {
        let (Some(zellij_session), Some(pane)) = (&session.zellij_session, session.pane) else {
            continue;
        };
        session.task_run = tasks.iter().find_map(|task| {
            let run = task.last_run?;
            let same_pane = task.last_session.as_deref() == Some(zellij_session.as_str())
                && task.last_pane == Some(pane);
            (same_pane && session.started + 60 >= run).then_some((task.id, run))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_in_the_pane_of_a_task_run_is_that_run() {
        let session = |pane, started| Session {
            id: format!("s{}", pane),
            zellij_session: Some("work".to_owned()),
            pane: Some(pane),
            state: "working".to_owned(),
            started,
            ..Default::default()
        };
        let mut sessions = vec![session(3, 1_000), session(4, 1_000), session(5, 100)];
        let task = |id, pane| Task {
            id,
            last_run: Some(990),
            last_session: Some("work".to_owned()),
            last_pane: Some(pane),
            ..Default::default()
        };
        link_task_runs(&mut sessions, &[task(7, 3), task(8, 5)]);
        assert_eq!(sessions[0].task_run, Some((7, 990)));
        assert_eq!(sessions[1].task_run, None);
        // (it was there before the run: someone else's conversation)
        assert_eq!(sessions[2].task_run, None);
    }

    #[test]
    fn a_conversation_continued_as_another_session_says_so() {
        let tail = concat!(
            r#"{"type":"user","message":{"content":"design it"}}"#,
            "\n",
            r#"{"type":"cost-state","sessionId":"old"}"#,
            "\n",
            r#"{"type":"continued-in","sessionId":"old","continuedInSessionId":"new"}"#,
            "\n",
        );
        let facts = transcript_facts(b"", tail.as_bytes(), true);
        assert!(facts.continued);
        assert_eq!(facts.last_prompt.as_deref(), Some("design it"));
        assert!(!transcript_facts(b"", &tail.as_bytes()[..60], true).continued);
    }

    #[test]
    fn a_session_file_says_which_conversation_and_whether_it_works() {
        let file = parse_session_file(
            r#"{"pid":26644,"sessionId":"751cab4a","cwd":"C:\\src\\zellij","startedAt":1797665356265,"kind":"interactive","entrypoint":"cli","name":"Bug triage","status":"busy","updatedAt":1797715799631,"statusUpdatedAt":1797715799000}"#,
        )
        .unwrap();
        assert_eq!(file.pid, 26644);
        assert_eq!(file.id, "751cab4a");
        assert_eq!(file.cwd, "C:\\src\\zellij");
        assert_eq!(state_of(&file.status), "working");
        assert_eq!(file.updated_ms, 1797715799000);
        assert_eq!(state_of("idle"), "idle");
        assert_eq!(state_of("waiting"), "needs_input");
        // a background job (eg. a conversation handed over to one) is one like any other
        let job =
            parse_session_file(r#"{"pid":1,"sessionId":"x","kind":"bg","status":"idle"}"#).unwrap();
        assert_eq!((job.id.as_str(), job.status.as_str()), ("x", "idle"));
        // handed over to a background job: its status stays as it was then ("busy", for days)
        assert!(parse_session_file(
            r#"{"pid":1,"sessionId":"x","kind":"interactive","status":"busy","parkedJobId":"e2b5d21d"}"#
        )
        .is_none());
        assert!(parse_session_file("not json").is_none());
    }

    #[test]
    fn the_pane_comes_from_the_environment() {
        assert_eq!(
            pane_of_env(["PATH=x", "ZELLIJ_SESSION_NAME=work", "ZELLIJ_PANE_ID=3"]),
            (Some("work".to_owned()), Some(3))
        );
        assert_eq!(pane_of_env(["PATH=x"]), (None, None));
    }

    #[test]
    fn transcripts_are_in_a_folder_named_after_the_working_directory() {
        assert_eq!(
            project_folder_name("C:\\Users\\tests\\source\\repos\\zellij"),
            "C--Users-tests-source-repos-zellij"
        );
        assert_eq!(project_folder_name("/home/me/my app"), "-home-me-my-app");
    }

    #[test]
    fn a_transcript_gives_the_prompts_and_whether_the_turn_was_interrupted() {
        let lines = [
            r#"{"type":"user","cwd":"C:\\src","message":{"role":"user","content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"user","cwd":"C:\\src","message":{"role":"user","content":"fix the build"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"ok"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"done"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"now run the tests"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#,
        ]
        .join("\n");
        let facts = transcript_facts(lines.as_bytes(), lines.as_bytes(), true);
        assert_eq!(facts.cwd.as_deref(), Some("C:\\src"));
        assert_eq!(facts.first_prompt.as_deref(), Some("fix the build"));
        assert_eq!(facts.last_prompt.as_deref(), Some("now run the tests"));
        assert!(facts.interrupted);
        assert!(!facts.automated);

        let compacted = format!(
            "{}\n{}",
            lines,
            r#"{"type":"user","isCompactSummary":true,"message":{"content":"This session is being continued"}}"#
        );
        let facts = transcript_facts(b"", compacted.as_bytes(), true);
        assert_eq!(facts.last_prompt.as_deref(), Some("now run the tests"));
        let automated = r#"{"type":"user","entrypoint":"sdk-cli","promptSource":"sdk","message":{"content":"Call WebFetch"}}"#;
        assert!(transcript_facts(automated.as_bytes(), b"", true).automated);

        let answered = format!(
            "{}\n{}",
            lines, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"sure"}]}}"#
        );
        assert!(!transcript_facts(b"", answered.as_bytes(), true).interrupted);
        // (a tail that starts mid-line skips that line)
        let cut = &lines[lines.find("now run").unwrap()..];
        assert_eq!(
            transcript_facts(b"", cut.as_bytes(), false).last_prompt,
            None
        );
    }

    #[test]
    fn live_and_ended_sessions_are_read_from_claudes_folder() {
        let dir = std::env::temp_dir().join(format!("claude-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let project = dir.join("projects").join(project_folder_name("C:\\src"));
        fs::create_dir_all(dir.join("sessions")).unwrap();
        fs::create_dir_all(&project).unwrap();
        let me = std::process::id();
        let now_ms = millis(SystemTime::now());
        // this test's own process stands for a running Claude
        fs::write(
            dir.join("sessions").join(format!("{}.json", me)),
            format!(
                r#"{{"pid":{},"sessionId":"live-1","cwd":"C:\\src","kind":"interactive","status":"busy","startedAt":{},"updatedAt":{}}}"#,
                me, now_ms, now_ms
            ),
        )
        .unwrap();
        // and one that is gone
        fs::write(
            dir.join("sessions").join("4000000.json"),
            r#"{"pid":4000000,"sessionId":"gone","cwd":"C:\\src","kind":"interactive","status":"busy"}"#,
        )
        .unwrap();
        let prompt = |text: &str| {
            format!(
                r#"{{"type":"user","cwd":"C:\\src","message":{{"content":"{}"}}}}"#,
                text
            )
        };
        fs::write(project.join("live-1.jsonl"), prompt("first")).unwrap();
        fs::write(project.join("old-1.jsonl"), prompt("an older one")).unwrap();

        let mut live = LiveSessions::new(dir.clone());
        let sessions = live.load();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(sessions.len(), 2, "{:?}", sessions);
        assert_eq!(sessions[0].id, "live-1");
        assert_eq!(sessions[0].state, "working");
        assert_eq!(sessions[0].first_prompt.as_deref(), Some("first"));
        assert_eq!(sessions[0].started, now_ms / 1000);
        assert!(sessions[0]
            .transcript
            .as_deref()
            .unwrap()
            .ends_with("live-1.jsonl"));
        assert_eq!(sessions[1].id, "old-1");
        assert_eq!(sessions[1].state, "ended");
        assert_eq!(sessions[1].cwd, "C:\\src");
    }

    /// A Claude that is gone but left its file is no longer live, however long it was before;
    /// nor is a file whose pid another process got since.
    #[test]
    fn a_claude_that_went_away_is_no_longer_live() {
        let dir = std::env::temp_dir().join(format!("claude-gone-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sessions")).unwrap();
        let mut child = if cfg!(windows) {
            std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", "Start-Sleep 30"])
                .spawn()
        } else {
            std::process::Command::new("sleep").arg("30").spawn()
        }
        .unwrap();
        let session_file = |pid: u32, id: &str, started_ms: u64| {
            fs::write(
                dir.join("sessions").join(format!("{}.json", pid)),
                format!(
                    r#"{{"pid":{},"sessionId":"{}","kind":"interactive","status":"idle","startedAt":{}}}"#,
                    pid, id, started_ms
                ),
            )
            .unwrap();
        };
        session_file(child.id(), "child", millis(SystemTime::now()));
        // (written by a process long gone, whose pid this test's process got since)
        session_file(std::process::id(), "reused", 1000);
        let mut live = LiveSessions::new(dir.clone());
        let ids = |sessions: Vec<Session>| -> Vec<String> {
            sessions
                .into_iter()
                .filter(|s| s.state != "ended")
                .map(|s| s.id)
                .collect()
        };
        assert_eq!(ids(live.load()), ["child"]);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ids(live.load()).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
