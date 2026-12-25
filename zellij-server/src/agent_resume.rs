//! Resuming the AI agents of a session's panes when it is resurrected (eg. after the computer
//! restarted): when the session is saved, the agent running in a pane is found among the pane's
//! processes, and the pane is saved with the command that resumes its conversation instead of
//! the one that started it (which would start a new one).
//!
//! Each agent tells which conversation a process is in its own way:
//!
//! - Claude Code writes `~/.claude/sessions/<pid>.json`, with its `sessionId`; resumed with
//!   `claude --resume <id>`.
//! - Antigravity (`agy`) holds `~/.gemini/antigravity-cli/presence/<conversation>.lock` open
//!   (the files stay once it exits); resumed with `agy --conversation <id>`.
//! - Codex writes `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`, whose first line
//!   says the session's id and folder, and keeps it open; resumed with `codex resume <id>`.
//! - OpenCode, resumed with `opencode --session <id>` when its command line has the id, else
//!   with `--continue` (its last session in the folder).
//!
//! The rest of the command line is kept but for its prompt (it would be sent again) and the
//! options that pick a conversation. Agents run for one prompt only (eg. `claude -p`) are not
//! resumed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Agy,
    OpenCode,
}

impl Agent {
    /// Its key, as the agents registry (`zellij_utils::ai_agents`) has it.
    pub fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "antigravity",
            Agent::OpenCode => "opencode",
        }
    }

    /// The agent a process runs, from the name of its executable.
    pub fn of_executable(name: &str) -> Option<Agent> {
        let name = name.to_ascii_lowercase();
        // (Claude Code renames its executable aside when it updates itself: claude.exe.old.123)
        let stem = name.split('.').next().unwrap_or("");
        match stem {
            "claude" => Some(Agent::Claude),
            "codex" => Some(Agent::Codex),
            "agy" => Some(Agent::Agy),
            "opencode" => Some(Agent::OpenCode),
            _ => None,
        }
    }
}

/// A process, as much of it as is needed here.
#[derive(Debug, Clone, Default)]
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    /// The file name of its executable (eg. `claude.exe`).
    pub name: String,
    pub cmd: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// When it started (seconds since the epoch).
    pub start_time: u64,
}

/// Where the agents keep what tells their conversations apart.
#[derive(Debug, Clone)]
pub struct Places {
    pub claude_sessions: PathBuf,
    /// Claude Code's transcripts, `<projects>/<folder>/<session id>.jsonl`
    pub claude_projects: PathBuf,
    pub agy_presence: PathBuf,
    pub codex_sessions: PathBuf,
}

impl Places {
    pub fn in_home(home: &Path) -> Self {
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".claude"));
        let codex = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".codex"));
        Places {
            claude_sessions: claude.join("sessions"),
            claude_projects: claude.join("projects"),
            agy_presence: home
                .join(".gemini")
                .join("antigravity-cli")
                .join("presence"),
            codex_sessions: codex.join("sessions"),
        }
    }

    pub fn of_user() -> Option<Self> {
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
        Some(Places::in_home(Path::new(&home)))
    }
}

/// Which of `paths` a process has open (see `open_files`).
pub trait OpenFiles {
    fn open_among(&self, pid: u32, paths: &[PathBuf]) -> Option<PathBuf>;
}

/// The files the processes have open, as the system tells (not on every system: then nothing).
pub struct SystemOpenFiles;

impl OpenFiles for SystemOpenFiles {
    fn open_among(&self, pid: u32, paths: &[PathBuf]) -> Option<PathBuf> {
        open_files::open_among(pid, paths)
    }
}

/// An AI agent running in a pane: its conversation, and the command that resumes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneAgent {
    pub agent: Agent,
    /// The conversation's id, if it can be told (OpenCode's often cannot: it is resumed with
    /// `--continue`)
    pub id: Option<String>,
    /// The title the agent gave the conversation (Claude Code's session name)
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub resume: Vec<String>,
}

impl PaneAgent {
    /// As the panes tell the plugins (only with a conversation id).
    pub fn conversation(&self) -> Option<zellij_utils::data::AgentConversation> {
        Some(zellij_utils::data::AgentConversation {
            agent: self.agent.key().to_owned(),
            id: self.id.clone()?,
            title: self.title.clone(),
            cwd: self.cwd.clone(),
        })
    }
}

/// For each `(terminal_id, pid)` pane, the command that resumes the agent running in it, if one
/// does (and its conversation can be told).
#[cfg(test)]
pub fn resume_commands(
    procs: &[Proc],
    panes: &[(u32, u32)],
    places: &Places,
    open_files: &dyn OpenFiles,
) -> HashMap<u32, Vec<String>> {
    pane_agents(procs, panes, places, open_files)
        .into_iter()
        .map(|(terminal_id, agent)| (terminal_id, agent.resume))
        .collect()
}

/// For each `(terminal_id, pid)` pane, the AI agent running in it, if one does (and it is a
/// conversation, not eg. `claude -p`).
pub fn pane_agents(
    procs: &[Proc],
    panes: &[(u32, u32)],
    places: &Places,
    open_files: &dyn OpenFiles,
) -> HashMap<u32, PaneAgent> {
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for proc in procs {
        if let Some(parent) = proc.parent {
            children.entry(parent).or_default().push(proc);
        }
    }
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut commands = HashMap::new();
    for &(terminal_id, pid) in panes {
        // (the closest first: an agent's own helper processes - eg. Claude Code's - are agents
        // by their name too, but cannot be resumed, and are passed over)
        let found = agents_in(pid, &by_pid, &children)
            .into_iter()
            .find_map(|(agent, proc)| pane_agent(agent, proc, places, open_files));
        if let Some(found) = found {
            commands.insert(terminal_id, found);
        }
    }
    commands
}

/// The agents among the pane's process (itself included) and its descendants, the closest
/// first.
fn agents_in<'a>(
    pid: u32,
    by_pid: &HashMap<u32, &'a Proc>,
    children: &HashMap<u32, Vec<&'a Proc>>,
) -> Vec<(Agent, &'a Proc)> {
    let mut agents = vec![];
    let mut queue = VecDeque::from([pid]);
    let mut seen = HashSet::new();
    while let Some(pid) = queue.pop_front() {
        if !seen.insert(pid) {
            continue;
        }
        if let Some(proc) = by_pid.get(&pid) {
            if let Some(agent) = Agent::of_executable(&proc.name) {
                agents.push((agent, *proc));
            }
        }
        let mut kids: Vec<&&Proc> = children
            .get(&pid)
            .map(|k| k.iter().collect())
            .unwrap_or_default();
        kids.sort_by_key(|p| (p.start_time, p.pid));
        queue.extend(kids.into_iter().map(|p| p.pid));
    }
    agents
}

fn pane_agent(
    agent: Agent,
    proc: &Proc,
    places: &Places,
    open_files: &dyn OpenFiles,
) -> Option<PaneAgent> {
    let cwd = proc
        .cwd
        .as_ref()
        .map(|cwd| cwd.to_string_lossy().into_owned());
    let found =
        |id: Option<String>, title: Option<String>, cwd: Option<String>, resume| PaneAgent {
            agent,
            id,
            title,
            cwd,
            resume,
        };
    let (program, args) = proc.cmd.split_first()?;
    match agent {
        Agent::Claude => {
            if has_any(args, &["-p", "--print"]) || is_claude_helper(args) {
                return None;
            }
            let file = claude_session_file(proc.pid, &places.claude_sessions);
            let id = file
                .as_ref()
                .map(|f| f.id.clone())
                .or_else(|| option_value(args, &["--session-id", "--resume", "-r"]))?;
            let mut command = vec![program.clone()];
            command.extend(keep_options(
                args,
                CLAUDE_VALUE_OPTIONS,
                CLAUDE_LIST_OPTIONS,
                CLAUDE_DROPPED,
            ));
            // (a conversation with nothing said in it yet has no transcript, and cannot be
            // resumed: Claude Code is started anew)
            if claude_transcript_exists(&places.claude_projects, &id) != Some(false) {
                command.extend(["--resume".to_owned(), id.clone()]);
            }
            let (title, file_cwd) = file.map(|f| (f.title, f.cwd)).unwrap_or_default();
            Some(found(Some(id), title, file_cwd.or(cwd), command))
        },
        Agent::Agy => {
            if has_any(args, &["-p", "--print", "--prompt"]) {
                return None;
            }
            let id = option_value(args, &["--conversation", "--resume", "-r"])
                .or_else(|| agy_conversation(proc, &places.agy_presence, open_files))?;
            let mut command = vec![program.clone()];
            command.extend(keep_options(args, AGY_VALUE_OPTIONS, &[], AGY_DROPPED));
            command.extend(["--conversation".to_owned(), id.clone()]);
            Some(found(Some(id), None, cwd, command))
        },
        Agent::Codex => {
            let subcommand = args.iter().find(|a| !a.starts_with('-'));
            // (`codex exec`: one prompt, not interactive)
            if matches!(subcommand.map(String::as_str), Some("exec" | "e")) {
                return None;
            }
            let id = codex_id_in_args(args)
                .or_else(|| codex_session(proc, &places.codex_sessions, open_files))?;
            let mut command = vec![program.clone()];
            command.extend(keep_options(args, CODEX_VALUE_OPTIONS, &[], CODEX_DROPPED));
            command.extend(["resume".to_owned(), id.clone()]);
            Some(found(Some(id), None, cwd, command))
        },
        Agent::OpenCode => {
            // (`opencode [folder]` is its interactive one; its subcommands run a prompt, a
            // server...)
            let subcommand = args.iter().find(|a| !a.starts_with('-'));
            if subcommand.is_some_and(|s| OPENCODE_SUBCOMMANDS.contains(&s.as_str())) {
                return None;
            }
            let mut command = vec![program.clone()];
            command.extend(keep_options(
                args,
                OPENCODE_VALUE_OPTIONS,
                &[],
                OPENCODE_DROPPED,
            ));
            let id = option_value(args, &["--session", "-s"]);
            match &id {
                Some(id) => command.extend(["--session".to_owned(), id.clone()]),
                None => command.push("--continue".to_owned()),
            }
            Some(found(id, None, cwd, command))
        },
    }
}

/// Claude Code's processes that are not a conversation: its background terminal host, its
/// daemon, its browser extension's host, its MCP server, its updater...
fn is_claude_helper(args: &[String]) -> bool {
    let first = args.first().map(String::as_str).unwrap_or("");
    matches!(
        first,
        "daemon" | "mcp" | "update" | "doctor" | "install" | "config" | "setup-token" | "plugin"
    ) || has_any(
        args,
        &[
            "--bg-pty-host",
            "--chrome-native-host",
            "--ant-search-server",
        ],
    )
}

const OPENCODE_SUBCOMMANDS: &[&str] = &[
    "run",
    "serve",
    "web",
    "acp",
    "attach",
    "auth",
    "mcp",
    "models",
    "stats",
    "export",
    "import",
    "github",
    "pr",
    "agent",
    "upgrade",
    "uninstall",
    "debug",
    "session",
];

// the options that take a value (kept with it), and those that pick a conversation or run a
// prompt (dropped, with their value if they take one), by agent
const CLAUDE_VALUE_OPTIONS: &[&str] = &[
    "--model",
    "--effort",
    "--fallback-model",
    "--permission-mode",
    "--add-dir",
    "--settings",
    "--setting-sources",
    "--mcp-config",
    "--agent",
    "--agents",
    "--allowedTools",
    "--allowed-tools",
    "--disallowedTools",
    "--disallowed-tools",
    "--append-system-prompt",
    "--system-prompt",
    "--plugin-dir",
    "--betas",
    "--debug-file",
];
// (of those, the ones that take every word up to the next option, as Claude Code reads them)
const CLAUDE_LIST_OPTIONS: &[&str] = &[
    "--add-dir",
    "--allowedTools",
    "--allowed-tools",
    "--disallowedTools",
    "--disallowed-tools",
    "--mcp-config",
    "--betas",
];
const CLAUDE_DROPPED: &[(&str, bool)] = &[
    ("--resume", true),
    ("-r", true),
    ("--continue", false),
    ("-c", false),
    ("--session-id", true),
    ("--fork-session", false),
    // (it would answer by itself once resumed)
    ("--reply-on-resume", false),
];
const AGY_VALUE_OPTIONS: &[&str] = &[
    "--add-dir",
    "--agent",
    "--effort",
    "--mode",
    "--model",
    "--project",
    "--settings",
    "--log-file",
];
const AGY_DROPPED: &[(&str, bool)] = &[
    ("--conversation", true),
    ("--resume", true),
    ("-r", true),
    ("--continue", false),
    ("-c", false),
    ("--prompt-interactive", true),
    ("-i", true),
    ("--new-project", false),
];
const CODEX_VALUE_OPTIONS: &[&str] = &[
    "--model",
    "-m",
    "--config",
    "-c",
    "--profile",
    "-p",
    "--sandbox",
    "-s",
    "--ask-for-approval",
    "-a",
    "--cd",
    "-C",
    "--add-dir",
    "--local-provider",
];
const CODEX_DROPPED: &[(&str, bool)] = &[("--last", false), ("--image", true), ("-i", true)];
const OPENCODE_VALUE_OPTIONS: &[&str] = &[
    "--model",
    "-m",
    "--agent",
    "--port",
    "--hostname",
    "--log-level",
];
const OPENCODE_DROPPED: &[(&str, bool)] = &[
    ("--session", true),
    ("-s", true),
    ("--continue", false),
    ("-c", false),
    ("--prompt", true),
    ("--fork", false),
];

/// The options of a command line, without its words (its prompt, subcommands) and the dropped
/// options: `(name, takes a value)`.
fn keep_options(
    args: &[String],
    value_options: &[&str],
    list_options: &[&str],
    dropped: &[(&str, bool)],
) -> Vec<String> {
    let mut kept = vec![];
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') || arg == "-" {
            continue;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, _)) => (name, true),
            None => (arg.as_str(), false),
        };
        if let Some((_, takes_value)) = dropped.iter().find(|(n, _)| *n == name) {
            if *takes_value && !inline_value {
                args.next_if(|next| !next.starts_with('-'));
            }
            continue;
        }
        kept.push(arg.clone());
        if value_options.contains(&name) && !inline_value {
            if let Some(value) = args.next() {
                kept.push(value.clone());
            }
            if list_options.contains(&name) {
                while let Some(value) = args.next_if(|next| !next.starts_with('-')) {
                    kept.push(value.clone());
                }
            }
        }
    }
    kept
}

fn has_any(args: &[String], names: &[&str]) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|a| names.contains(&a.split('=').next().unwrap_or("")))
}

/// The value of the first of these options (`--name value` or `--name=value`).
fn option_value(args: &[String], names: &[&str]) -> Option<String> {
    let mut args = args.iter().take_while(|a| *a != "--");
    while let Some(arg) = args.next() {
        match arg.split_once('=') {
            Some((name, value)) if names.contains(&name) && !value.is_empty() => {
                return Some(value.to_owned())
            },
            None if names.contains(&arg.as_str()) => {
                return args.next().filter(|v| !v.starts_with('-')).cloned();
            },
            _ => {},
        }
    }
    None
}

/// What `~/.claude/sessions/<pid>.json` says of a Claude Code process's conversation.
struct ClaudeSessionFile {
    id: String,
    title: Option<String>,
    cwd: Option<String>,
}

fn claude_session_file(pid: u32, sessions: &Path) -> Option<ClaudeSessionFile> {
    let text = fs::read_to_string(sessions.join(format!("{}.json", pid))).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    // (the file of an earlier process with the same pid would have another pid in it)
    if json.get("pid").and_then(|p| p.as_u64()) != Some(pid as u64) {
        return None;
    }
    // (a background job; or a session handed over to one: the conversation goes on there, as
    // another session, and the file is no longer updated)
    let interactive = json
        .get("kind")
        .and_then(|k| k.as_str())
        .map_or(true, |k| k == "interactive");
    if !interactive || json.get("parkedJobId").is_some_and(|j| !j.is_null()) {
        return None;
    }
    let text_of = |key: &str| {
        json.get(key)
            .and_then(|v| v.as_str())
            .filter(|v| !v.trim().is_empty())
            .map(str::to_owned)
    };
    Some(ClaudeSessionFile {
        id: text_of("sessionId")?,
        title: text_of("name"),
        cwd: text_of("cwd"),
    })
}

/// Whether Claude Code has a transcript of the conversation (in the folder of any project), or
/// `None` if its transcripts cannot be read.
fn claude_transcript_exists(projects: &Path, id: &str) -> Option<bool> {
    let file_name = format!("{}.jsonl", id);
    let folders = fs::read_dir(projects).ok()?;
    Some(
        folders
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.path().join(&file_name).is_file()),
    )
}

/// `codex resume <id>`.
fn codex_id_in_args(args: &[String]) -> Option<String> {
    let resume = args.iter().position(|a| a == "resume")?;
    args[resume + 1..]
        .iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
}

fn modified(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The conversation an agy process is in: the presence lock it holds, else the only one written
/// since it started.
fn agy_conversation(proc: &Proc, presence: &Path, open_files: &dyn OpenFiles) -> Option<String> {
    let mut locks: Vec<(u64, PathBuf)> = fs::read_dir(presence)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "lock"))
        .map(|p| (modified(&p), p))
        .collect();
    locks.sort_by(|a, b| b.0.cmp(&a.0));
    locks.truncate(64);
    let paths: Vec<PathBuf> = locks.iter().map(|(_, p)| p.clone()).collect();
    let lock = open_files.open_among(proc.pid, &paths).or_else(|| {
        let since_start: Vec<&PathBuf> = locks
            .iter()
            .filter(|(time, _)| *time + 2 >= proc.start_time)
            .map(|(_, p)| p)
            .collect();
        match since_start.as_slice() {
            [only] => Some((*only).clone()),
            _ => None,
        }
    })?;
    Some(lock.file_stem()?.to_string_lossy().into_owned())
}

/// The rollout files written since the process started (in the folders of those days).
fn codex_rollouts_since(sessions: &Path, since: u64) -> Vec<(u64, PathBuf)> {
    let mut found = vec![];
    let walk = |dir: &Path| -> Vec<PathBuf> {
        fs::read_dir(dir)
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    };
    for year in walk(sessions) {
        for month in walk(&year) {
            for day in walk(&month) {
                if modified(&day) + 2 < since {
                    continue;
                }
                for file in walk(&day) {
                    let name = file.file_name().map(|n| n.to_string_lossy().into_owned());
                    if !name.is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl")) {
                        continue;
                    }
                    let time = modified(&file);
                    if time + 2 >= since {
                        found.push((time, file));
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found
}

/// The session id and folder a rollout file starts with.
fn codex_rollout_meta(file: &Path) -> Option<(String, Option<String>)> {
    use std::io::{BufRead, BufReader};
    let mut line = String::new();
    BufReader::new(fs::File::open(file).ok()?)
        .read_line(&mut line)
        .ok()?;
    let json: serde_json::Value = serde_json::from_str(&line).ok()?;
    let payload = json.get("payload")?;
    let id = payload
        .get("id")
        .or_else(|| payload.get("session_id"))?
        .as_str()?
        .to_owned();
    let cwd = payload
        .get("cwd")
        .and_then(|c| c.as_str())
        .map(str::to_owned);
    Some((id, cwd))
}

fn same_folder(a: &str, b: &Path) -> bool {
    let normalize = |p: &str| {
        let p = p.trim_end_matches(['/', '\\']).replace('\\', "/");
        if cfg!(windows) {
            p.to_lowercase()
        } else {
            p
        }
    };
    normalize(a) == normalize(&b.to_string_lossy())
}

/// The session a Codex process is in: the rollout file it holds, else the last one written
/// since it started in its folder.
fn codex_session(proc: &Proc, sessions: &Path, open_files: &dyn OpenFiles) -> Option<String> {
    let rollouts = codex_rollouts_since(sessions, proc.start_time);
    let paths: Vec<PathBuf> = rollouts.iter().map(|(_, p)| p.clone()).collect();
    if let Some(file) = open_files.open_among(proc.pid, &paths) {
        return codex_rollout_meta(&file).map(|(id, _)| id);
    }
    let cwd = proc.cwd.as_ref()?;
    rollouts
        .iter()
        .find_map(|(_, file)| match codex_rollout_meta(file)? {
            (id, Some(folder)) if same_folder(&folder, cwd) => Some(id),
            _ => None,
        })
}

/// The command running in a pane whose process is `pid`, where the system cannot tell the
/// terminal's foreground process (Windows): the agent among its children if there is one, else
/// the child that started first - not what runs for a moment on the side, such as the console
/// host, or the Claude Code hooks that a pane running Claude directly is the parent of.
pub fn foreground_command(procs: &[Proc], pid: u32) -> Option<Vec<String>> {
    let mut children: Vec<&Proc> = procs
        .iter()
        .filter(|p| p.parent == Some(pid) && p.pid != pid && !p.cmd.is_empty())
        .filter(|p| !is_helper(p))
        .collect();
    children.sort_by_key(|p| (Agent::of_executable(&p.name).is_none(), p.start_time, p.pid));
    children.first().map(|p| p.cmd.clone())
}

fn is_helper(proc: &Proc) -> bool {
    let name = proc.name.to_ascii_lowercase();
    if matches!(name.as_str(), "conhost.exe" | "openconsole.exe") {
        return true;
    }
    proc.cmd.iter().any(|arg| {
        arg.contains("--claude-session-hook")
            || arg.contains("--claude-session-processes")
            || arg.contains("--claude-session-interrupts")
    })
}

/// The processes of the system, for `resume_commands`.
#[cfg(test)]
pub fn system_processes() -> Vec<Proc> {
    processes(None)
}

/// The processes of the system, with the command line and folder of only `roots` and their
/// descendants (reading those of every process takes most of the time, on Windows most of all).
pub fn system_processes_under(roots: &[u32]) -> Vec<Proc> {
    processes(Some(roots))
}

fn processes(roots: Option<&[u32]>) -> Vec<Proc> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let details = ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::Always)
        .with_cwd(UpdateKind::Always);
    let mut system = System::new();
    match roots {
        None => {
            system.refresh_processes_specifics(ProcessesToUpdate::All, true, details);
        },
        Some(roots) => {
            // (names, parents and start times come with the list itself)
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
            for (pid, process) in system.processes() {
                if let Some(parent) = process.parent() {
                    children
                        .entry(parent.as_u32())
                        .or_default()
                        .push(pid.as_u32());
                }
            }
            let mut wanted = vec![];
            let mut seen = HashSet::new();
            let mut queue: VecDeque<u32> = roots.iter().copied().collect();
            while let Some(pid) = queue.pop_front() {
                if seen.insert(pid) {
                    wanted.push(Pid::from_u32(pid));
                    queue.extend(children.get(&pid).into_iter().flatten().copied());
                }
            }
            system.refresh_processes_specifics(ProcessesToUpdate::Some(&wanted), false, details);
        },
    }
    system
        .processes()
        .values()
        .map(|p| Proc {
            pid: p.pid().as_u32(),
            parent: p.parent().map(|p| p.as_u32()),
            name: p.name().to_string_lossy().into_owned(),
            cmd: p
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect(),
            cwd: p.cwd().map(Path::to_path_buf),
            start_time: p.start_time(),
        })
        .collect()
}

mod open_files {
    use std::path::PathBuf;

    #[cfg(target_os = "linux")]
    pub fn open_among(pid: u32, paths: &[PathBuf]) -> Option<PathBuf> {
        let fds = std::fs::read_dir(format!("/proc/{}/fd", pid)).ok()?;
        let open: Vec<PathBuf> = fds
            .flatten()
            .filter_map(|fd| std::fs::read_link(fd.path()).ok())
            .collect();
        paths.iter().find(|p| open.contains(p)).cloned()
    }

    /// With the Restart Manager, which tells the processes that have a file open.
    #[cfg(windows)]
    pub fn open_among(pid: u32, paths: &[PathBuf]) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::RestartManager::{
            RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
            RM_PROCESS_INFO,
        };
        const ERROR_MORE_DATA: u32 = 234;
        for path in paths {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide.push(0);
            let mut session = 0u32;
            let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
            // SAFETY: the buffers outlive the calls, and the session is ended below
            unsafe {
                if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
                    return None;
                }
                let files = [wide.as_ptr()];
                let mut holds = false;
                if RmRegisterResources(
                    session,
                    1,
                    files.as_ptr(),
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                ) == 0
                {
                    let mut needed = 0u32;
                    let mut count = 0u32;
                    let mut reasons = 0u32;
                    let result = RmGetList(
                        session,
                        &mut needed,
                        &mut count,
                        std::ptr::null_mut(),
                        &mut reasons,
                    );
                    if result == ERROR_MORE_DATA && needed > 0 {
                        let mut infos: Vec<RM_PROCESS_INFO> =
                            (0..needed).map(|_| std::mem::zeroed()).collect();
                        count = needed;
                        if RmGetList(
                            session,
                            &mut needed,
                            &mut count,
                            infos.as_mut_ptr(),
                            &mut reasons,
                        ) == 0
                        {
                            holds = infos[..count as usize]
                                .iter()
                                .any(|info| info.Process.dwProcessId == pid);
                        }
                    }
                }
                RmEndSession(session);
                if holds {
                    return Some(path.clone());
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub fn open_among(_pid: u32, _paths: &[PathBuf]) -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
#[path = "./unit/agent_resume_tests.rs"]
mod agent_resume_tests;
