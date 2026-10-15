//! `zellij --claude-session-hook <cache dir> [run]`: the hook the command palette installs into
//! Claude Code's settings to track its sessions ("Track Claude sessions"). It saves the event on
//! stdin, with the Zellij session and pane it ran in, to a file in the palette's events folder,
//! which the palette reads (see `claude_sessions` in the command palette, which defines the
//! format). Being part of Zellij, it cannot go missing the way a script in the cache folder can,
//! and the folder is created if it was removed.
//!
//! When Claude finished (`Stop`, or `StopFailure` on an API error), it also asks its Zellij session to make the tab of its pane blink
//! in the tab bar until it is switched to (see `Action::MarkPaneAttention`).

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use zellij_utils::data::PaneId;
use zellij_utils::input::actions::Action;

/// The folder the palette reads the events from, in its cache folder.
const EVENTS_DIR: &str = "claude_session_events";
/// How much of an event is kept: the fields the palette reads come first, what may be long (eg. a
/// tool's input or output) after them, and the palette reads JSON cut short.
const MAX_EVENT_BYTES: usize = 8192;

pub fn run(args: &[String]) {
    let Some(cache_dir) = args.first() else {
        eprintln!("--claude-session-hook needs the palette's cache folder");
        std::process::exit(2);
    };
    let run = args.get(1).map(String::as_str).unwrap_or("");
    let mut input = vec![];
    // (all of it, so that Claude Code is never left writing to a closed pipe)
    if let Err(e) = io::stdin().read_to_end(&mut input) {
        eprintln!("Failed to read the hook event: {}", e);
        std::process::exit(1);
    }
    let env = |key: &str| std::env::var(key).unwrap_or_default();
    let header = Header {
        zellij_session: &env("ZELLIJ_SESSION_NAME"),
        zellij_pane: &env("ZELLIJ_PANE_ID"),
        task_run: run,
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
    let name = event_name(&String::from_utf8_lossy(&input));
    if matches!(name.as_deref(), Some("Stop" | "StopFailure")) {
        mark_pane(header.zellij_session, header.zellij_pane);
    }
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

/// Asks the Zellij session to make the tab of the pane blink until it is switched to. Claude Code
/// should not see this fail (the event is saved either way), so nothing is reported.
fn mark_pane(session: &str, pane: &str) {
    let Ok(pane) = pane.trim().parse::<u32>() else {
        return;
    };
    if session.is_empty() {
        return;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let _ = std::panic::catch_unwind(|| {
        let Ok(os_input) = zellij_client::os_input_output::get_cli_client_os_input() else {
            return;
        };
        zellij_client::cli_client::start_cli_client(
            Box::new(os_input),
            session,
            vec![Action::MarkPaneAttention {
                pane_id: PaneId::Terminal(pane),
            }],
        );
    });
}

/// Where the session that sent the event runs.
struct Header<'a> {
    zellij_session: &'a str,
    zellij_pane: &'a str,
    task_run: &'a str,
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
        "zellij_session {}\nzellij_pane {}\ntask_run {}\n--\n",
        line(header.zellij_session),
        line(header.zellij_pane),
        line(header.task_run)
    )?;
    out.write_all(&event[..event.len().min(MAX_EVENT_BYTES)])?;
    drop(out);
    fs::rename(&tmp, &file)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_name_is_read_from_the_hook_input() {
        assert_eq!(
            event_name(r#"{"session_id":"abc","hook_event_name" : "Stop","stop_hook_active":false}"#)
                .as_deref(),
            Some("Stop")
        );
        assert_eq!(event_name(r#"{"session_id":"abc"}"#), None);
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
        };
        let file = save_event(&cache_dir, &header, &[b'x'; 10_000], 124, 77).unwrap();
        let contents = fs::read(&file).unwrap();
        assert!(contents.starts_with(b"zellij_session \nzellij_pane \ntask_run \n--\n"));
        assert_eq!(contents.len(), 42 + MAX_EVENT_BYTES);
        let names: Vec<_> = fs::read_dir(cache_dir.join(EVENTS_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2);
        let _ = fs::remove_dir_all(&cache_dir);
    }
}
