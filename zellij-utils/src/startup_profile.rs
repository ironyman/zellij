//! A timeline of what happens while Zellij starts, to find out what makes it slow.
//!
//! Code on the startup path calls [`mark`] at interesting points. The client hands its marks to
//! the server it spawns (in the [`ENV_VAR`] environment variable). Each process then writes its
//! marks to Zellij's temporary folder: the client once it received its first render (see
//! [`mark_first_render`]), the server once the session has settled (see [`finish_when_settled`]).
//! `zellij --startup-profile [SESSION]` merges them into a table (the command palette's "Show
//! startup profile"), see [`report`].
//!
//! Marking is cheap (a lock and a push) and stops once the report is written, so the marks can
//! stay in the code.

#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
use std::sync::Mutex;
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

/// The environment variable through which the client passes its marks to the server.
pub const ENV_VAR: &str = "ZELLIJ_STARTUP_PROFILE";

/// Marks past this many are dropped (a session that never settles keeps marking otherwise).
const MAX_MARKS: usize = 400;
/// The session has settled once nothing was marked for this long after its first pane printed.
#[cfg(not(target_family = "wasm"))]
const SETTLE_TIME: Duration = Duration::from_millis(1500);
/// The report is written after this long even if the session never settled.
#[cfg(not(target_family = "wasm"))]
const GIVE_UP_TIME: Duration = Duration::from_secs(20);

const FIELD_SEPARATOR: char = '\u{1f}';
const RECORD_SEPARATOR: char = '\u{1e}';

#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    /// Microseconds since the Unix epoch (wall clock, so that marks of the client and the server
    /// line up).
    pub at_us: u64,
    pub process: String,
    pub thread: String,
    pub label: String,
}

struct State {
    process: &'static str,
    marks: Vec<Mark>,
    finished: bool,
    saw_terminal_output: bool,
    /// The session whose profile this client writes its marks for, see [`mark_first_render`].
    client_session: Option<String>,
}

static STATE: Mutex<State> = Mutex::new(State {
    process: "?",
    marks: Vec::new(),
    finished: false,
    saw_terminal_output: false,
    client_session: None,
});

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

fn push(state: &mut State, at_us: u64, label: String) {
    if state.finished || state.marks.len() >= MAX_MARKS {
        return;
    }
    let thread = std::thread::current().name().unwrap_or("?").to_owned();
    state.marks.push(Mark {
        at_us,
        process: state.process.to_owned(),
        thread,
        label,
    });
}

/// Names this process in the timeline ("client", "server"...) and marks when the OS created it
/// (so the time spent loading the executable shows), then `label`.
pub fn start_process(process: &'static str) {
    let Ok(mut state) = STATE.lock() else {
        return;
    };
    state.process = process;
    if let Some(created_us) = process_creation_time_us() {
        push(
            &mut state,
            created_us,
            format!("{} process created", process),
        );
    }
    push(&mut state, now_us(), format!("{} main()", process));
}

/// Records that `label` happened now.
pub fn mark(label: impl Into<String>) {
    if let Ok(mut state) = STATE.lock() {
        push(&mut state, now_us(), label.into());
    }
}

/// Records that `label` happened now, unless it was recorded already (for events on paths that
/// run again and again, eg. rendering).
pub fn mark_once(label: &str) {
    if let Ok(mut state) = STATE.lock() {
        if state.finished || state.marks.iter().any(|m| m.label == label) {
            return;
        }
        push(&mut state, now_us(), label.to_owned());
    }
}

/// Records the first output of a terminal pane: the session counts as settled only after it.
pub fn mark_terminal_output(terminal_id: u32, bytes: usize) {
    if let Ok(mut state) = STATE.lock() {
        // (only the first few chunks: a shell prints its prompt in a few of them)
        let chunks_of_this_pane = state
            .marks
            .iter()
            .filter(|m| m.label.starts_with(&format!("pane {} output", terminal_id)))
            .count();
        if chunks_of_this_pane >= 4 {
            return;
        }
        state.saw_terminal_output = true;
        let label = format!(
            "pane {} output #{} ({} bytes)",
            terminal_id,
            chunks_of_this_pane + 1,
            bytes
        );
        push(&mut state, now_us(), label);
    }
}

/// The marks so far, serialized for [`ENV_VAR`] of a process this one spawns.
pub fn export() -> String {
    STATE
        .lock()
        .map(|state| serialize(&state.marks))
        .unwrap_or_default()
}

fn serialize(marks: &[Mark]) -> String {
    marks
        .iter()
        .map(|m| {
            format!(
                "{}{sep}{}{sep}{}{sep}{}",
                m.at_us,
                m.process,
                m.thread,
                sanitize(&m.label),
                sep = FIELD_SEPARATOR
            )
        })
        .collect::<Vec<_>>()
        .join(&RECORD_SEPARATOR.to_string())
}

fn sanitize(s: &str) -> String {
    s.replace([FIELD_SEPARATOR, RECORD_SEPARATOR], " ")
}

fn parse(exported: &str) -> Vec<Mark> {
    exported
        .split(RECORD_SEPARATOR)
        .filter_map(|record| {
            let mut fields = record.splitn(4, FIELD_SEPARATOR);
            let at_us = fields.next()?.parse().ok()?;
            Some(Mark {
                at_us,
                process: fields.next()?.to_owned(),
                thread: fields.next()?.to_owned(),
                label: fields.next()?.to_owned(),
            })
        })
        .collect()
}

/// Takes the marks of the process that spawned this one from [`ENV_VAR`], and removes it so that
/// the processes this one spawns (eg. the shells of panes) do not inherit it.
pub fn import_from_env() {
    let Ok(exported) = std::env::var(ENV_VAR) else {
        return;
    };
    std::env::remove_var(ENV_VAR);
    if let Ok(mut state) = STATE.lock() {
        let mut marks = parse(&exported);
        marks.append(&mut state.marks);
        marks.sort_by_key(|m| m.at_us);
        state.marks = marks;
    }
}

#[cfg(not(target_family = "wasm"))]
fn profile_dir() -> PathBuf {
    crate::consts::ZELLIJ_TMP_DIR.join("startup-profile")
}

/// Where `process` ("client", "server") writes its marks for the session `session_name`.
#[cfg(not(target_family = "wasm"))]
fn marks_path(session_name: &str, process: &str) -> PathBuf {
    profile_dir().join(format!("{}.{}.marks", session_name, process))
}

#[cfg(not(target_family = "wasm"))]
fn write_marks(session_name: &str, process: &str, marks: &[Mark]) {
    let path = marks_path(session_name, process);
    let written = std::fs::create_dir_all(profile_dir())
        .and_then(|_| std::fs::write(&path, serialize(marks)));
    match written {
        Ok(()) => log::info!("startup profile marks written to {}", path.display()),
        Err(e) => log::error!("failed to write startup profile marks: {}", e),
    }
}

/// The startup profile of the session `session_name`: the marks of the client that created it
/// and of its server, as a table (see [`render`]).
#[cfg(not(target_family = "wasm"))]
pub fn report(session_name: &str) -> Result<String, String> {
    let server = std::fs::read_to_string(marks_path(session_name, "server")).map_err(|_| {
        format!(
            "No startup profile for session \"{}\" yet: it is written once the session settled (a few seconds after it started), and only for sessions started by this version.",
            session_name
        )
    })?;
    let mut marks = parse(&server);
    // (absent when the session was started in the background, eg. by `zellij attach -b`)
    if let Ok(client) = std::fs::read_to_string(marks_path(session_name, "client")) {
        // the client's marks up to spawning the server were passed to the server already
        let known: Vec<u64> = marks.iter().map(|m| m.at_us).collect();
        marks.extend(
            parse(&client)
                .into_iter()
                .filter(|m| !known.contains(&m.at_us)),
        );
    }
    Ok(render(&marks))
}

/// Has this client write its marks for `session_name` once it received its first render (see
/// [`mark_first_render`]); called by the client that spawns the server of a new session.
pub fn report_client_marks_for(session_name: String) {
    if let Ok(mut state) = STATE.lock() {
        state.client_session = Some(session_name);
    }
}

/// Marks the first render the client received and, if it created the session, writes its marks.
#[cfg(not(target_family = "wasm"))]
pub fn mark_first_render() {
    let Ok(mut state) = STATE.lock() else {
        return;
    };
    if state.finished {
        return;
    }
    push(&mut state, now_us(), "first render received".to_owned());
    state.finished = true;
    if let Some(session_name) = state.client_session.clone() {
        write_marks(&session_name, "client", &state.marks);
    }
}

/// Writes the marks of `session_name`'s server from a background thread, once the first pane
/// printed and nothing was marked for a while (or after [`GIVE_UP_TIME`]); marking stops then.
#[cfg(not(target_family = "wasm"))]
pub fn finish_when_settled(session_name: String) {
    let started = std::time::Instant::now();
    let _ = std::thread::Builder::new()
        .name("startup_profile".to_owned())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(100));
            let Ok(mut state) = STATE.lock() else {
                return;
            };
            let last_mark_us = state.marks.iter().map(|m| m.at_us).max().unwrap_or(0);
            let quiet_for = Duration::from_micros(now_us().saturating_sub(last_mark_us));
            let settled = state.saw_terminal_output && quiet_for >= SETTLE_TIME;
            let gave_up = started.elapsed() >= GIVE_UP_TIME;
            if !settled && !gave_up {
                continue;
            }
            if !settled {
                push(
                    &mut state,
                    now_us(),
                    "(gave up waiting for the session to settle)".to_owned(),
                );
            }
            state.finished = true;
            write_marks(&session_name, "server", &state.marks);
            return;
        });
}

/// The timeline as a table: time since the first mark, time since the previous one, where, what.
pub fn render(marks: &[Mark]) -> String {
    let mut marks = marks.to_vec();
    marks.sort_by_key(|m| m.at_us);
    let Some(first) = marks.first().map(|m| m.at_us) else {
        return "No startup marks were recorded.\n".to_owned();
    };
    let total_ms = marks.last().map_or(0, |m| m.at_us - first) as f64 / 1000.0;
    let mut out = format!("Zellij startup profile: {:.0} ms in total\n\n", total_ms);
    out.push_str(&format!(
        "{:>9}  {:>9}  {:<26}  {}\n",
        "t (ms)", "+ (ms)", "process/thread", "event"
    ));
    let mut previous = first;
    for m in &marks {
        let since_start = (m.at_us - first) as f64 / 1000.0;
        let delta = (m.at_us - previous) as f64 / 1000.0;
        previous = m.at_us;
        // flag the gaps worth looking at
        let flag = if delta >= 100.0 { " <==" } else { "" };
        out.push_str(&format!(
            "{:>9.1}  {:>9.1}  {:<26}  {}{}\n",
            since_start,
            delta,
            format!("{}/{}", m.process, m.thread),
            m.label,
            flag
        ));
    }
    out.push_str("\n<== marks a gap of 100 ms or more since the previous event\n");
    out
}

#[cfg(windows)]
fn process_creation_time_us() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let empty = || FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (empty(), empty(), empty(), empty());
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    // 100 ns intervals since 1601-01-01
    let ticks = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
    const UNIX_EPOCH_IN_TICKS: u64 = 116_444_736_000_000_000;
    Some(ticks.checked_sub(UNIX_EPOCH_IN_TICKS)? / 10)
}

#[cfg(not(windows))]
fn process_creation_time_us() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_round_trips() {
        let marks = vec![
            Mark {
                at_us: 1,
                process: "client".to_owned(),
                thread: "main".to_owned(),
                label: "a".to_owned(),
            },
            Mark {
                at_us: 2500,
                process: "client".to_owned(),
                thread: "main".to_owned(),
                label: "spawning server".to_owned(),
            },
        ];
        let exported = serialize(&marks);
        assert_eq!(parse(&exported), marks);
        let report = render(&marks);
        assert!(report.contains("ms in total"));
        assert!(report.contains("spawning server"));
    }
}
