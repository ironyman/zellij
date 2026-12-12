//! AI tasks: a prompt for an agent CLI (eg. `claude "<prompt>"`), run in a new tab in a working
//! directory - either when picked from the palette, at a scheduled time, or as soon as the Claude
//! subscription has usage left (see `usage`).
//!
//! Tasks are kept in the plugin's cache folder, which outlives sessions and is the same for all of
//! them, so every running session sees (and can run) every task. A scheduled run is claimed with a
//! file that only one session can create, so that a task runs once even when several sessions are
//! running.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::time::{SystemTime, UNIX_EPOCH};

use kdl::{KdlDocument, KdlValue};
use zellij_tile::prelude::{run_command, run_command_with_env_variables_and_cwd};

use crate::text_edit::TextEdit;

pub const DEFAULT_AGENT: &str = "claude";
const TASKS_FILE: &str = "/cache/ai_tasks.kdl";
const CLAIMS_DIR: &str = "/cache/ai_task_runs";
/// Scheduled tasks that were due longer ago than this (eg. no session was running at the time)
/// are not run automatically - they are shown as missed and can be run by hand.
pub const MISSED_AFTER_SECONDS: u64 = 10 * 60;

#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct Task {
    pub id: u64,
    pub prompt: String,
    pub cwd: String,
    pub agent: String,
    // seconds since the epoch (UTC); none: run by hand only
    pub at: Option<u64>,
    // run when the session usage is below this percentage (and the weekly limit is not used up),
    // rather than at `at` (which is when the task was saved)
    pub usage_below: Option<u8>,
    // when it last ran, which identifies the run
    pub last_run: Option<u64>,
    // the session that last ran it, and the pane it ran in (once known)
    pub last_session: Option<String>,
    pub last_pane: Option<u32>,
    // how the last run is going, and since when
    pub run_status: Option<RunStatus>,
    pub run_updated: Option<u64>,
    // whether the run finished (Claude's turn) at some point, so that it is told about once
    pub finished_before: bool,
    // tell about every turn Claude finishes, not only the first one
    pub notify_every_turn: bool,
}

/// How a run of a task is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RunStatus {
    // the agent is working (on the prompt, or on what was typed in its session since)
    Running,
    // Claude finished its turn - its session stays open for more
    Done,
    // Claude's turn ended on an API error (eg. a rate limit) - its session stays open for more
    Failed,
    // the agent's process exited (with this code, if known), or its pane was closed
    Exited(Option<i32>),
}

impl RunStatus {
    fn name(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
            RunStatus::Exited(_) => "exited",
        }
    }
}

/// Where the hooks of a run write how it goes (see `claude_hooks`): a file per run, named
/// `<task id>-<run>`, holding `running` or `done`. The palette reads (and removes) them on every
/// check. They are written to the cache folder, so whichever session sees them first records them
/// in the tasks file for all.
const STATUS_DIR: &str = "/cache/ai_task_status";

/// The palette's cache folder as the system sees it (the hooks run outside of the plugin, where
/// `/cache` means nothing), and how to write a file there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCacheDir {
    pub path: String,
    pub windows: bool,
}

impl HostCacheDir {
    /// A path in the cache folder (eg. "ai_task_status/7-42"), as the system sees it.
    pub fn file(&self, relative: &str) -> String {
        let separator = if self.windows { "\\" } else { "/" };
        format!(
            "{}{}{}",
            self.path.trim_end_matches(['/', '\\']),
            separator,
            relative.replace('/', separator)
        )
    }
    fn status_file(&self, task_id: u64, run: u64) -> String {
        let dir = STATUS_DIR.trim_start_matches("/cache/");
        self.file(&format!("{}/{}-{}", dir, task_id, run))
    }
}

/// What a hook reported about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusReport {
    pub task_id: u64,
    pub run: u64,
    pub status: RunStatus,
}

/// Reads a status file: its name (`<task id>-<run>`) and what it holds.
fn parse_status_file(name: &str, contents: &str) -> Option<StatusReport> {
    let (task_id, run) = name.split_once('-')?;
    let status = match contents.trim() {
        "running" => RunStatus::Running,
        "done" => RunStatus::Done,
        "failed" => RunStatus::Failed,
        _ => return None,
    };
    Some(StatusReport {
        task_id: task_id.parse().ok()?,
        run: run.parse().ok()?,
        status,
    })
}

/// Takes the reports the hooks wrote since the last time.
pub fn take_status_reports() -> Vec<StatusReport> {
    let Ok(entries) = fs::read_dir(STATUS_DIR) else {
        return vec![];
    };
    let mut reports = vec![];
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(contents) = fs::read_to_string(entry.path()) else {
            continue;
        };
        // a file still being written is read again on the next check
        if let Some(report) = parse_status_file(&name, &contents) {
            let _ = fs::remove_file(entry.path());
            reports.push(report);
        }
    }
    reports
}

/// A JSON string.
fn json_string(s: &str) -> String {
    let mut json = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => json.push_str("\\\""),
            '\\' => json.push_str("\\\\"),
            c if (c as u32) < 0x20 => json.push_str(&format!("\\u{:04x}", c as u32)),
            c => json.push(c),
        }
    }
    json.push('"');
    json
}

/// Settings (for `claude --settings`) with hooks that write how a run goes to its status file:
/// `done` when Claude finished its turn, `running` when it is given more to do. They run in the
/// background, so that they never hold up Claude.
fn claude_hooks(cache_dir: &HostCacheDir, task_id: u64, run: u64) -> String {
    let file = cache_dir.status_file(task_id, run);
    let hook = |status: &str| {
        let (command, args): (&str, Vec<String>) = if cache_dir.windows {
            (
                "powershell.exe",
                vec![
                    "-NoProfile".to_owned(),
                    "-NonInteractive".to_owned(),
                    "-Command".to_owned(),
                    format!(
                        "Set-Content -LiteralPath '{}' -Value '{}'",
                        file.replace('\'', "''"),
                        status
                    ),
                ],
            )
        } else {
            // the file and status as arguments, so that nothing needs quoting
            (
                "sh",
                vec![
                    "-c".to_owned(),
                    "printf '%s' \"$1\" > \"$2\"".to_owned(),
                    "sh".to_owned(),
                    status.to_owned(),
                    file.clone(),
                ],
            )
        };
        let args: Vec<String> = args.iter().map(|arg| json_string(arg)).collect();
        format!(
            r#"{{"hooks":[{{"type":"command","command":{},"args":[{}],"async":true}}]}}"#,
            json_string(command),
            args.join(",")
        )
    };
    // and the hook that tracks Claude sessions (see `claude_sessions`), told which run this is: so
    // that the task is linked to its session (and shows what it does) even if those hooks are not
    // installed (if they are, the run is reported twice, which changes nothing)
    let session_hook = format!(
        r#""hooks":[{{"type":"command","command":{},"async":true}}]"#,
        json_string(&crate::claude_sessions::hook_command_for_run(
            cache_dir, task_id, run
        ))
    );
    let events: Vec<String> = crate::claude_sessions::HOOK_EVENTS
        .iter()
        .map(|event| {
            let mut groups = match *event {
                "Stop" => vec![hook("done")],
                // (a turn that ends on an API error does not get a `Stop`)
                "StopFailure" => vec![hook("failed")],
                "UserPromptSubmit" => vec![hook("running")],
                _ => vec![],
            };
            groups.push(if event.ends_with("ToolUse") {
                format!(r#"{{"matcher":"*",{}}}"#, session_hook)
            } else {
                format!("{{{}}}", session_hook)
            });
            format!("{}:[{}]", json_string(event), groups.join(","))
        })
        .collect();
    format!(r#"{{"hooks":{{{}}}}}"#, events.join(","))
}

/// Finds out where the cache folder is (see `HostCacheDir`), by running a command in it. The
/// result arrives as a `RunCommandResult` event that should be passed to
/// `handle_cache_dir_result`. Like the other detections, Windows first, then a POSIX `pwd`.
pub fn start_cache_dir_detection() {
    let _ = fs::create_dir_all(STATUS_DIR);
    run_cache_dir_detection(&["cmd.exe", "/c", "cd"], "windows");
}

fn run_cache_dir_detection(command: &[&str], platform: &str) {
    let mut context = BTreeMap::new();
    context.insert(CACHE_DIR_CONTEXT_KEY.to_owned(), platform.to_owned());
    run_command_with_env_variables_and_cwd(
        command,
        BTreeMap::new(),
        std::path::PathBuf::from("/cache"),
        context,
    );
}

const CACHE_DIR_CONTEXT_KEY: &str = "command_palette_cache_dir";

/// The cache folder, if this result belongs to `start_cache_dir_detection`. `Some(None)`: it
/// does, but the folder is not known (yet).
pub fn handle_cache_dir_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Option<HostCacheDir>> {
    let platform = context.get(CACHE_DIR_CONTEXT_KEY)?;
    let path = String::from_utf8_lossy(stdout).trim().to_owned();
    if exit_code == Some(0) && !path.is_empty() {
        return Some(Some(HostCacheDir {
            path,
            windows: platform == "windows",
        }));
    }
    if platform == "windows" {
        run_cache_dir_detection(&["pwd"], "unix");
    }
    Some(None)
}

/// Whether the program is Claude Code (eg. `claude`, `claude.exe`, `/usr/bin/claude`).
fn is_claude(program: &str) -> bool {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.eq_ignore_ascii_case("claude")
}

impl Task {
    /// Whether the scheduled time came and the task has not run since.
    pub fn is_pending(&self, now: u64) -> bool {
        match self.at {
            Some(at) => at <= now && self.last_run.map_or(true, |run| run < at),
            None => false,
        }
    }
    /// Due now (as far as the time goes): pending, and not for so long that it counts as missed.
    /// A task that waits for usage is never missed - it waits as long as it takes.
    pub fn is_due(&self, now: u64) -> bool {
        self.is_pending(now)
            && (self.usage_below.is_some()
                || self.at.map_or(false, |at| at + MISSED_AFTER_SECONDS >= now))
    }
    pub fn is_missed(&self, now: u64) -> bool {
        self.is_pending(now) && !self.is_due(now)
    }
    /// The program to run and its arguments.
    pub fn command(&self) -> Result<(String, Vec<String>), String> {
        build_command(&self.agent, &self.prompt)
    }
    /// The command for the run that starts at `run`: Claude gets hooks that report how it goes
    /// (once it is known where they can write it).
    pub fn launch_command(
        &self,
        run: u64,
        cache_dir: Option<&HostCacheDir>,
    ) -> Result<(String, Vec<String>), String> {
        let (program, mut args) = self.command()?;
        if let Some(cache_dir) = cache_dir.filter(|_| is_claude(&program)) {
            args.insert(0, "--settings".to_owned());
            args.insert(1, claude_hooks(cache_dir, self.id, run));
        }
        Ok((program, args))
    }
    /// Records a status of the current run (a report about an earlier run is ignored). Returns
    /// whether to tell about it: when the run first finished, and (with `notify_every_turn`) every
    /// time Claude finishes a turn.
    pub fn report(&mut self, run: u64, status: RunStatus, now: u64) -> bool {
        if self.last_run != Some(run) || self.run_status == Some(status) {
            return false;
        }
        // nothing comes after the end
        if matches!(self.run_status, Some(RunStatus::Exited(_))) {
            return false;
        }
        // (an exit after Claude finished was already told about)
        let first_finish = status != RunStatus::Running && !self.finished_before;
        let turn_finished =
            matches!(status, RunStatus::Done | RunStatus::Failed) && self.notify_every_turn;
        if status != RunStatus::Running {
            self.finished_before = true;
        }
        self.run_status = Some(status);
        self.run_updated = Some(now);
        first_finish || turn_finished
    }
    pub fn tab_name(&self) -> String {
        tab_name_for(&self.prompt)
    }
    /// How far it got, to filter the list by.
    pub fn state(&self, now: u64) -> TaskState {
        match self.run_status {
            Some(RunStatus::Running) => TaskState::Running,
            Some(RunStatus::Done | RunStatus::Failed) => TaskState::Idle,
            // (to run again later)
            _ if self.is_pending(now) || self.at.map_or(false, |at| at > now) => {
                TaskState::NotStarted
            },
            Some(RunStatus::Exited(_)) => TaskState::Ended,
            // (run before its status was recorded)
            None if self.last_run.is_some() => TaskState::Ended,
            None => TaskState::NotStarted,
        }
    }
}

/// The name of the tab an AI task (or a Claude session) runs in: "AI: <the start of the prompt>".
pub fn tab_name_for(prompt: &str) -> String {
    const MAX: usize = 24;
    let prompt = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let name = if prompt.chars().count() > MAX {
        let mut short: String = prompt.chars().take(MAX - 1).collect();
        short.push('…');
        short
    } else {
        prompt
    };
    format!("AI: {}", name)
}

/// Where an AI task (or a Claude session listed with them) is at, in the order they are listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TaskState {
    // waiting for the user (a permission, a question)
    NeedsInput,
    Running,
    // Claude finished its turn, its session is open for more
    Idle,
    // not run yet (by hand, at a time, or when there is usage)
    NotStarted,
    // exited, or the session ended
    Ended,
}

impl TaskState {
    pub const ALL: [TaskState; 5] = [
        TaskState::NeedsInput,
        TaskState::Running,
        TaskState::Idle,
        TaskState::NotStarted,
        TaskState::Ended,
    ];
    pub fn label(self) -> &'static str {
        match self {
            TaskState::NeedsInput => "Needs input",
            TaskState::Running => "Running",
            TaskState::Idle => "Idle",
            TaskState::NotStarted => "Not started",
            TaskState::Ended => "Ended",
        }
    }
}

/// The fields of the form, in the order <Tab> goes through them. The time is three fields (day,
/// hour, minute) on one row, changed with <←→>.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Prompt,
    Directory,
    Agent,
    Day,
    Hour,
    Minute,
    Usage,
    Notify,
}

impl Field {
    pub const ALL: [Field; 8] = [
        Field::Prompt,
        Field::Directory,
        Field::Agent,
        Field::Day,
        Field::Hour,
        Field::Minute,
        Field::Usage,
        Field::Notify,
    ];
    /// The label of the row the field is on.
    pub fn label(self) -> &'static str {
        match self {
            Field::Prompt => "Prompt",
            Field::Directory => "Directory",
            Field::Agent => "Agent",
            Field::Day | Field::Hour | Field::Minute => "When",
            Field::Usage => "Usage",
            Field::Notify => "Notify",
        }
    }
    /// The part of the time this field is, if it is one.
    pub fn when_part(self) -> Option<WhenPart> {
        match self {
            Field::Day => Some(WhenPart::Day),
            Field::Hour => Some(WhenPart::Hour),
            Field::Minute => Some(WhenPart::Minute),
            _ => None,
        }
    }
}

/// When a task runs: by hand only, when the Claude subscription has usage left, or once at a
/// local day and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Manual,
    Usage,
    // `day`: days since 1970-01-01 in local time, `minute`: minutes since midnight
    At { day: i64, minute: u32 },
}

/// A part of the time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenPart {
    Day,
    Hour,
    Minute,
}

// how far ahead a task can be scheduled
const MAX_DAYS_AHEAD: i64 = 365;
/// The session usage a task waiting for usage needs to be below, as <←→> go through them: any
/// usage left, then more and more of it.
pub const USAGE_STEPS: [u8; 10] = [100, 90, 80, 70, 60, 50, 40, 30, 20, 10];
const MINUTE_STEP: u32 = 5;

/// The day (since 1970-01-01) and minute (since midnight) it is, in local time.
fn local_day_and_minute(utc: u64, offset: i32) -> (i64, u32) {
    let local = utc as i64 + offset as i64 * 60;
    (
        local.div_euclid(86400),
        (local.rem_euclid(86400) / 60) as u32,
    )
}

impl When {
    pub fn from_utc(at: Option<u64>, offset: i32) -> When {
        match at {
            Some(at) => {
                let (day, minute) = local_day_and_minute(at, offset);
                When::At { day, minute }
            },
            None => When::Manual,
        }
    }
    pub fn to_utc(self, now: u64, offset: i32) -> Option<u64> {
        match self {
            When::Manual => None,
            // (from when the task was saved)
            When::Usage => Some(now),
            When::At { day, minute } => {
                let local = day * 86400 + minute as i64 * 60;
                Some((local - offset as i64 * 60).max(0) as u64)
            },
        }
    }
    /// The time a newly scheduled task starts on: the first quarter hour that is at least five
    /// minutes away.
    fn soon(now: u64, offset: i32) -> When {
        let (day, minute) = local_day_and_minute(now + 5 * 60, offset);
        let minute = (minute + 14) / 15 * 15;
        When::At {
            day: day + minute as i64 / 1440,
            minute: minute % 1440,
        }
    }
    /// Steps `part` up (later) or down (earlier). The day goes manual, when usage is available,
    /// today, tomorrow...; hours and minutes wrap around without changing the other parts.
    pub fn step(self, part: WhenPart, step: i32, now: u64, offset: i32) -> When {
        let (today, _) = local_day_and_minute(now, offset);
        let (day, minute) = match (self, step > 0) {
            (When::Manual, true) => return When::Usage,
            (When::Manual, false) => return When::Manual,
            (When::Usage, true) => return When::soon(now, offset),
            (When::Usage, false) => return When::Manual,
            (When::At { day, minute }, _) => (day, minute),
        };
        match part {
            WhenPart::Day => {
                let day = day + step as i64;
                if day < today {
                    When::Usage
                } else {
                    When::At {
                        day: day.min(today + MAX_DAYS_AHEAD),
                        minute,
                    }
                }
            },
            WhenPart::Hour => When::At {
                day,
                minute: (minute as i32 + step * 60).rem_euclid(1440) as u32,
            },
            WhenPart::Minute => {
                let (hour, minutes) = (minute / 60, minute % 60);
                // to the next (or previous) multiple of the step
                let stepped = if step > 0 {
                    (minutes / MINUTE_STEP + step as u32) * MINUTE_STEP
                } else if minutes % MINUTE_STEP != 0 {
                    minutes / MINUTE_STEP * MINUTE_STEP
                } else {
                    (minutes + 60 - MINUTE_STEP) % 60
                };
                When::At {
                    day,
                    minute: hour * 60 + stepped % 60,
                }
            },
        }
    }
    /// Sets the hour or minute, eg. as typed.
    pub fn with(self, part: WhenPart, value: u32, now: u64, offset: i32) -> When {
        let (day, minute) = match self {
            When::At { day, minute } => (day, minute),
            When::Manual | When::Usage => match When::soon(now, offset) {
                When::At { day, minute } => (day, minute),
                when => return when,
            },
        };
        match part {
            WhenPart::Day => When::At { day, minute },
            WhenPart::Hour => When::At {
                day,
                minute: value.min(23) * 60 + minute % 60,
            },
            WhenPart::Minute => When::At {
                day,
                minute: minute / 60 * 60 + value.min(59),
            },
        }
    }
}

/// The form that creates or edits a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskForm {
    // the task being edited, none for a new one
    pub id: Option<u64>,
    pub prompt: TextEdit,
    pub cwd: TextEdit,
    pub agent: TextEdit,
    pub when: When,
    // for `When::Usage`: the session usage to wait for, see `USAGE_STEPS`
    pub usage_below: u8,
    // digits typed for the hour, minute or usage so far
    pub when_digits: String,
    // see `Task::notify_every_turn`
    pub notify_every_turn: bool,
    // the field being edited
    pub field: Field,
    // the width the prompt was last shown at, to move the cursor between its rows
    pub prompt_width: usize,
    // opened from the task list, so going back returns there
    pub from_list: bool,
}

impl TaskForm {
    pub fn new(prompt: &str, cwd: String, from_list: bool) -> Self {
        TaskForm {
            id: None,
            prompt: TextEdit::new(prompt),
            cwd: TextEdit::new(&cwd),
            agent: TextEdit::new(DEFAULT_AGENT),
            when: When::Manual,
            usage_below: 100,
            when_digits: String::new(),
            notify_every_turn: false,
            // the prompt is usually what is left to fill in
            field: Field::Prompt,
            prompt_width: 40,
            from_list,
        }
    }
    pub fn edit(task: &Task, now: u64, offset: i32, from_list: bool) -> Self {
        let when = match task.at {
            _ if task.usage_below.is_some() => When::Usage,
            Some(at) if at > now => When::from_utc(Some(at), offset),
            // a time that has passed would not be accepted again
            _ => When::Manual,
        };
        TaskForm {
            id: Some(task.id),
            prompt: TextEdit::new(&task.prompt),
            cwd: TextEdit::new(&task.cwd),
            agent: TextEdit::new(&task.agent),
            when,
            usage_below: task.usage_below.unwrap_or(100),
            notify_every_turn: task.notify_every_turn,
            ..TaskForm::new("", String::new(), from_list)
        }
    }
    /// The text field being edited, if the focused field is one.
    pub fn text_field(&mut self) -> Option<&mut TextEdit> {
        match self.field {
            Field::Prompt => Some(&mut self.prompt),
            Field::Directory => Some(&mut self.cwd),
            Field::Agent => Some(&mut self.agent),
            Field::Day | Field::Hour | Field::Minute | Field::Usage | Field::Notify => None,
        }
    }
    /// The fields that can be focused: the hour and minute only for a set time, the usage only
    /// for a task that waits for usage.
    fn focusable(&self) -> Vec<Field> {
        Field::ALL
            .iter()
            .copied()
            .filter(|field| match field {
                Field::Hour | Field::Minute => matches!(self.when, When::At { .. }),
                Field::Usage => self.when == When::Usage,
                _ => true,
            })
            .collect()
    }
    /// <→> (more usage left) or <←> on the usage to wait for.
    pub fn step_usage(&mut self, step: i32) {
        let index = USAGE_STEPS
            .iter()
            .position(|below| *below == self.usage_below)
            // a typed value: from the closest step
            .unwrap_or_else(|| {
                USAGE_STEPS
                    .iter()
                    .rposition(|below| *below >= self.usage_below)
                    .unwrap_or(0)
            }) as i32;
        let last = USAGE_STEPS.len() as i32 - 1;
        self.usage_below = USAGE_STEPS[(index + step).clamp(0, last) as usize];
        self.when_digits.clear();
    }
    /// A digit typed on the usage threshold: one or two digits set the percentage.
    fn type_usage_digit(&mut self, digit: char) {
        self.when_digits.push(digit);
        if self.when_digits.len() > 2 {
            self.when_digits = digit.to_string();
        }
        let value: u8 = self.when_digits.parse().unwrap_or(0);
        self.usage_below = if value == 0 { 100 } else { value };
    }
    /// Moves to the next (`1`) or previous (`-1`) field, going around from the last to the
    /// first (and back) if `wrap`.
    pub fn move_field(&mut self, step: isize, wrap: bool) {
        let fields = self.focusable();
        let len = fields.len() as isize;
        let index = fields.iter().position(|f| *f == self.field).unwrap_or(0) as isize;
        let target = if wrap {
            (index + step).rem_euclid(len)
        } else {
            (index + step).clamp(0, len - 1)
        };
        self.field = fields[target as usize];
        self.when_digits.clear();
    }
    /// <→> (`1`, later) or <←> (`-1`, earlier) on the day, hour or minute.
    pub fn step_when(&mut self, step: i32, now: u64, offset: i32) {
        let Some(part) = self.field.when_part() else {
            return;
        };
        self.when = self.when.step(part, step, now, offset);
        self.when_digits.clear();
        if self.when == When::Manual {
            self.field = Field::Day;
        }
    }
    /// A digit typed on the time: two digits set the hour (then go on to the minute) or the
    /// minute. Typed on the day, it starts on the hour.
    pub fn type_when_digit(&mut self, digit: char, now: u64, offset: i32) {
        if self.field == Field::Usage {
            self.type_usage_digit(digit);
            return;
        }
        if self.field == Field::Day {
            self.field = Field::Hour;
        }
        let Some(part) = self.field.when_part() else {
            return;
        };
        self.when_digits.push(digit);
        let max = if part == WhenPart::Hour { 23 } else { 59 };
        let value: u32 = match self.when_digits.parse() {
            Ok(value) if value <= max => value,
            // eg. "7" then "5" for the hour: start over with "5"
            _ => {
                self.when_digits = digit.to_string();
                digit.to_digit(10).unwrap_or(0)
            },
        };
        self.when = self.when.with(part, value, now, offset);
        if self.when_digits.len() == 2 {
            self.when_digits.clear();
            if part == WhenPart::Hour {
                self.field = Field::Minute;
            }
        }
    }
    /// Back to running the task by hand (or, on the usage, to any usage left).
    pub fn clear_when(&mut self) {
        self.when_digits.clear();
        if self.field == Field::Usage {
            self.usage_below = 100;
            return;
        }
        self.when = When::Manual;
        if self.field.when_part().is_some() {
            self.field = Field::Day;
        }
    }
    /// The usage the task waits for, if it does.
    pub fn effective_usage_below(&self) -> Option<u8> {
        Some(self.usage_below).filter(|_| self.when == When::Usage)
    }
    /// The task as filled in (without its run history), or what is missing.
    pub fn to_task(&self, now: u64, offset: i32) -> Result<Task, String> {
        let prompt_text = self.prompt.text();
        let prompt = prompt_text.trim();
        if prompt.is_empty() {
            return Err("the prompt is empty".to_owned());
        }
        let cwd_text = self.cwd.text();
        let cwd = cwd_text.trim();
        if cwd.is_empty() {
            return Err("the directory is empty".to_owned());
        }
        let agent_text = self.agent.text();
        let agent = match agent_text.trim() {
            "" => DEFAULT_AGENT,
            agent => agent,
        };
        build_command(agent, prompt)?;
        let at = self.when.to_utc(now, offset);
        if self.when != When::Usage && at.map_or(false, |at| at + 59 < now) {
            return Err("that time has passed, pick a later one".to_owned());
        }
        Ok(Task {
            id: self.id.unwrap_or_else(new_id),
            prompt: prompt.to_owned(),
            cwd: cwd.to_owned(),
            agent: agent.to_owned(),
            at,
            usage_below: self.effective_usage_below(),
            notify_every_turn: self.notify_every_turn,
            ..Default::default()
        })
    }
}

/// Adds the task, or replaces the one with its id (keeping its run history).
pub fn upsert(tasks: &mut Vec<Task>, task: Task) {
    match tasks.iter_mut().find(|t| t.id == task.id) {
        Some(existing) => {
            *existing = Task {
                last_run: existing.last_run,
                last_session: existing.last_session.take(),
                last_pane: existing.last_pane,
                run_status: existing.run_status,
                run_updated: existing.run_updated,
                finished_before: existing.finished_before,
                ..task
            }
        },
        None => tasks.push(task),
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// An id that is unique across sessions (the creation time, in nanoseconds).
pub fn new_id() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// The tasks as saved, in the order they were created.
pub fn load() -> Vec<Task> {
    try_load().unwrap_or_else(|e| {
        eprintln!("{}", e);
        vec![]
    })
}

/// Like `load`, but fails when the file cannot be read (eg. it was edited by hand and has a
/// mistake), rather than when there is no file yet.
fn try_load() -> Result<Vec<Task>, String> {
    match fs::read_to_string(TASKS_FILE) {
        Ok(contents) => from_kdl(&contents)
            .map_err(|e| format!("the tasks file ({}) has an error: {}", TASKS_FILE, e)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!(
            "failed to read the tasks file ({}): {}",
            TASKS_FILE, e
        )),
    }
}

/// Changes the tasks as they are on disk (other sessions may have changed them since we last
/// looked), returning them as saved. Nothing is saved if the file cannot be read, so that the
/// tasks in it are not lost.
pub fn update(change: impl FnOnce(&mut Vec<Task>)) -> Result<Vec<Task>, String> {
    let mut tasks = try_load()?;
    change(&mut tasks);
    let temporary = format!("{}.tmp", TASKS_FILE);
    fs::write(&temporary, to_kdl(&tasks))
        .and_then(|_| fs::rename(&temporary, TASKS_FILE))
        .map_err(|e| format!("failed to save the tasks: {}", e))?;
    Ok(tasks)
}

pub fn delete(id: u64) -> Result<Vec<Task>, String> {
    let tasks = update(|tasks| tasks.retain(|task| task.id != id))?;
    if let Ok(entries) = fs::read_dir(CLAIMS_DIR) {
        let prefix = format!("{}-", id);
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(tasks)
}

/// Claims the scheduled run of a task for this session. Returns false if another session already
/// did.
pub fn claim(task: &Task) -> bool {
    let Some(at) = task.at else {
        return true;
    };
    let _ = fs::create_dir_all(CLAIMS_DIR);
    let path = format!("{}/{}-{}", CLAIMS_DIR, task.id, at);
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(_) => true,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
        Err(e) => {
            // better to risk running twice than not at all
            eprintln!("Failed to claim AI task run {}: {}", path, e);
            true
        },
    }
}

pub fn to_kdl(tasks: &[Task]) -> String {
    let string = |s: &str| KdlValue::String(s.to_owned()).to_string();
    let mut kdl = String::from("// AI tasks of the Zellij command palette\n");
    for task in tasks {
        kdl.push_str(&format!("task {} {{\n", task.id));
        kdl.push_str(&format!("    prompt {}\n", string(&task.prompt)));
        kdl.push_str(&format!("    cwd {}\n", string(&task.cwd)));
        kdl.push_str(&format!("    agent {}\n", string(&task.agent)));
        if let Some(at) = task.at {
            kdl.push_str(&format!("    at {}\n", at));
        }
        if let Some(below) = task.usage_below {
            kdl.push_str(&format!("    usage_below {}\n", below));
        }
        if let Some(last_run) = task.last_run {
            kdl.push_str(&format!("    last_run {}\n", last_run));
        }
        if let Some(session) = &task.last_session {
            kdl.push_str(&format!("    last_session {}\n", string(session)));
        }
        if let Some(pane) = task.last_pane {
            kdl.push_str(&format!("    last_pane {}\n", pane));
        }
        if let Some(status) = task.run_status {
            kdl.push_str(&format!("    run_status {}\n", string(status.name())));
            if let RunStatus::Exited(Some(code)) = status {
                kdl.push_str(&format!("    run_exit_code {}\n", code));
            }
        }
        if let Some(updated) = task.run_updated {
            kdl.push_str(&format!("    run_updated {}\n", updated));
        }
        if task.finished_before {
            kdl.push_str("    finished_before true\n");
        }
        if task.notify_every_turn {
            kdl.push_str("    notify_every_turn true\n");
        }
        kdl.push_str("}\n");
    }
    kdl
}

pub fn from_kdl(kdl: &str) -> Result<Vec<Task>, String> {
    let document: KdlDocument = kdl.parse().map_err(|e| format!("{}", e))?;
    let mut tasks = vec![];
    for node in document.nodes() {
        if node.name().value() != "task" {
            continue;
        }
        let id = node
            .entries()
            .first()
            .and_then(|entry| entry.value().as_i64())
            .ok_or("a task has no id")? as u64;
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
        tasks.push(Task {
            id,
            prompt: text("prompt").unwrap_or_default(),
            cwd: text("cwd").unwrap_or_default(),
            agent: text("agent").unwrap_or_else(|| DEFAULT_AGENT.to_owned()),
            at: number("at"),
            usage_below: number("usage_below").map(|n| n.min(100) as u8),
            last_run: number("last_run"),
            last_session: text("last_session"),
            last_pane: number("last_pane").map(|pane| pane as u32),
            run_status: match text("run_status").as_deref() {
                Some("running") => Some(RunStatus::Running),
                Some("done") => Some(RunStatus::Done),
                Some("failed") => Some(RunStatus::Failed),
                Some("exited") => Some(RunStatus::Exited(
                    children
                        .get_arg("run_exit_code")
                        .and_then(|value| value.as_i64())
                        .map(|code| code as i32),
                )),
                _ => None,
            },
            run_updated: number("run_updated"),
            finished_before: children
                .get_arg("finished_before")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
            notify_every_turn: children
                .get_arg("notify_every_turn")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        });
    }
    Ok(tasks)
}

/// Splits a command line into words, keeping quoted parts ("..." or '...') together.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut words = vec![];
    let mut word = String::new();
    let mut in_word = false;
    let mut quote = None;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_word = true;
            },
            None if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            },
            None => {
                word.push(c);
                in_word = true;
            },
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The agent command line with the prompt: in place of `{prompt}` if it has one, otherwise as the
/// last argument.
pub fn build_command(agent: &str, prompt: &str) -> Result<(String, Vec<String>), String> {
    let mut words = split_command_line(agent);
    if words.is_empty() {
        words.push(DEFAULT_AGENT.to_owned());
    }
    if words.iter().any(|word| word.contains("{prompt}")) {
        for word in words.iter_mut() {
            *word = word.replace("{prompt}", prompt);
        }
    } else {
        words.push(prompt.to_owned());
    }
    let program = words.remove(0);
    if program.is_empty() {
        return Err("the agent command is empty".to_owned());
    }
    Ok((program, words))
}

// Times are typed and shown in local time. Plugins cannot read the time zone, so we ask the
// system for its offset from UTC.

const OFFSET_CONTEXT_KEY: &str = "command_palette_utc_offset";

/// Asks for the local offset from UTC. The result arrives as a `RunCommandResult` event that
/// should be passed to `handle_offset_result`. Like the detection in `settings`, we try Windows
/// first and fall back to a POSIX `date`.
pub fn start_offset_detection() {
    let mut context = BTreeMap::new();
    context.insert(OFFSET_CONTEXT_KEY.to_owned(), "windows".to_owned());
    run_command(
        &[
            "powershell.exe",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[int][TimeZoneInfo]::Local.GetUtcOffset([DateTime]::UtcNow).TotalMinutes",
        ],
        context,
    );
}

/// The local offset from UTC in minutes, if this result belongs to `start_offset_detection`.
/// `Some(None)`: it does, but the offset could not be found (yet).
pub fn handle_offset_result(
    stdout: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Option<i32>> {
    let platform = context.get(OFFSET_CONTEXT_KEY)?;
    let stdout = String::from_utf8_lossy(stdout);
    let offset = if platform == "windows" {
        stdout.trim().parse::<i32>().ok()
    } else {
        parse_numeric_offset(stdout.trim())
    };
    if offset.is_none() && platform == "windows" {
        let mut context = BTreeMap::new();
        context.insert(OFFSET_CONTEXT_KEY.to_owned(), "unix".to_owned());
        run_command(&["date", "+%z"], context);
    }
    Some(offset)
}

/// Parses `date +%z` output, eg. "+0530" or "-0700".
fn parse_numeric_offset(s: &str) -> Option<i32> {
    let (sign, digits) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[..2].parse().ok()?;
    let minutes: i32 = digits[2..].parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

/// Days since 1970-01-01 of a date (proleptic Gregorian calendar), the reverse of
/// `civil_from_days`.
#[cfg(test)]
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = month as i64;
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719468;
    let era = days.div_euclid(146097);
    let day_of_era = days - era * 146097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36524 - day_of_era / 146096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

/// A time in local time: "today 18:30", "tomorrow 09:00", "Mon 10-19 18:30" or, in another year,
/// "2027-01-04 09:00".
pub fn format_time(at: u64, now: u64, offset: i32) -> String {
    let (day, minute) = local_day_and_minute(at, offset);
    let (today, _) = local_day_and_minute(now, offset);
    format!(
        "{} {:02}:{:02}",
        format_day(day, today),
        minute / 60,
        minute % 60
    )
}

/// The local day of a time: "today", "yesterday", "Mon 10-19" or, in another year, "2025-01-04"
/// (nothing for no time).
pub fn format_date(at: u64, now: u64, offset: i32) -> String {
    if at == 0 {
        return String::new();
    }
    let (day, _) = local_day_and_minute(at, offset);
    let (today, _) = local_day_and_minute(now, offset);
    format_day(day, today)
}

/// A local day (since 1970-01-01): "today", "tomorrow", "Mon 10-19" or, in another year,
/// "2027-01-04".
pub fn format_day(day: i64, today: i64) -> String {
    let (year, month, date) = civil_from_days(day);
    let (this_year, _, _) = civil_from_days(today);
    if day == today {
        "today".to_owned()
    } else if day == today + 1 {
        "tomorrow".to_owned()
    } else if day == today - 1 {
        "yesterday".to_owned()
    } else if year == this_year {
        const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
        format!(
            "{} {:02}-{:02}",
            WEEKDAYS[day.rem_euclid(7) as usize],
            month,
            date
        )
    } else {
        format!("{}-{:02}-{:02}", year, month, date)
    }
}

/// Today, as days since 1970-01-01 in local time.
pub fn today(now: u64, offset: i32) -> i64 {
    local_day_and_minute(now, offset).0
}

/// A duration, roughly: "45s", "12m", "3h 5m", "2d 4h".
pub fn format_duration(seconds: u64) -> String {
    match seconds {
        0..=59 => format!("{}s", seconds),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 if seconds % 3600 / 60 == 0 => format!("{}h", seconds / 3600),
        3600..=86399 => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
        _ if seconds % 86400 / 3600 == 0 => format!("{}d", seconds / 86400),
        _ => format!("{}d {}h", seconds / 86400, seconds % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-10-12 15:00 UTC, a Monday
    const NOW: u64 = 1_791_817_200;

    #[test]
    fn dates_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(
            civil_from_days(days_from_civil(2026, 10, 12)),
            (2026, 10, 12)
        );
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(NOW as i64 / 86400, days_from_civil(2026, 10, 12));
    }

    #[test]
    fn the_time_is_picked_in_local_time() {
        let utc = 0;
        let today = today(NOW, utc);
        // the day goes manual, now, then today on the first quarter hour at least five minutes
        // away
        assert_eq!(When::Manual.step(WhenPart::Day, 1, NOW, utc), When::Usage);
        let soon = When::Usage.step(WhenPart::Day, 1, NOW, utc);
        assert_eq!(
            soon,
            When::At {
                day: today,
                minute: 15 * 60 + 15
            }
        );
        assert_eq!(
            When::Usage.step(WhenPart::Day, 1, NOW - 10 * 60, utc),
            When::At {
                day: today,
                minute: 15 * 60
            }
        );
        assert_eq!(
            When::Usage.step(WhenPart::Day, 1, NOW + 9 * 3600 - 6 * 60, utc),
            When::At {
                day: today + 1,
                minute: 0
            }
        );
        // and back down
        assert_eq!(soon.step(WhenPart::Day, -1, NOW, utc), When::Usage);
        assert_eq!(When::Usage.step(WhenPart::Day, -1, NOW, utc), When::Manual);
        assert_eq!(When::Manual.step(WhenPart::Day, -1, NOW, utc), When::Manual);
        assert_eq!(
            soon.step(WhenPart::Day, 400, NOW, utc),
            When::At {
                day: today + MAX_DAYS_AHEAD,
                minute: 15 * 60 + 15
            }
        );
        // hours and minutes wrap around
        let late = When::At {
            day: today,
            minute: 23 * 60 + 57,
        };
        assert_eq!(
            late.step(WhenPart::Hour, 1, NOW, utc),
            When::At {
                day: today,
                minute: 57
            }
        );
        assert_eq!(
            late.step(WhenPart::Minute, 1, NOW, utc),
            When::At {
                day: today,
                minute: 23 * 60
            }
        );
        assert_eq!(
            late.step(WhenPart::Minute, -1, NOW, utc),
            When::At {
                day: today,
                minute: 23 * 60 + 55
            }
        );
        assert_eq!(
            When::At {
                day: today,
                minute: 23 * 60
            }
            .step(WhenPart::Minute, -1, NOW, utc),
            When::At {
                day: today,
                minute: 23 * 60 + 55
            }
        );
        // local time: 18:30 at UTC+2 is 16:30 UTC
        let evening = When::At {
            day: today,
            minute: 18 * 60 + 30,
        };
        assert_eq!(evening.to_utc(NOW, 120), Some(NOW + 90 * 60));
        assert_eq!(When::from_utc(Some(NOW + 90 * 60), 120), evening);
        assert_eq!(When::Manual.to_utc(NOW, 120), None);
        assert_eq!(When::Usage.to_utc(NOW, 120), Some(NOW));
    }

    #[test]
    fn the_time_is_three_fields() {
        let utc = 0;
        let today = today(NOW, utc);
        let mut form = TaskForm::new("p", "/".to_owned(), false);
        // a task run by hand has no hour or minute to tab to, and tab goes around
        form.field = Field::Agent;
        form.move_field(1, true);
        assert_eq!(form.field, Field::Day);
        form.move_field(1, true);
        assert_eq!(form.field, Field::Notify);
        form.move_field(1, true);
        assert_eq!(form.field, Field::Prompt);
        form.move_field(-1, true);
        assert_eq!(form.field, Field::Notify);
        // the arrows stop at the ends
        form.move_field(1, false);
        assert_eq!(form.field, Field::Notify);
        form.field = Field::Day;
        // → on the day: when usage is available, then today at the next quarter hour; ← goes back
        form.step_when(1, NOW, utc);
        assert_eq!(form.when, When::Usage);
        assert_eq!(
            form.to_task(NOW, utc).map(|t| (t.at, t.usage_below)),
            Ok((Some(NOW), Some(100)))
        );
        form.move_field(1, true);
        assert_eq!(
            form.field,
            Field::Usage,
            "waiting for usage has no hour or minute"
        );
        form.field = Field::Day;
        form.step_when(1, NOW, utc);
        assert_eq!(
            form.when,
            When::At {
                day: today,
                minute: 15 * 60 + 15
            }
        );
        form.move_field(1, true);
        assert_eq!(form.field, Field::Hour);
        form.step_when(1, NOW, utc);
        form.move_field(1, true);
        form.step_when(-1, NOW, utc);
        assert_eq!(
            form.when,
            When::At {
                day: today,
                minute: 16 * 60 + 10
            }
        );
        form.field = Field::Day;
        form.step_when(-1, NOW, utc);
        assert_eq!(form.when, When::Usage);
        form.step_when(-1, NOW, utc);
        assert_eq!(form.when, When::Manual);
        assert_eq!(form.field, Field::Day);
        // typing on the day goes on to the hour, then the minute
        for digit in "1830".chars() {
            form.type_when_digit(digit, NOW, utc);
        }
        assert_eq!(
            form.when,
            When::At {
                day: today,
                minute: 18 * 60 + 30
            }
        );
        assert_eq!(form.field, Field::Minute);
        // "75" is not an hour, so the "5" starts over
        form.field = Field::Hour;
        for digit in "75".chars() {
            form.type_when_digit(digit, NOW, utc);
        }
        assert_eq!(
            form.when,
            When::At {
                day: today,
                minute: 5 * 60 + 30
            }
        );
        assert_eq!(
            form.to_task(NOW, utc).map(|t| t.at),
            Err("that time has passed, pick a later one".to_owned())
        );
        form.field = Field::Day;
        form.step_when(1, NOW, utc);
        assert_eq!(
            form.to_task(NOW, utc).map(|t| t.at),
            Ok(Some(NOW + 14 * 3600 + 30 * 60))
        );
        form.field = Field::Minute;
        form.clear_when();
        assert_eq!(form.to_task(NOW, utc).map(|t| t.at), Ok(None));
        assert_eq!(form.field, Field::Day);
    }

    #[test]
    fn times_are_formatted_in_local_time() {
        assert_eq!(format_time(NOW + 3600, NOW, 0), "today 16:00");
        assert_eq!(format_time(NOW + 3600, NOW, 120), "today 18:00");
        assert_eq!(format_time(NOW + 18 * 3600, NOW, 0), "tomorrow 09:00");
        assert_eq!(format_time(NOW + 7 * 86400, NOW, 0), "Mon 10-19 15:00");
        assert_eq!(format_time(NOW + 90 * 86400, NOW, 0), "2027-01-10 15:00");
        assert_eq!(format_duration(3 * 3600 + 5 * 60), "3h 5m");
        assert_eq!(format_duration(2 * 86400), "2d");
        assert_eq!(parse_numeric_offset("+0530"), Some(330));
        assert_eq!(parse_numeric_offset("-0700"), Some(-420));
        assert_eq!(parse_numeric_offset("UTC"), None);
    }

    #[test]
    fn the_prompt_is_passed_to_the_agent() {
        assert_eq!(
            build_command("claude", "fix the bug"),
            Ok(("claude".to_owned(), vec!["fix the bug".to_owned()]))
        );
        assert_eq!(
            build_command("", "hi"),
            Ok(("claude".to_owned(), vec!["hi".to_owned()]))
        );
        assert_eq!(
            build_command(
                "\"C:\\Program Files\\x\\agent.exe\" --model 'big one'",
                "hi"
            ),
            Ok((
                "C:\\Program Files\\x\\agent.exe".to_owned(),
                vec!["--model".to_owned(), "big one".to_owned(), "hi".to_owned()]
            ))
        );
        assert_eq!(
            build_command("gemini -i {prompt} --yolo", "hi \"there\""),
            Ok((
                "gemini".to_owned(),
                vec![
                    "-i".to_owned(),
                    "hi \"there\"".to_owned(),
                    "--yolo".to_owned()
                ]
            ))
        );
    }

    #[test]
    fn tasks_round_trip_through_kdl() {
        let tasks = vec![
            Task {
                id: 1_791_817_200_123_456_789,
                prompt: "say \"hi\"\nand \\ bye".to_owned(),
                cwd: "C:\\Users\\me\\repo".to_owned(),
                agent: "claude".to_owned(),
                at: Some(NOW),
                usage_below: Some(80),
                last_run: Some(NOW + 5),
                last_session: Some("main".to_owned()),
                last_pane: Some(3),
                run_status: Some(RunStatus::Exited(Some(-1))),
                run_updated: Some(NOW + 60),
                finished_before: true,
                notify_every_turn: true,
            },
            Task {
                id: 3,
                run_status: Some(RunStatus::Done),
                ..Default::default()
            },
            Task {
                id: 2,
                prompt: "p".to_owned(),
                cwd: "/home/me".to_owned(),
                agent: "codex".to_owned(),
                ..Default::default()
            },
        ];
        assert_eq!(from_kdl(&to_kdl(&tasks)), Ok(tasks));
        assert_eq!(from_kdl(""), Ok(vec![]));
    }

    #[test]
    fn the_usage_threshold_steps_and_is_typed() {
        let mut form = TaskForm::new("p", "/".to_owned(), false);
        assert_eq!(form.usage_below, 100);
        form.step_usage(1);
        assert_eq!(form.usage_below, 90);
        form.step_usage(2);
        assert_eq!(form.usage_below, 70);
        form.step_usage(-5);
        assert_eq!(form.usage_below, 100);
        form.field = Field::Usage;
        form.type_when_digit('7', NOW, 0);
        form.type_when_digit('5', NOW, 0);
        assert_eq!(form.usage_below, 75);
        form.step_usage(1);
        assert_eq!(form.usage_below, 70);
        // only for tasks that wait for usage
        assert_eq!(form.to_task(NOW, 0).map(|t| t.usage_below), Ok(None));
        form.when = When::Usage;
        assert_eq!(form.to_task(NOW, 0).map(|t| t.usage_below), Ok(Some(70)));
        form.clear_when();
        assert_eq!(form.usage_below, 100);
        // editing it again: still waiting for usage, even once it ran
        let task = Task {
            last_run: Some(NOW + 5),
            ..form.to_task(NOW, 0).unwrap()
        };
        assert_eq!(TaskForm::edit(&task, NOW + 60, 0, false).when, When::Usage);
        // a task waiting for usage is never missed
        let waiting = Task {
            at: Some(NOW),
            usage_below: Some(50),
            ..Default::default()
        };
        assert!(waiting.is_due(NOW + 7 * 86400));
        assert!(!waiting.is_missed(NOW + 7 * 86400));
    }

    #[test]
    fn claude_runs_report_how_they_go() {
        let task = Task {
            id: 7,
            prompt: "fix it".to_owned(),
            agent: "C:\\tools\\Claude.exe --model opus".to_owned(),
            ..Default::default()
        };
        let windows = HostCacheDir {
            path: "C:\\Users\\O'Brien\\cache\\".to_owned(),
            windows: true,
        };
        let (program, args) = task.launch_command(42, Some(&windows)).unwrap();
        assert_eq!(program, "C:\\tools\\Claude.exe");
        assert_eq!(args[0], "--settings");
        assert!(args[1].contains(
            r#""command":"powershell.exe","args":["-NoProfile","-NonInteractive","-Command","Set-Content -LiteralPath 'C:\\Users\\O''Brien\\cache\\ai_task_status\\7-42' -Value 'done'"],"async":true"#
        ), "{}", args[1]);
        assert!(args[1].contains(r#""UserPromptSubmit""#));
        // with the hook that tracks the session
        let settings: serde_json::Value = serde_json::from_str(&args[1]).unwrap();
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert_eq!(
            settings["hooks"]["SessionEnd"][0]["hooks"][0]["command"],
            "zellij --claude-session-hook \"C:\\Users\\O'Brien\\cache\" 7-42"
        );
        assert_eq!(&args[2..], ["--model", "opus", "fix it"]);
        let unix = HostCacheDir {
            path: "/home/me/.cache/zellij/zellij_command-palette/plugin_cache".to_owned(),
            windows: false,
        };
        let (_, args) = task.launch_command(42, Some(&unix)).unwrap();
        assert!(args[1].contains(
            r#""command":"sh","args":["-c","printf '%s' \"$1\" > \"$2\"","sh","done","/home/me/.cache/zellij/zellij_command-palette/plugin_cache/ai_task_status/7-42"]"#
        ), "{}", args[1]);
        // without a place to report to, or for another agent: no hooks
        assert_eq!(task.launch_command(42, None).unwrap().1.len(), 3);
        let other = Task {
            agent: "codex".to_owned(),
            ..task.clone()
        };
        assert_eq!(
            other.launch_command(42, Some(&unix)).unwrap().1,
            vec!["fix it".to_owned()]
        );
        assert_eq!(
            parse_status_file("7-42", "done\r\n"),
            Some(StatusReport {
                task_id: 7,
                run: 42,
                status: RunStatus::Done
            })
        );
        assert_eq!(parse_status_file("7-42", ""), None);
        assert_eq!(parse_status_file("notes.txt", "done"), None);
    }

    #[test]
    fn a_run_is_told_about_when_it_first_finishes() {
        let mut task = Task {
            last_run: Some(42),
            run_status: Some(RunStatus::Running),
            ..Default::default()
        };
        // a report about an earlier run
        assert!(!task.report(41, RunStatus::Done, 100));
        assert_eq!(task.run_status, Some(RunStatus::Running));
        assert!(task.report(42, RunStatus::Done, 100));
        assert_eq!(task.run_updated, Some(100));
        // typing more in its session, then Claude finishing again
        assert!(!task.report(42, RunStatus::Running, 200));
        assert!(!task.report(42, RunStatus::Done, 300));
        // quitting Claude afterwards
        assert!(!task.report(42, RunStatus::Exited(Some(0)), 400));
        assert_eq!(task.run_status, Some(RunStatus::Exited(Some(0))));
        assert!(!task.report(42, RunStatus::Running, 500));
        // told about every turn
        let mut chatty = Task {
            last_run: Some(42),
            run_status: Some(RunStatus::Running),
            notify_every_turn: true,
            ..Default::default()
        };
        assert!(chatty.report(42, RunStatus::Done, 100));
        assert!(!chatty.report(42, RunStatus::Running, 200));
        assert!(chatty.report(42, RunStatus::Done, 300));
        assert!(!chatty.report(42, RunStatus::Exited(Some(0)), 400));
        // editing a task keeps how its run went
        let mut tasks = vec![chatty.clone()];
        upsert(&mut tasks, Task::default());
        assert_eq!(tasks[0].run_status, Some(RunStatus::Exited(Some(0))));
        assert_eq!(tasks[0].last_run, Some(42));
        assert!(!tasks[0].notify_every_turn, "the setting is the edited one");
        // an agent without hooks: told about when it exits
        let mut other = Task {
            last_run: Some(1),
            run_status: Some(RunStatus::Running),
            ..Default::default()
        };
        assert!(other.report(1, RunStatus::Exited(Some(2)), 10));
    }

    #[test]
    fn scheduled_tasks_are_due_once() {
        let task = Task {
            at: Some(NOW),
            ..Default::default()
        };
        assert!(!task.is_due(NOW - 1));
        assert!(task.is_due(NOW));
        assert!(task.is_due(NOW + MISSED_AFTER_SECONDS));
        assert!(task.is_missed(NOW + MISSED_AFTER_SECONDS + 1));
        let ran = Task {
            last_run: Some(NOW + 3),
            ..task.clone()
        };
        assert!(!ran.is_due(NOW + 10));
        assert!(!ran.is_missed(NOW + MISSED_AFTER_SECONDS + 1));
        let manual = Task::default();
        assert!(!manual.is_due(NOW));
    }
}
