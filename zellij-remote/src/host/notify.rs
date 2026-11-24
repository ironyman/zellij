//! What to tell devices about, from how the tasks and sessions changed since they were last read:
//! a task's run started or finished (once, or every turn with `notify_every_turn`, like the
//! palette's desktop notifications), a Claude session needs input, or a Claude session that is not
//! an AI task finished its turn.

use serde_json::{json, Value};

use crate::host::state::{Session, Task};

#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub id: String,
    pub title: String,
    pub body: String,
    pub kind: &'static str,
    pub task_id: Option<u64>,
    pub session_id: Option<String>,
}

impl Notification {
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "title": self.title,
            "body": self.body,
            "kind": self.kind,
        });
        if let Some(task_id) = self.task_id {
            value["task_id"] = json!(task_id.to_string());
        }
        if let Some(session_id) = &self.session_id {
            value["session_id"] = json!(session_id);
        }
        value
    }
}

fn one_line(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > max {
        format!("{}…", line.chars().take(max - 1).collect::<String>())
    } else {
        line
    }
}

/// What a session is about: its title, else its first prompt, else its folder.
fn session_name(session: &Session, title: Option<&str>) -> String {
    title
        .map(str::to_owned)
        .or_else(|| session.first_prompt.as_deref().map(|p| one_line(p, 80)))
        .unwrap_or_else(|| session.cwd.clone())
}

pub fn task_changes(before: &[Task], after: &[Task]) -> Vec<Notification> {
    let mut notifications = vec![];
    for task in after {
        let Some(old) = before.iter().find(|old| old.id == task.id) else {
            continue;
        };
        let Some(run) = task.last_run else {
            continue;
        };
        let name = task.short_name();
        if old.last_run != Some(run) {
            notifications.push(Notification {
                id: format!("task-{}-{}-started", task.id, run),
                title: "AI task started".to_owned(),
                body: name.clone(),
                kind: "started",
                task_id: Some(task.id),
                session_id: None,
            });
        }
        let status = task.run_status.as_deref();
        let changed = status != old.run_status.as_deref() || task.run_updated != old.run_updated;
        if !changed || matches!(status, None | Some("running")) {
            continue;
        }
        // (the run it reports on may have started since we last looked)
        let finished_before = old.last_run == Some(run) && old.finished_before;
        let turn = matches!(status, Some("done" | "failed")) && task.notify_every_turn;
        if finished_before && !turn {
            continue;
        }
        let (title, kind) = match status {
            Some("done") => ("AI task done", "done"),
            Some("failed") => ("AI task failed", "failed"),
            _ => match task.exit_code {
                Some(0) | None => ("AI task exited", "exited"),
                Some(_) => ("AI task failed", "failed"),
            },
        };
        let body = match (status, task.exit_code) {
            (Some("exited"), Some(code)) if code != 0 => format!("{} (exit code {})", name, code),
            _ => name,
        };
        notifications.push(Notification {
            id: format!(
                "task-{}-{}-{}-{}",
                task.id,
                run,
                kind,
                task.run_updated.unwrap_or(0)
            ),
            title: title.to_owned(),
            body,
            kind,
            task_id: Some(task.id),
            session_id: None,
        });
    }
    notifications
}

pub fn session_changes(
    before: &[Session],
    after: &[Session],
    title: &mut dyn FnMut(&Session) -> Option<String>,
) -> Vec<Notification> {
    let mut notifications = vec![];
    for session in after {
        let Some(old) = before.iter().find(|old| old.id == session.id) else {
            continue;
        };
        if old.state == session.state {
            continue;
        }
        let task_id = session.task_run.map(|(id, _)| id);
        let (heading, kind) = match session.state.as_str() {
            "needs_input" => ("Claude needs input", "needs_input"),
            // (AI tasks are told about by `task_changes`)
            // (not when the user interrupted it: they know)
            "idle"
                if old.state == "working"
                    && task_id.is_none()
                    && session.activity.as_deref() != Some("interrupted") =>
            {
                ("Claude finished", "done")
            },
            _ => continue,
        };
        let name = session_name(session, title(session).as_deref());
        let body = match (&session.activity, kind) {
            (Some(activity), "needs_input") => format!("{}: {}", name, one_line(activity, 120)),
            _ => name,
        };
        notifications.push(Notification {
            id: format!("session-{}-{}-{}", session.id, kind, session.updated),
            title: heading.to_owned(),
            body,
            kind,
            task_id,
            session_id: Some(session.id.clone()),
        });
    }
    notifications
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(last_run: Option<u64>, status: Option<&str>, updated: Option<u64>) -> Task {
        Task {
            id: 7,
            prompt: "Fix   the\nbug".to_owned(),
            last_run,
            run_status: status.map(str::to_owned),
            run_updated: updated,
            finished_before: matches!(status, Some("done" | "failed" | "exited")),
            ..Default::default()
        }
    }

    #[test]
    fn a_run_is_told_about_when_it_starts_and_first_finishes() {
        let idle = task(None, None, None);
        let running = task(Some(100), Some("running"), Some(100));
        let done = task(Some(100), Some("done"), Some(150));
        let kinds = |before: &Task, after: &Task| -> Vec<&'static str> {
            task_changes(&[before.clone()], &[after.clone()])
                .iter()
                .map(|n| n.kind)
                .collect()
        };
        assert_eq!(kinds(&idle, &running), ["started"]);
        assert_eq!(kinds(&running, &done), ["done"]);
        // the run started and finished between two reads
        assert_eq!(kinds(&idle, &done), ["started", "done"]);
        assert!(kinds(&done, &done).is_empty());
        let notification = &task_changes(&[running.clone()], &[done.clone()])[0];
        assert_eq!(notification.body, "Fix the bug");
        assert_eq!(notification.task_id, Some(7));

        // later turns only with notify_every_turn
        let running_again = Task {
            finished_before: true,
            ..task(Some(100), Some("running"), Some(200))
        };
        let done_again = task(Some(100), Some("done"), Some(250));
        assert!(kinds(&running_again, &done_again).is_empty());
        let every = |t: &Task| Task {
            notify_every_turn: true,
            ..t.clone()
        };
        assert_eq!(kinds(&every(&running_again), &every(&done_again)), ["done"]);

        // an exit with an error
        let exited = Task {
            exit_code: Some(2),
            ..task(Some(100), Some("exited"), Some(300))
        };
        let notifications = task_changes(&[running.clone()], &[exited]);
        assert_eq!(notifications[0].kind, "failed");
        assert_eq!(notifications[0].body, "Fix the bug (exit code 2)");
        // new tasks are not told about
        assert!(task_changes(&[], &[done]).is_empty());
    }

    #[test]
    fn sessions_are_told_about_when_they_wait_or_finish() {
        let session = |state: &str, task_run| Session {
            id: "abc".to_owned(),
            cwd: "/src".to_owned(),
            state: state.to_owned(),
            activity: Some("Bash: rm -rf target".to_owned()),
            first_prompt: Some("clean\nup".to_owned()),
            task_run,
            updated: 5,
            ..Default::default()
        };
        let no_title = &mut |_: &Session| None;
        let changes = |before: &Session,
                       after: &Session,
                       title: &mut dyn FnMut(&Session) -> Option<String>| {
            session_changes(&[before.clone()], &[after.clone()], title)
        };
        let waiting = changes(
            &session("working", None),
            &session("needs_input", None),
            no_title,
        );
        assert_eq!(waiting[0].title, "Claude needs input");
        assert_eq!(waiting[0].body, "clean up: Bash: rm -rf target");
        let finished = changes(
            &session("working", None),
            &session("idle", None),
            &mut |_| Some("Cleanup".to_owned()),
        );
        assert_eq!(finished[0].kind, "done");
        assert_eq!(finished[0].body, "Cleanup");
        // the user interrupting it is not it finishing
        let interrupted = Session {
            activity: Some("interrupted".to_owned()),
            ..session("idle", None)
        };
        assert!(changes(&session("working", None), &interrupted, no_title).is_empty());
        // the session of an AI task finishing is told about as the task
        assert!(changes(
            &session("working", Some((7, 1))),
            &session("idle", Some((7, 1))),
            no_title
        )
        .is_empty());
        let waiting = changes(
            &session("working", Some((7, 1))),
            &session("needs_input", Some((7, 1))),
            no_title,
        );
        assert_eq!(waiting[0].task_id, Some(7));
        assert!(changes(&session("idle", None), &session("ended", None), no_title).is_empty());
    }
}
