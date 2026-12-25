use super::*;
use std::cell::RefCell;

fn proc(pid: u32, parent: Option<u32>, name: &str, cmd: &[&str], start_time: u64) -> Proc {
    Proc {
        pid,
        parent,
        name: name.to_owned(),
        cmd: cmd.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        start_time,
    }
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| s.to_string()).collect()
}

/// Says a process holds one file, or nothing; remembers what it was asked about.
struct FakeOpenFiles {
    held: Option<(u32, PathBuf)>,
    asked: RefCell<Vec<PathBuf>>,
}

impl FakeOpenFiles {
    fn none() -> Self {
        FakeOpenFiles {
            held: None,
            asked: RefCell::new(vec![]),
        }
    }
    fn holding(pid: u32, path: PathBuf) -> Self {
        FakeOpenFiles {
            held: Some((pid, path)),
            asked: RefCell::new(vec![]),
        }
    }
}

impl OpenFiles for FakeOpenFiles {
    fn open_among(&self, pid: u32, paths: &[PathBuf]) -> Option<PathBuf> {
        self.asked.borrow_mut().extend(paths.iter().cloned());
        match &self.held {
            Some((held_pid, path)) if *held_pid == pid && paths.contains(path) => {
                Some(path.clone())
            },
            _ => None,
        }
    }
}

fn places(home: &Path) -> Places {
    Places {
        claude_sessions: home.join(".claude").join("sessions"),
        claude_projects: home.join(".claude").join("projects"),
        agy_presence: home
            .join(".gemini")
            .join("antigravity-cli")
            .join("presence"),
        codex_sessions: home.join(".codex").join("sessions"),
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[test]
fn agents_are_told_by_their_executable() {
    assert_eq!(Agent::of_executable("claude.exe"), Some(Agent::Claude));
    assert_eq!(Agent::of_executable("claude"), Some(Agent::Claude));
    // (renamed aside by Claude Code's updater, still running)
    assert_eq!(
        Agent::of_executable("claude.exe.old.1797365362521.8580"),
        Some(Agent::Claude)
    );
    assert_eq!(Agent::of_executable("Codex.EXE"), Some(Agent::Codex));
    assert_eq!(Agent::of_executable("agy.exe"), Some(Agent::Agy));
    assert_eq!(Agent::of_executable("opencode"), Some(Agent::OpenCode));
    assert_eq!(Agent::of_executable("claudette"), None);
    assert_eq!(Agent::of_executable("pwsh.exe"), None);
}

#[test]
fn claude_resumes_its_session_with_its_options_but_not_its_prompt() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("4242.json"),
        r#"{"pid":4242,"sessionId":"4b6165b5-eed4","cwd":"C:\\src"}"#,
    );
    let procs = vec![
        proc(100, None, "pwsh.exe", &["pwsh.exe"], 10),
        proc(
            4242,
            Some(100),
            "claude.exe",
            &[
                "C:\\bin\\claude.exe",
                "--dangerously-skip-permissions",
                "--model",
                "opus",
                "--continue",
                "fix the bug",
            ],
            20,
        ),
        // its hook, running for a moment
        proc(
            5000,
            Some(4242),
            "bash.exe",
            &["bash.exe", "-c", "zellij --claude-session-hook C:\\cache"],
            30,
        ),
    ];
    let commands = resume_commands(&procs, &[(7, 100)], &places, &FakeOpenFiles::none());
    assert_eq!(
        commands.get(&7),
        Some(&strings(&[
            "C:\\bin\\claude.exe",
            "--dangerously-skip-permissions",
            "--model",
            "opus",
            "--resume",
            "4b6165b5-eed4",
        ]))
    );
}

#[test]
fn claude_run_directly_as_the_pane_is_found_too() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("300.json"),
        r#"{"pid":300,"sessionId":"abc"}"#,
    );
    let procs = vec![proc(
        300,
        None,
        "claude.exe",
        &["claude.exe", "--resume", "old-id"],
        1,
    )];
    let commands = resume_commands(&procs, &[(1, 300)], &places, &FakeOpenFiles::none());
    // the conversation it is in now, not the one it was started with
    assert_eq!(
        commands.get(&1),
        Some(&strings(&["claude.exe", "--resume", "abc"]))
    );
}

#[test]
fn a_session_file_of_another_process_with_the_same_pid_is_not_used() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("300.json"),
        r#"{"pid":301,"sessionId":"abc"}"#,
    );
    let procs = vec![proc(300, None, "claude.exe", &["claude.exe"], 1)];
    assert!(resume_commands(&procs, &[(1, 300)], &places, &FakeOpenFiles::none()).is_empty());
}

#[test]
fn a_session_handed_over_to_a_background_job_is_not_resumed() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    // (the conversation goes on in the job, as another session; this file is no longer updated)
    write(
        &places.claude_sessions.join("300.json"),
        r#"{"pid":300,"sessionId":"abc","kind":"interactive","status":"busy","parkedJobId":"e2b5d21d"}"#,
    );
    let procs = vec![proc(300, None, "claude.exe", &["claude.exe"], 1)];
    assert!(resume_commands(&procs, &[(1, 300)], &places, &FakeOpenFiles::none()).is_empty());
}

#[test]
fn agents_run_for_one_prompt_are_not_resumed() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("300.json"),
        r#"{"pid":300,"sessionId":"abc"}"#,
    );
    let procs = vec![
        proc(300, None, "claude.exe", &["claude.exe", "-p", "/usage"], 1),
        proc(400, None, "codex.exe", &["codex.exe", "exec", "do it"], 1),
        proc(500, None, "opencode.exe", &["opencode.exe", "run", "hi"], 1),
        proc(600, None, "agy.exe", &["agy.exe", "--print", "hi"], 1),
    ];
    let panes = [(1, 300), (2, 400), (3, 500), (4, 600)];
    assert!(resume_commands(&procs, &panes, &places, &FakeOpenFiles::none()).is_empty());
}

#[test]
fn agy_resumes_the_conversation_whose_presence_lock_it_holds() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let held = places.agy_presence.join("conv-held.lock");
    write(&held, "");
    write(&places.agy_presence.join("conv-other.lock"), "");
    let procs = vec![proc(
        900,
        None,
        "agy.exe",
        &["agy.exe", "--mode", "auto", "-c"],
        1,
    )];
    let open_files = FakeOpenFiles::holding(900, held);
    let commands = resume_commands(&procs, &[(3, 900)], &places, &open_files);
    assert_eq!(
        commands.get(&3),
        Some(&strings(&[
            "agy.exe",
            "--mode",
            "auto",
            "--conversation",
            "conv-held"
        ]))
    );
}

#[test]
fn agy_started_on_a_conversation_resumes_it() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let procs = vec![proc(
        900,
        None,
        "agy.exe",
        &["agy.exe", "--conversation=c-1", "-i", "keep going"],
        1,
    )];
    let commands = resume_commands(&procs, &[(3, 900)], &places, &FakeOpenFiles::none());
    assert_eq!(
        commands.get(&3),
        Some(&strings(&["agy.exe", "--conversation", "c-1"]))
    );
}

#[test]
fn agy_without_a_lock_it_holds_takes_the_only_one_written_since_it_started() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(&places.agy_presence.join("conv-new.lock"), "");
    let now = modified(&places.agy_presence.join("conv-new.lock"));
    let procs = vec![proc(900, None, "agy.exe", &["agy.exe"], now)];
    let commands = resume_commands(&procs, &[(3, 900)], &places, &FakeOpenFiles::none());
    assert_eq!(
        commands.get(&3),
        Some(&strings(&["agy.exe", "--conversation", "conv-new"]))
    );
    // with two, it cannot tell: started as it was
    write(&places.agy_presence.join("conv-newer.lock"), "");
    assert!(resume_commands(&procs, &[(3, 900)], &places, &FakeOpenFiles::none()).is_empty());
}

fn rollout(places: &Places, name: &str, id: &str, cwd: &str) -> PathBuf {
    let path = places
        .codex_sessions
        .join("2026")
        .join("12")
        .join("19")
        .join(name);
    write(
        &path,
        &format!(
            "{}\n{{\"type\":\"response_item\"}}\n",
            serde_json::json!({
                "timestamp": "2026-12-19T06:18:47.514Z",
                "type": "session_meta",
                "payload": {"id": id, "cwd": cwd},
            })
        ),
    );
    path
}

#[test]
fn codex_resumes_the_session_whose_rollout_it_holds() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let held = rollout(
        &places,
        "rollout-2026-12-19T10-00-00-aaa.jsonl",
        "aaa",
        "/src/a",
    );
    rollout(
        &places,
        "rollout-2026-12-19T10-05-00-bbb.jsonl",
        "bbb",
        "/src/a",
    );
    let mut codex = proc(
        700,
        None,
        "codex.exe",
        &["codex.exe", "-m", "gpt-5", "--full-auto", "refactor"],
        0,
    );
    codex.cwd = Some(PathBuf::from("/src/a"));
    let open_files = FakeOpenFiles::holding(700, held);
    let commands = resume_commands(&[codex], &[(4, 700)], &places, &open_files);
    assert_eq!(
        commands.get(&4),
        Some(&strings(&[
            "codex.exe",
            "-m",
            "gpt-5",
            "--full-auto",
            "resume",
            "aaa"
        ]))
    );
}

#[test]
fn codex_otherwise_resumes_the_last_session_written_in_its_folder() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    rollout(
        &places,
        "rollout-2026-12-19T10-00-00-aaa.jsonl",
        "aaa",
        "/src/a",
    );
    let mut codex = proc(700, None, "codex.exe", &["codex.exe"], 0);
    codex.cwd = Some(PathBuf::from("/src/a/"));
    let commands = resume_commands(
        &[codex.clone()],
        &[(4, 700)],
        &places,
        &FakeOpenFiles::none(),
    );
    assert_eq!(
        commands.get(&4),
        Some(&strings(&["codex.exe", "resume", "aaa"]))
    );
    // another folder's session is not it
    codex.cwd = Some(PathBuf::from("/src/b"));
    assert!(resume_commands(&[codex], &[(4, 700)], &places, &FakeOpenFiles::none()).is_empty());
}

#[test]
fn codex_started_with_resume_keeps_that_session() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let codex = proc(
        700,
        None,
        "codex.exe",
        &["codex.exe", "-c", "model=o3", "resume", "zzz"],
        0,
    );
    let commands = resume_commands(&[codex], &[(4, 700)], &places, &FakeOpenFiles::none());
    assert_eq!(
        commands.get(&4),
        Some(&strings(&["codex.exe", "-c", "model=o3", "resume", "zzz"]))
    );
}

#[test]
fn opencode_resumes_its_session_or_continues_the_last_one() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let procs = vec![
        proc(
            1,
            None,
            "opencode.exe",
            &["opencode.exe", "-m", "x/y", "--session", "ses_1"],
            0,
        ),
        proc(2, None, "opencode.exe", &["opencode.exe", "."], 0),
    ];
    let commands = resume_commands(&procs, &[(1, 1), (2, 2)], &places, &FakeOpenFiles::none());
    assert_eq!(
        commands.get(&1),
        Some(&strings(&[
            "opencode.exe",
            "-m",
            "x/y",
            "--session",
            "ses_1"
        ]))
    );
    assert_eq!(
        commands.get(&2),
        Some(&strings(&["opencode.exe", "--continue"]))
    );
}

#[test]
fn helper_processes_of_an_agent_are_passed_over() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("42.json"),
        r#"{"pid":42,"sessionId":"real"}"#,
    );
    let procs = vec![
        // Claude Code's background terminal host, the real one under it
        proc(
            41,
            None,
            "claude.exe",
            &[
                "claude.exe",
                "--bg-pty-host",
                "\\\\.\\pipe\\x",
                "156",
                "47",
                "--",
                "claude.exe",
                "--session-id",
                "real",
                "--reply-on-resume",
            ],
            0,
        ),
        proc(
            42,
            Some(41),
            "claude.exe",
            &["claude.exe", "--session-id", "real", "--reply-on-resume"],
            1,
        ),
        proc(43, None, "claude.exe", &["claude.exe", "daemon", "run"], 0),
        proc(
            44,
            None,
            "opencode.exe",
            &["opencode.exe", "serve", "--service"],
            0,
        ),
    ];
    let commands = resume_commands(
        &procs,
        &[(1, 41), (2, 43), (3, 44)],
        &places,
        &FakeOpenFiles::none(),
    );
    assert_eq!(
        commands.get(&1),
        Some(&strings(&["claude.exe", "--resume", "real"]))
    );
    assert_eq!(commands.get(&2), None);
    assert_eq!(commands.get(&3), None);
}

#[test]
fn panes_without_an_agent_are_left_alone() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    let procs = vec![
        proc(100, None, "pwsh.exe", &["pwsh.exe"], 0),
        proc(101, Some(100), "btop.exe", &["btop.exe"], 1),
    ];
    assert!(resume_commands(&procs, &[(1, 100)], &places, &FakeOpenFiles::none()).is_empty());
}

#[test]
fn the_foreground_command_on_windows_is_not_a_helper() {
    let procs = vec![
        proc(100, None, "claude.exe", &["claude.exe"], 0),
        proc(101, Some(100), "conhost.exe", &["conhost.exe", "0x4"], 1),
        proc(
            102,
            Some(100),
            "bash.exe",
            &["bash.exe", "-c", "zellij --claude-session-hook C:\\cache"],
            2,
        ),
    ];
    assert_eq!(foreground_command(&procs, 100), None);

    let procs = vec![
        proc(200, None, "pwsh.exe", &["pwsh.exe"], 0),
        proc(201, Some(200), "conhost.exe", &["conhost.exe"], 1),
        proc(202, Some(200), "yazi.exe", &["yazi.exe", "C:\\src"], 2),
        proc(203, Some(200), "rg.exe", &["rg.exe", "todo"], 3),
    ];
    // the one that started first, not whatever else runs for a moment
    assert_eq!(
        foreground_command(&procs, 200),
        Some(strings(&["yazi.exe", "C:\\src"]))
    );

    let procs = vec![
        proc(300, None, "pwsh.exe", &["pwsh.exe"], 0),
        proc(301, Some(300), "node.exe", &["node.exe", "server.js"], 1),
        proc(302, Some(300), "claude.exe", &["claude.exe"], 2),
    ];
    // an agent first
    assert_eq!(
        foreground_command(&procs, 300),
        Some(strings(&["claude.exe"]))
    );
}

#[test]
fn options_are_kept_without_words_and_dropped_options() {
    let kept = keep_options(
        &strings(&[
            "--model",
            "opus",
            "--resume",
            "id",
            "-c",
            "--add-dir=C:\\x",
            "prompt",
            "--",
            "-x",
        ]),
        CLAUDE_VALUE_OPTIONS,
        CLAUDE_LIST_OPTIONS,
        CLAUDE_DROPPED,
    );
    assert_eq!(kept, strings(&["--model", "opus", "--add-dir=C:\\x"]));
    // an option's value is kept with it, and a list's every value (as Claude Code reads them)
    let kept = keep_options(
        &strings(&[
            "--effort",
            "high",
            "--allowedTools",
            "Bash(git:*)",
            "Edit",
            "--verbose",
            "--add-dir",
            "C:\\a",
            "C:\\b",
        ]),
        CLAUDE_VALUE_OPTIONS,
        CLAUDE_LIST_OPTIONS,
        CLAUDE_DROPPED,
    );
    assert_eq!(
        kept,
        strings(&[
            "--effort",
            "high",
            "--allowedTools",
            "Bash(git:*)",
            "Edit",
            "--verbose",
            "--add-dir",
            "C:\\a",
            "C:\\b",
        ])
    );
}

/// What would be saved for the agents running on this machine now (each agent process taken
/// as a pane of its own): `cargo test -p zellij-server agent_resume_tests::live -- --ignored
/// --nocapture`.
#[test]
#[ignore]
fn live_agents_on_this_machine() {
    let procs = system_processes();
    let panes: Vec<(u32, u32)> = procs
        .iter()
        .filter(|p| Agent::of_executable(&p.name).is_some())
        .map(|p| (p.pid, p.pid))
        .collect();
    let places = Places::of_user().unwrap();
    let commands = resume_commands(&procs, &panes, &places, &SystemOpenFiles);
    for (pid, _) in &panes {
        let proc = procs.iter().find(|p| p.pid == *pid).unwrap();
        println!("{} {:?}\n    -> {:?}", pid, proc.cmd, commands.get(pid));
    }
}

/// Only the processes under the roots get their command line and folder read, and they do.
#[test]
fn the_processes_under_a_pane_come_with_their_details() {
    let me = std::process::id();
    let procs = system_processes_under(&[me]);
    let mine = procs.iter().find(|p| p.pid == me).unwrap();
    assert!(!mine.name.is_empty());
    assert!(!mine.cmd.is_empty());
    assert_eq!(mine.cwd.as_deref(), std::env::current_dir().ok().as_deref());
    // (the rest are listed, with their parents, for walking down from a pane)
    assert!(procs.len() > 1);
    let others_with_details = procs
        .iter()
        .filter(|p| p.pid != me && p.parent != Some(me) && !p.cmd.is_empty())
        .count();
    assert_eq!(others_with_details, 0);
}

#[test]
fn claude_with_nothing_said_yet_is_started_anew_rather_than_resumed() {
    let home = tempfile::tempdir().unwrap();
    let places = places(home.path());
    write(
        &places.claude_sessions.join("4242.json"),
        r#"{"pid":4242,"sessionId":"new-one","cwd":"C:\\src"}"#,
    );
    write(
        &places.claude_sessions.join("4343.json"),
        r#"{"pid":4343,"sessionId":"talked-in","cwd":"C:\\src"}"#,
    );
    // (only the second has a transcript: the first was started, and nothing typed in it yet)
    write(
        &places
            .claude_projects
            .join("C--src")
            .join("talked-in.jsonl"),
        "{}\n",
    );
    let procs = vec![
        proc(100, None, "pwsh.exe", &["pwsh.exe"], 10),
        proc(4242, Some(100), "claude.exe", &["C:\\bin\\claude.exe"], 20),
        proc(200, None, "pwsh.exe", &["pwsh.exe"], 10),
        proc(4343, Some(200), "claude.exe", &["C:\\bin\\claude.exe"], 20),
    ];
    let commands = resume_commands(
        &procs,
        &[(7, 100), (8, 200)],
        &places,
        &FakeOpenFiles::none(),
    );
    assert_eq!(commands.get(&7), Some(&strings(&["C:\\bin\\claude.exe"])));
    assert_eq!(
        commands.get(&8),
        Some(&strings(&["C:\\bin\\claude.exe", "--resume", "talked-in"]))
    );
}
