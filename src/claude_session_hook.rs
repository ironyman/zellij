//! `zellij --claude-session-hook <cache dir> [run]`: the hook the command palette installs into
//! Claude Code's settings to track its sessions ("Track Claude sessions"). It saves the event on
//! stdin, with the Zellij session and pane it ran in, to a file in the palette's events folder,
//! which the palette reads (see `claude_sessions` in the command palette, which defines the
//! format). Being part of Zellij, it cannot go missing the way a script in the cache folder can,
//! and the folder is created if it was removed.
//!
//! It then tells the palette in its Zellij session that there is an event (`EVENT_MESSAGE`), so
//! that it reads it now rather than on its next check - but not for the events of tool calls,
//! which come often and change little.
//!
//! When Claude finished (`Stop`, or `StopFailure` on an API error), it also asks its Zellij session to make the tab of its pane blink
//! in the tab bar until it is switched to (see `Action::MarkPaneAttention`), and adds the
//! session's title (from its transcript) to the event, for the palette's notification.
//!
//! On the events other than tool calls, it also saves the Claude Code process it ran under (its
//! pid and start time), so that the palette can tell when a session went away without a
//! `SessionEnd` (eg. its terminal was closed or it was killed), wherever it ran:
//! `zellij --claude-session-processes` (`check_processes`) prints which of these are gone.
//!
//! It never runs longer than `MAX_RUNNING_TIME`: nothing else would stop it if it got stuck.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use zellij_utils::data::PaneId;
use zellij_utils::input::actions::Action;

/// The folder the palette reads the events from, in its cache folder.
const EVENTS_DIR: &str = "claude_session_events";
/// How much of an event is kept: the fields the palette reads come first, what may be long (eg. a
/// tool's input or output) after them, and the palette reads JSON cut short.
const MAX_EVENT_BYTES: usize = 8192;
/// The message that tells the palette there is an event (see `CLAUDE_SESSION_EVENT_MESSAGE` in
/// the palette's `commands`).
const EVENT_MESSAGE: &str = "claude_session_event";
/// The events the palette is not told about (it reads them on its next check).
const QUIET_EVENTS: &[&str] = &["PreToolUse", "PostToolUse"];
/// How long the hook may run before it gives up. Claude Code runs it asynchronously and never
/// stops it, nor does Windows when Claude Code exits, so whatever it waits on (Claude Code's
/// stdin, a session that does not answer) must not keep it running: it exits regardless. The
/// event is saved well within this; only telling the session about it can be lost.
const MAX_RUNNING_TIME: Duration = Duration::from_secs(10);

/// Ends the process after `limit`, whatever it is doing then.
fn exit_after(limit: Duration) {
    let watchdog = std::thread::Builder::new()
        .name("hook_watchdog".to_owned())
        .spawn(move || {
            std::thread::sleep(limit);
            std::process::exit(0);
        });
    if let Err(e) = watchdog {
        eprintln!("Failed to start the hook's time limit: {}", e);
    }
}

pub fn run(args: &[String]) {
    let Some(cache_dir) = args.first() else {
        eprintln!("--claude-session-hook needs the palette's cache folder");
        std::process::exit(2);
    };
    exit_after(MAX_RUNNING_TIME);
    let run = args.get(1).map(String::as_str).unwrap_or("");
    let mut input = vec![];
    // (all of it, so that Claude Code is never left writing to a closed pipe)
    if let Err(e) = io::stdin().read_to_end(&mut input) {
        eprintln!("Failed to read the hook event: {}", e);
        std::process::exit(1);
    }
    let env = |key: &str| std::env::var(key).unwrap_or_default();
    let name = event_name(&String::from_utf8_lossy(&input));
    let stopped = matches!(name.as_deref(), Some("Stop" | "StopFailure"));
    // for the palette's notification that Claude finished
    let title = if stopped {
        transcript_path(&input)
            .and_then(|path| session_title(Path::new(&path)))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let quiet = name
        .as_deref()
        .map_or(false, |name| QUIET_EVENTS.contains(&name));
    // (not on tool calls, which come often: the process stays the same)
    let process = if quiet { None } else { claude_process() };
    let header = Header {
        zellij_session: &env("ZELLIJ_SESSION_NAME"),
        zellij_pane: &env("ZELLIJ_PANE_ID"),
        task_run: run,
        title: &title,
        process,
    };
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let saved = save_event(
        Path::new(cache_dir),
        &header,
        &input,
        time,
        std::process::id(),
    );
    let mut actions = vec![];
    if stopped {
        if let Ok(pane) = header.zellij_pane.trim().parse::<u32>() {
            actions.push(Action::MarkPaneAttention {
                pane_id: PaneId::Terminal(pane),
            });
        }
    }
    if saved.is_ok() && !quiet {
        actions.push(Action::KeybindPipe {
            name: Some(EVENT_MESSAGE.to_owned()),
            payload: None,
            args: None,
            plugin: Some("zellij:command-palette".to_owned()),
            plugin_id: None,
            configuration: None,
            launch_new: false,
            skip_cache: false,
            floating: Some(false),
            in_place: None,
            cwd: None,
            pane_title: None,
        });
    }
    tell_session(header.zellij_session, actions);
    match saved {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            eprintln!("Failed to save the hook event in {}: {}", cache_dir, e);
            std::process::exit(1);
        },
    }
}

/// The `hook_event_name` of the event (the JSON Claude Code sends on stdin).
fn event_name(event: &str) -> Option<String> {
    let key = event.find("\"hook_event_name\"")? + "\"hook_event_name\"".len();
    let value = event[key..].trim_start().strip_prefix(':')?.trim_start();
    let value = value.strip_prefix('"')?;
    Some(value[..value.find('"')?].to_owned())
}

/// The `transcript_path` of the event (where Claude Code keeps the conversation).
fn transcript_path(event: &[u8]) -> Option<String> {
    let event: serde_json::Value = serde_json::from_slice(event).ok()?;
    let path = event.get("transcript_path")?.as_str()?;
    (!path.is_empty()).then(|| path.to_owned())
}

/// How much of a title is kept.
const MAX_TITLE_CHARS: usize = 200;

/// The title of the session, as Claude Code shows it: the one it was renamed to (a `custom-title`
/// entry of its transcript), else the last one it made up (an `ai-title` entry).
fn session_title(transcript: &Path) -> Option<String> {
    let mut reader = io::BufReader::new(fs::File::open(transcript).ok()?);
    let (mut custom, mut generated) = (None, None);
    let mut line = vec![];
    loop {
        line.clear();
        match io::BufRead::read_until(&mut reader, b'\n', &mut line) {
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
        let Ok(entry) = serde_json::from_slice::<serde_json::Value>(&line) else {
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

/// Sends the actions to the Zellij session (eg. to make the tab of the pane blink until it is
/// switched to). Claude Code should not see this fail (the event is saved either way), so nothing
/// is reported.
fn tell_session(session: &str, actions: Vec<Action>) {
    if session.is_empty() || actions.is_empty() {
        return;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        let Ok(os_input) = zellij_client::os_input_output::get_cli_client_os_input() else {
            return;
        };
        zellij_client::cli_client::start_cli_client(Box::new(os_input), session, actions);
    });
}

/// Where the session that sent the event runs.
struct Header<'a> {
    zellij_session: &'a str,
    zellij_pane: &'a str,
    task_run: &'a str,
    /// The session's title (empty if not known), see `session_title`.
    title: &'a str,
    /// The Claude Code process (pid, start time), see `claude_process`.
    process: Option<(u32, u64)>,
}

/// Saves an event as `<time in nanoseconds>-<pid>.evt`: `key value` lines, `--`, then the event
/// (cut short). It is written as `.tmp` first, so that the palette never reads half of it.
fn save_event(
    cache_dir: &Path,
    header: &Header,
    event: &[u8],
    time: u128,
    pid: u32,
) -> io::Result<PathBuf> {
    let dir = cache_dir.join(EVENTS_DIR);
    fs::create_dir_all(&dir)?;
    let name = format!("{}-{}", time, pid);
    let tmp = dir.join(format!("{}.tmp", name));
    let file = dir.join(format!("{}.evt", name));
    // (one line each, whatever the environment holds)
    let line = |value: &str| value.replace(['\r', '\n'], " ");
    let mut out = fs::File::create(&tmp)?;
    write!(
        out,
        "zellij_session {}\nzellij_pane {}\ntask_run {}\n",
        line(header.zellij_session),
        line(header.zellij_pane),
        line(header.task_run)
    )?;
    if !header.title.is_empty() {
        writeln!(out, "title {}", line(header.title))?;
    }
    if let Some((pid, start)) = header.process {
        writeln!(out, "process {} {}", pid, start)?;
    }
    write!(out, "--\n")?;
    out.write_all(&event[..event.len().min(MAX_EVENT_BYTES)])?;
    drop(out);
    fs::rename(&tmp, &file)?;
    Ok(file)
}

/// What runs between Claude Code and its hook (the shell it runs the hook command with).
const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "fish",
    "nu",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "conhost",
];

/// The name of a process without `.exe`, in lower case.
fn process_name(name: &std::ffi::OsStr) -> String {
    let name = name.to_string_lossy().to_lowercase();
    name.strip_suffix(".exe").map(str::to_owned).unwrap_or(name)
}

/// The Claude Code process this hook runs under, as (pid, start time in seconds since the epoch):
/// the nearest ancestor named `claude`, else the nearest one that is not a shell (Claude Code may
/// run as `node`, or be renamed).
fn claude_process() -> Option<(u32, u64)> {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut ancestors = vec![];
    let mut pid = system.process(Pid::from_u32(std::process::id()))?.parent();
    while let Some(current) = pid {
        // (in case of a loop)
        if ancestors.len() >= 16 {
            break;
        }
        let Some(process) = system.process(current) else {
            break;
        };
        ancestors.push((
            current.as_u32(),
            process.start_time(),
            process_name(process.name()),
        ));
        pid = process.parent();
    }
    pick_claude(&ancestors)
}

/// The Claude Code process among the ancestors of the hook (pid, start time, name), nearest first.
fn pick_claude(ancestors: &[(u32, u64, String)]) -> Option<(u32, u64)> {
    ancestors
        .iter()
        .find(|(_, _, name)| name == "claude")
        .or_else(|| {
            ancestors
                .iter()
                .find(|(_, _, name)| !SHELLS.contains(&name.as_str()))
        })
        .map(|(pid, start, _)| (*pid, *start))
}

/// `zellij --claude-session-processes <pid>:<start time>...`: prints `gone <pid>:<start time>`
/// for each of the processes that is not running (none with that pid, or one that started at
/// another time, which got the pid of the one that exited). Only what is surely gone is printed,
/// so that a failure ends no session.
pub fn check_processes(processes: &[String]) {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let running = |pid: u32, start: u64| {
        system
            .process(Pid::from_u32(pid))
            .map_or(false, |process| same_start(process.start_time(), start))
    };
    let mut out = io::stdout().lock();
    for process in processes {
        let Some((pid, start)) = process
            .split_once(':')
            .and_then(|(pid, start)| Some((pid.parse().ok()?, start.parse().ok()?)))
        else {
            continue;
        };
        if !running(pid, start) {
            let _ = writeln!(out, "gone {}:{}", pid, start);
        }
    }
    std::process::exit(0);
}

/// How much of the end of a transcript is read for its last message (see `interrupted_at`).
const INTERRUPT_TAIL_BYTES: u64 = 512 * 1024;
/// What Claude Code writes to the transcript, as the user's message, when the user interrupts it
/// (Esc or Ctrl c, or `… for tool use` while a tool runs).
const INTERRUPT_MARKER: &str = "[Request interrupted by user";

/// `zellij --claude-session-interrupts <transcript>...`: prints `interrupted <time> <transcript>`
/// for each transcript whose last message is the user interrupting Claude, with when that was
/// (nanoseconds since the epoch). Claude Code runs no hook then (not `Stop`), so this is how the
/// palette tells that a session that was working is not anymore.
pub fn check_interrupts(transcripts: &[String]) {
    let mut out = io::stdout().lock();
    for transcript in transcripts {
        if let Some(time) = interrupted_at(Path::new(transcript)) {
            let _ = writeln!(out, "interrupted {} {}", time, transcript);
        }
    }
    std::process::exit(0);
}

/// When the user interrupted Claude, if that is the last message of the transcript (the last
/// entry of the main conversation by the user or Claude: other entries, eg. the title or costs,
/// are written after it).
fn interrupted_at(transcript: &Path) -> Option<u128> {
    use std::io::{Seek, SeekFrom};
    let mut file = fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(INTERRUPT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    // (the first line may be cut: it does not parse, and is skipped)
    let last = tail
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|entry| {
            matches!(entry["type"].as_str(), Some("user" | "assistant"))
                && entry["isSidechain"].as_bool() != Some(true)
        })?;
    if last["type"] != "user" {
        return None;
    }
    let is_marker = |text: &str| text.starts_with(INTERRUPT_MARKER);
    let interrupted = match &last["message"]["content"] {
        serde_json::Value::String(text) => is_marker(text),
        serde_json::Value::Array(items) => items
            .iter()
            .any(|item| item["type"] == "text" && item["text"].as_str().map_or(false, is_marker)),
        _ => false,
    };
    if !interrupted {
        return None;
    }
    let time = humantime::parse_rfc3339_weak(last["timestamp"].as_str()?).ok()?;
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_nanos())
}

/// Whether two start times of a process are the same one (they are rounded to seconds, which may
/// differ by one between reads).
fn same_start(a: u64, b: u64) -> bool {
    a.abs_diff(b) <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claude_process_is_found_among_the_ancestors() {
        let ancestors = |names: &[&str]| -> Vec<(u32, u64, String)> {
            names
                .iter()
                .enumerate()
                .map(|(i, name)| (i as u32 + 1, 100 + i as u64, name.to_string()))
                .collect()
        };
        // claude.exe -> cmd -> pwsh -> the hook
        assert_eq!(
            pick_claude(&ancestors(&["pwsh", "cmd", "claude", "pwsh", "zellij"])),
            Some((3, 102))
        );
        // Claude Code run with node
        assert_eq!(
            pick_claude(&ancestors(&["bash", "node", "zsh"])),
            Some((2, 101))
        );
        assert_eq!(pick_claude(&ancestors(&["bash", "sh"])), None);
        assert_eq!(process_name(std::ffi::OsStr::new("Claude.EXE")), "claude");
        // the hook's own process is running
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        let me = system.process(Pid::from_u32(std::process::id())).unwrap();
        assert!(me.start_time() > 0);
        assert!(same_start(me.start_time() + 1, me.start_time()));
        assert!(!same_start(me.start_time() + 5, me.start_time()));
    }

    #[test]
    fn interruptions_are_read_from_the_transcript() {
        let dir = std::env::temp_dir().join(format!(
            "zellij-claude-session-interrupt-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("abc.jsonl");
        let prompt = r#"{"type":"user","isSidechain":false,"message":{"role":"user","content":"fix it"},"timestamp":"2026-11-15T09:38:20.000Z"}"#;
        let answer = r#"{"type":"assistant","isSidechain":false,"message":{"content":[{"type":"text","text":"On it"}]},"timestamp":"2026-11-15T09:38:25.000Z"}"#;
        let interrupt = r#"{"type":"user","isSidechain":false,"message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user for tool use]"}]},"timestamp":"2026-11-15T09:38:27.646Z"}"#;
        let sidechain = r#"{"type":"assistant","isSidechain":true,"message":{"content":[]},"timestamp":"2026-11-15T09:38:28.000Z"}"#;
        let after = r#"{"type":"last-prompt","lastPrompt":"fix it"}"#;
        let write = |lines: &[&str]| fs::write(&transcript, lines.join("\n") + "\n").unwrap();
        // the entries written after the interruption do not hide it
        write(&[prompt, answer, interrupt, sidechain, after, "{cut"]);
        assert_eq!(interrupted_at(&transcript), Some(1_794_735_507_646_000_000));
        // the next prompt (or Claude answering it) does
        write(&[prompt, interrupt, prompt]);
        assert_eq!(interrupted_at(&transcript), None);
        write(&[prompt, interrupt, prompt, answer]);
        assert_eq!(interrupted_at(&transcript), None);
        // a prompt that only quotes the marker is not one
        let quoting = prompt.replace("fix it", "why [Request interrupted by user]?");
        write(&[prompt, &quoting]);
        assert_eq!(interrupted_at(&transcript), None);
        assert_eq!(interrupted_at(&dir.join("missing.jsonl")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_event_name_is_read_from_the_hook_input() {
        assert_eq!(
            event_name(
                r#"{"session_id":"abc","hook_event_name" : "Stop","stop_hook_active":false}"#
            )
            .as_deref(),
            Some("Stop")
        );
        assert_eq!(event_name(r#"{"session_id":"abc"}"#), None);
    }

    #[test]
    fn the_session_title_is_read_from_the_transcript() {
        let dir = std::env::temp_dir().join(format!(
            "zellij-claude-session-title-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let transcript = dir.join("abc.jsonl");
        let event = serde_json::json!({
            "session_id": "abc",
            "transcript_path": transcript.to_str().unwrap(),
            "hook_event_name": "Stop",
        });
        assert_eq!(
            transcript_path(event.to_string().as_bytes()).as_deref(),
            transcript.to_str()
        );
        assert_eq!(transcript_path(br#"{"transcript_path":""}"#), None);
        assert_eq!(transcript_path(b"{cut sh"), None);
        // the last one made up, on one line (and not from other entries that mention it)
        let lines = [
            r#"{"type":"user","message":"{\"type\":\"ai-title\",\"aiTitle\":\"No\"}"}"#,
            r#"{"type":"ai-title","aiTitle":"First","sessionId":"abc"}"#,
            r#"{"type":"ai-title","aiTitle":" OS notification\ndisplay  duration","sessionId":"abc"}"#,
        ];
        fs::write(&transcript, lines.join("\n") + "\n").unwrap();
        assert_eq!(
            session_title(&transcript).as_deref(),
            Some("OS notification display duration")
        );
        // a renamed session keeps its name
        let lines = [
            lines.join("\n").as_str(),
            r#"{"type":"custom-title","customTitle":"Mine"}"#,
            r#"{"type":"ai-title","aiTitle":"Later"}"#,
        ]
        .join("\n");
        fs::write(&transcript, lines).unwrap();
        assert_eq!(session_title(&transcript).as_deref(), Some("Mine"));
        assert_eq!(session_title(&dir.join("missing.jsonl")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_are_saved_for_the_palette() {
        let cache_dir = std::env::temp_dir().join(format!(
            "zellij-claude-session-hook-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&cache_dir);
        let header = Header {
            zellij_session: "main",
            zellij_pane: "12",
            task_run: "7-42",
            title: "",
            process: None,
        };
        // the folder is created if it is not there
        let file = save_event(&cache_dir, &header, br#"{"session_id":"abc"}"#, 123, 77).unwrap();
        assert_eq!(file, cache_dir.join(EVENTS_DIR).join("123-77.evt"));
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "zellij_session main\nzellij_pane 12\ntask_run 7-42\n--\n{\"session_id\":\"abc\"}"
        );
        // cut short, outside of Zellij
        let header = Header {
            zellij_session: "",
            zellij_pane: "",
            task_run: "",
            title: "Fix the bug",
            process: Some((4242, 1793614237)),
        };
        let file = save_event(&cache_dir, &header, &[b'x'; 10_000], 124, 77).unwrap();
        let contents = fs::read(&file).unwrap();
        let header = b"zellij_session \nzellij_pane \ntask_run \ntitle Fix the bug\nprocess 4242 1793614237\n--\n";
        assert!(contents.starts_with(header));
        assert_eq!(contents.len(), header.len() + MAX_EVENT_BYTES);
        let names: Vec<_> = fs::read_dir(cache_dir.join(EVENTS_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2);
        let _ = fs::remove_dir_all(&cache_dir);
    }
}
