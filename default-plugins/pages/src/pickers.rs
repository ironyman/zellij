//! Pages of the palette that list things in the session (tabs, panes, sessions, layouts) to jump
//! to or act on, rather than commands.

use std::time::Duration;

use zellij_tile::prelude::*;

use crate::claude_sessions::{Session, SessionState};
use crate::tasks::{self, RunStatus, Task, TaskState};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picker {
    Tabs,
    Panes,
    // the panes of the focused tab
    TabPanes,
    Sessions,
    Layouts,
    // AI tasks, see `tasks`
    Tasks,
    // the git projects panes went to, see `projects`
    Projects,
    // the conversations of the AI agents on this machine, see `agents`
    Agents,
    // the changed files of the focused terminal's git repository, see `changes`
    Changes,
    // the git repositories the AI agents' conversations (and panes) were in, see `repos`
    Repos,
    // the panes waiting for the user, see `inbox`
    Inbox,
    // the AI agents running in panes, by what they need, see `agent_status`
    Status,
    // which pages are docked where, see `dock_layouts`
    DockLayouts,
}

impl Picker {
    pub const ALL: [Picker; 13] = [
        Picker::Tabs,
        Picker::Panes,
        Picker::TabPanes,
        Picker::Sessions,
        Picker::Layouts,
        Picker::Tasks,
        Picker::Agents,
        Picker::Projects,
        Picker::Changes,
        Picker::Repos,
        Picker::Inbox,
        Picker::Status,
        Picker::DockLayouts,
    ];
    /// Whether this page is one of this plugin's (the rest are the command palette's).
    pub fn in_pages(self) -> bool {
        matches!(
            self,
            Picker::Tasks
                | Picker::Projects
                | Picker::Agents
                | Picker::Changes
                | Picker::Repos
                | Picker::Inbox
                | Picker::Status
                | Picker::DockLayouts
        )
    }
    pub fn title(self) -> &'static str {
        match self {
            Picker::Tabs => "Tabs",
            Picker::Panes => "Panes",
            Picker::TabPanes => "Panes in tab",
            Picker::Sessions => "Sessions",
            Picker::Layouts => "Layouts",
            Picker::Tasks => "AI tasks",
            Picker::Projects => "Git projects",
            Picker::Agents => "Agent search",
            Picker::Changes => "Git changes",
            Picker::Repos => "Git repos",
            Picker::Inbox => "Inbox",
            Picker::Status => "Agent status",
            Picker::DockLayouts => "Dock layouts",
        }
    }
    /// The name of the message that opens the palette on this page, so that it can be bound to a
    /// key (eg. `MessagePlugin "zellij:command-palette" { name "show_tabs"; }`).
    pub fn message(self) -> &'static str {
        match self {
            Picker::Tabs => "show_tabs",
            Picker::Panes => "show_panes",
            Picker::TabPanes => "show_tab_panes",
            Picker::Sessions => "show_sessions",
            Picker::Layouts => "show_layouts",
            Picker::Tasks => "show_ai_tasks",
            Picker::Projects => "show_git_projects",
            Picker::Agents => "show_agents",
            Picker::Changes => "show_git_changes",
            Picker::Repos => "show_git_repos",
            Picker::Inbox => "show_inbox",
            Picker::Status => "show_agent_status",
            Picker::DockLayouts => "show_dock_layouts",
        }
    }
    pub fn from_message(name: &str) -> Option<Picker> {
        Picker::ALL.iter().copied().find(|p| p.message() == name)
    }
    pub fn noun(self) -> &'static str {
        match self {
            Picker::Tabs => "tabs",
            Picker::Panes | Picker::TabPanes => "panes",
            Picker::Sessions => "sessions",
            Picker::Layouts => "layouts",
            Picker::Tasks => "tasks",
            Picker::Projects => "projects",
            Picker::Agents => "conversations",
            Picker::Changes => "changed files",
            Picker::Repos => "repos",
            Picker::Inbox => "waiting",
            Picker::Status => "agents",
            Picker::DockLayouts => "layouts",
        }
    }
    pub fn enter_hint(self) -> &'static str {
        match self {
            Picker::Tabs | Picker::Panes | Picker::TabPanes => "go to",
            Picker::Sessions => "switch",
            Picker::Layouts => "open in new tab",
            Picker::Tasks => "open/run/resume",
            Picker::Projects => "new tab",
            Picker::Agents => "preview",
            Picker::Changes => "diff",
            Picker::Repos => "new tab",
            Picker::Inbox | Picker::Status => "go to",
            Picker::DockLayouts => "use",
        }
    }
    /// Whether Tab goes to the selected item while keeping the palette open.
    pub fn can_peek(self) -> bool {
        matches!(
            self,
            Picker::Tabs | Picker::Panes | Picker::TabPanes | Picker::Inbox | Picker::Status
        )
    }
    /// What Ctrl x does to the selected item, if anything.
    pub fn remove_hint(self) -> Option<&'static str> {
        match self {
            Picker::Tabs | Picker::Panes | Picker::TabPanes => Some("close"),
            Picker::Sessions => Some("kill"),
            Picker::Layouts => None,
            Picker::Tasks => Some("delete"),
            Picker::Projects => Some("forget"),
            Picker::Agents => None,
            Picker::Changes => None,
            Picker::Repos => None,
            Picker::Inbox | Picker::Status => Some("mute"),
            Picker::DockLayouts => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Tab {
        position: usize,
        tab_id: usize,
    },
    Pane(PaneId),
    Session {
        name: String,
        current: bool,
    },
    // an exited session that can be resurrected
    DeadSession(String),
    NewSession(String),
    Layout(LayoutInfo),
    Task(u64),
    // create a task, with what was typed as its prompt
    NewTask(String),
    // a Claude session (by id), listed with the tasks
    ClaudeSession(String),
    // a git project, by path
    Project(String),
    // a conversation with an AI agent, see `agents`
    Agent {
        agent: String,
        id: String,
    },
    // a changed file of a git repository (its full path), see `changes`
    Change {
        path: String,
        root: String,
        untracked: bool,
        deleted: bool,
    },
    // a dock layout, by id, see `dock_layouts`
    DockLayout(&'static str),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub label: String,
    // shown dimmed next to the label
    pub detail: String,
    // shown on the right
    pub badge: String,
    pub target: Target,
    // more rows under it, dimmed (eg. the full details of an AI task)
    pub more: Vec<String>,
}

impl Item {
    pub fn haystack(&self) -> String {
        format!(
            "{} {} {} {}",
            self.label,
            self.detail,
            self.badge,
            self.more.join(" ")
        )
        .to_lowercase()
    }
    /// How many rows it takes.
    pub fn height(&self) -> usize {
        1 + self.more.len()
    }
}

pub fn tab_items(tabs: &[TabInfo]) -> Vec<Item> {
    tabs.iter()
        .map(|tab| {
            let pane_count = tab.selectable_tiled_panes_count + tab.selectable_floating_panes_count;
            let mut detail = plural(pane_count, "pane");
            if let Some(layout) = &tab.active_swap_layout_name {
                if !tab.is_swap_layout_dirty {
                    detail.push_str(&format!(", {}", layout));
                }
            }
            let flags = [
                (tab.active, "current"),
                (tab.is_fullscreen_active, "fullscreen"),
                (tab.is_sync_panes_active, "sync"),
                (tab.has_bell_notification, "bell"),
            ];
            Item {
                label: format!("{}. {}", tab.position + 1, tab.name),
                detail,
                badge: join_flags(&flags),
                target: Target::Tab {
                    position: tab.position,
                    tab_id: tab.tab_id,
                },
                more: vec![],
            }
        })
        .collect()
}

/// The panes the user can focus, in tab order - tiled panes first, top to bottom, then floating
/// ones. `only_tab` limits them to the tab at that position; `is_hidden` leaves out panes that
/// should not be listed (eg. the palette itself). Suppressed plugin panes are left out too: these
/// are mostly plugins running in the background (eg. loaded with `load_plugins`), not something
/// to go to.
pub fn pane_items(
    tabs: &[TabInfo],
    pane_manifest: &PaneManifest,
    only_tab: Option<usize>,
    is_hidden: impl Fn(&PaneInfo) -> bool,
) -> Vec<Item> {
    let mut positions: Vec<usize> = pane_manifest.panes.keys().copied().collect();
    positions.sort();
    let mut items = vec![];
    for position in positions {
        if only_tab.map_or(false, |only| only != position) {
            continue;
        }
        let tab_name = tabs
            .iter()
            .find(|tab| tab.position == position)
            .map(|tab| tab.name.as_str())
            .unwrap_or("");
        let mut panes: Vec<&PaneInfo> = pane_manifest.panes[&position]
            .iter()
            .filter(|pane| {
                pane.is_selectable && !(pane.is_plugin && pane.is_suppressed) && !is_hidden(pane)
            })
            .collect();
        panes.sort_by_key(|pane| (pane.is_floating, pane.pane_y, pane.pane_x));
        for pane in panes {
            let what = match (&pane.terminal_command, &pane.plugin_url) {
                (Some(command), _) => command.clone(),
                (None, Some(url)) => url.strip_prefix("zellij:").unwrap_or(url).to_owned(),
                (None, None) => String::new(),
            };
            let detail = match only_tab {
                Some(_) => what,
                None if what.is_empty() => format!("{}. {}", position + 1, tab_name),
                None => format!("{}. {} · {}", position + 1, tab_name, what),
            };
            let exited = match (pane.exited, pane.exit_status) {
                (true, Some(status)) => Some(format!("exited {}", status)),
                (true, None) => Some("exited".to_owned()),
                _ => None,
            };
            let mut flags: Vec<String> = [
                (pane.is_floating, "floating"),
                (pane.is_suppressed, "hidden"),
                (pane.is_fullscreen, "fullscreen"),
                (pane.is_plugin, "plugin"),
            ]
            .iter()
            .filter(|(on, _)| *on)
            .map(|(_, flag)| flag.to_string())
            .collect();
            flags.extend(exited);
            let pane_id = if pane.is_plugin {
                PaneId::Plugin(pane.id)
            } else {
                PaneId::Terminal(pane.id)
            };
            items.push(Item {
                label: pane.title.clone(),
                detail,
                badge: flags.join(" "),
                target: Target::Pane(pane_id),
                more: vec![],
            });
        }
    }
    items
}

/// The running sessions (the current one first), then the exited ones, most recent first.
pub fn session_items(sessions: &[SessionInfo], resurrectable: &[(String, Duration)]) -> Vec<Item> {
    let mut live: Vec<&SessionInfo> = sessions.iter().collect();
    live.sort_by(|a, b| {
        b.is_current_session
            .cmp(&a.is_current_session)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut items: Vec<Item> = live
        .iter()
        .map(|session| {
            let pane_count: usize = session
                .tabs
                .iter()
                .map(|tab| tab.selectable_tiled_panes_count + tab.selectable_floating_panes_count)
                .sum();
            let mut detail = format!(
                "{}, {}",
                plural(session.tabs.len(), "tab"),
                plural(pane_count, "pane")
            );
            if session.connected_clients > 0 {
                detail.push_str(&format!(
                    ", {}",
                    plural(session.connected_clients, "client")
                ));
            }
            Item {
                label: session.name.clone(),
                detail,
                badge: if session.is_current_session {
                    "current".to_owned()
                } else {
                    String::new()
                },
                target: Target::Session {
                    name: session.name.clone(),
                    current: session.is_current_session,
                },
                more: vec![],
            }
        })
        .collect();
    let mut dead: Vec<&(String, Duration)> = resurrectable.iter().collect();
    dead.sort_by_key(|(_, age)| *age);
    items.extend(dead.iter().map(|(name, age)| Item {
        label: name.clone(),
        detail: format!("exited {} ago", format_age(*age)),
        badge: "resurrect".to_owned(),
        target: Target::DeadSession(name.clone()),
        more: vec![],
    }));
    items
}

/// The layouts that can be opened in a new tab (the ones the current session knows about).
pub fn layout_items(sessions: &[SessionInfo]) -> Vec<Item> {
    let Some(current) = sessions.iter().find(|s| s.is_current_session) else {
        return vec![];
    };
    current
        .available_layouts
        .iter()
        .map(|layout| Item {
            label: layout.name().to_owned(),
            detail: match layout {
                LayoutInfo::BuiltIn(_) => "built-in",
                LayoutInfo::File(..) => "layout file",
                LayoutInfo::Url(_) => "url",
                LayoutInfo::Stringified(_) => "",
            }
            .to_owned(),
            badge: String::new(),
            target: Target::Layout(layout.clone()),
            more: vec![],
        })
        .collect()
}

/// The AI tasks and the Claude sessions (tracked with hooks, see `claude_sessions`), each with
/// where it is at: the ones waiting for the user first, then running, idle, not started and
/// ended ones - most recent first, except that tasks not started yet are listed by when they run.
/// A session that is the run of a task is not listed on its own: the task shows what it does.
/// `usage_allows`: whether the Claude usage lets a task that waits for it run.
pub fn ai_task_items(
    tasks: &[Task],
    sessions: &[Session],
    current_session: Option<&str>,
    now: u64,
    offset: i32,
    usage_allows: impl Fn(&Task) -> bool,
) -> Vec<(TaskState, Item)> {
    let mut items: Vec<((TaskState, i64, i64), Item)> = vec![];
    let mut runs_of_tasks = vec![];
    for task in tasks {
        let run = run_session(task, sessions);
        if let Some(session) = run {
            runs_of_tasks.push(session.id.as_str());
        }
        let (state, item) = task_item(task, run, now, offset, &usage_allows);
        let order = match state {
            TaskState::NotStarted => match task.at {
                Some(at) if at > now => (0, at as i64),
                Some(at) => (1, at as i64),
                None => (2, -((task.id / 1_000_000_000) as i64)),
            },
            _ => (0, -(task.run_updated.or(task.last_run).unwrap_or(0) as i64)),
        };
        items.push(((state, order.0, order.1), item));
    }
    for session in sessions {
        if runs_of_tasks.contains(&session.id.as_str()) {
            continue;
        }
        let (state, item) = session_task_item(session, current_session, now);
        items.push(((state, 0, -(session.updated as i64)), item));
    }
    items.sort_by_key(|(order, _)| *order);
    items
        .into_iter()
        .map(|((state, _, _), item)| (state, item))
        .collect()
}

/// The Claude session of a task's last run, if it is tracked: the one its hook was told is that
/// run (the latest, eg. after a /clear), or else (eg. a run from before runs were told apart) the
/// latest one in its pane since.
pub fn run_session<'a>(task: &Task, sessions: &'a [Session]) -> Option<&'a Session> {
    let last_run = task.last_run?;
    let told = sessions
        .iter()
        .filter(|s| s.task_run == Some((task.id, last_run)))
        .max_by_key(|s| s.updated);
    if told.is_some() {
        return told;
    }
    task.last_pane?;
    sessions
        .iter()
        .filter(|s| {
            s.task_run.is_none() &&
            s.zellij_session.is_some()
                && s.zellij_session == task.last_session
                && s.pane == task.last_pane
                // (the session starts a moment after the run)
                && s.updated + 5 >= last_run
        })
        .max_by_key(|s| s.updated)
}

fn task_item(
    task: &Task,
    run: Option<&Session>,
    now: u64,
    offset: i32,
    usage_allows: impl Fn(&Task) -> bool,
) -> (TaskState, Item) {
    let mut state = task.state(now);
    let upcoming = task.at.map_or(false, |at| at > now);
    let ago = |time: Option<u64>| {
        time.map(|time| format!(" {} ago", tasks::format_duration(now.saturating_sub(time))))
            .unwrap_or_default()
    };
    // what the session of the run says, while it runs
    let live_run = run.filter(|_| matches!(state, TaskState::Running | TaskState::Idle));
    let badge = match live_run.map(|session| (&session.state, &session.activity)) {
        Some((SessionState::NeedsInput, activity)) => {
            state = TaskState::NeedsInput;
            needs_input_badge(activity.as_deref())
        },
        Some((SessionState::Working, Some(tool))) if state == TaskState::Running => {
            format!("running {}", tool)
        },
        _ if state == TaskState::Running => "running".to_owned(),
        _ if upcoming && state != TaskState::Idle => format!(
            "in {}",
            tasks::format_duration(task.at.unwrap_or(now) - now)
        ),
        _ if task.is_missed(now) => "missed".to_owned(),
        _ if task.is_pending(now) && !usage_allows(task) => "waiting for usage".to_owned(),
        _ if task.is_pending(now) => "starting".to_owned(),
        _ => match task.run_status {
            Some(RunStatus::Done) => format!("done{}", ago(task.run_updated)),
            Some(RunStatus::Failed) => format!("API error{}", ago(task.run_updated)),
            Some(RunStatus::Exited(Some(code))) if code != 0 => {
                format!("exit code {},{}", code, ago(task.run_updated))
            },
            Some(_) => format!("exited{}", ago(task.run_updated)),
            None if task.last_run.is_some() => format!("ran{}", ago(task.last_run)),
            None => "not started".to_owned(),
        },
    };
    let mut info = vec![task.agent.clone()];
    // (a task that waits for usage was set to run when it was saved)
    let waits_for_usage = task.usage_below.is_some() && task.is_pending(now);
    if let Some(at) = task.at.filter(|_| !waits_for_usage) {
        info.push(tasks::format_time(at, now, offset));
    }
    match task.usage_below {
        Some(100) => info.push("when usage is available".to_owned()),
        Some(below) => info.push(format!("when usage < {}%", below)),
        None => {},
    }
    // why the last run ended (or failed), as its session told
    if matches!(
        task.run_status,
        Some(RunStatus::Failed | RunStatus::Exited(_))
    ) {
        if let Some(outcome) = run.and_then(Session::outcome) {
            info.push(outcome);
        }
    }
    let more = vec![info.join(" · "), task.cwd.clone()];
    // the title Claude Code gave the run, once it has one, else the prompt
    let label = run
        .and_then(|session| session.claude_title.as_deref())
        .unwrap_or(&task.prompt);
    let item = Item {
        label: label.split_whitespace().collect::<Vec<_>>().join(" "),
        detail: String::new(),
        badge,
        target: Target::Task(task.id),
        more,
    };
    (state, item)
}

fn needs_input_badge(activity: Option<&str>) -> String {
    match activity {
        Some(activity) => format!("needs {}", activity),
        None => "needs input".to_owned(),
    }
}

/// A Claude session, listed like a task: its title (see `Session::title`), where it runs and what
/// it does.
fn session_task_item(
    session: &Session,
    current_session: Option<&str>,
    now: u64,
) -> (TaskState, Item) {
    let ago = tasks::format_duration(now.saturating_sub(session.updated));
    let (state, badge) = match &session.state {
        SessionState::NeedsInput => (
            TaskState::NeedsInput,
            needs_input_badge(session.activity.as_deref()),
        ),
        SessionState::Working => (
            TaskState::Running,
            match &session.activity {
                Some(tool) => format!("running {}", tool),
                None => "running".to_owned(),
            },
        ),
        SessionState::Idle if session.first_prompt.is_none() => (TaskState::Idle, "new".to_owned()),
        SessionState::Idle => (TaskState::Idle, format!("done {} ago", ago)),
        SessionState::Ended(_) => (TaskState::Ended, format!("ended {} ago", ago)),
    };
    let mut info = vec!["claude".to_owned()];
    if session.is_live() {
        info.push(match (&session.zellij_session, session.pane) {
            (Some(name), Some(_)) if Some(name.as_str()) == current_session => {
                "this session".to_owned()
            },
            (Some(name), _) => format!("session {}", name),
            (None, _) => "outside Zellij".to_owned(),
        });
    }
    if let Some(outcome) = session.outcome() {
        info.push(outcome);
    }
    let mut more = vec![info.join(" · "), session.cwd.clone()];
    if let Some(last) = session
        .last_prompt
        .as_ref()
        .filter(|last| session.first_prompt.as_ref() != Some(*last))
    {
        more.push(format!(
            "last: {}",
            last.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }
    let item = Item {
        label: session.title(),
        detail: String::new(),
        badge,
        target: Target::ClaudeSession(session.id.clone()),
        more,
    };
    (state, item)
}

/// Offered at the end of the task list: a new task, with what was typed as its prompt.
pub fn new_task_item(typed: &str) -> Item {
    let prompt = typed.trim();
    Item {
        label: if prompt.is_empty() {
            "+ New task".to_owned()
        } else {
            format!("+ New task: {}", prompt)
        },
        detail: String::new(),
        badge: "create".to_owned(),
        target: Target::NewTask(prompt.to_owned()),
        more: vec![],
    }
}

/// Offered at the end of the session list when what was typed is not the name of a session.
pub fn new_session_item(typed: &str, items: &[Item]) -> Option<Item> {
    let name = typed.trim();
    if name.is_empty() || name.contains('/') || items.iter().any(|item| item.label == name) {
        return None;
    }
    Some(Item {
        label: name.to_owned(),
        detail: "new session".to_owned(),
        badge: "create".to_owned(),
        target: Target::NewSession(name.to_owned()),
        more: vec![],
    })
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {}", noun)
    } else {
        format!("{} {}s", count, noun)
    }
}

fn join_flags(flags: &[(bool, &str)]) -> String {
    flags
        .iter()
        .filter(|(on, _)| *on)
        .map(|(_, flag)| *flag)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_age(age: Duration) -> String {
    let seconds = age.as_secs();
    match seconds {
        0..=59 => format!("{}s", seconds),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        for picker in Picker::ALL {
            assert_eq!(Picker::from_message(picker.message()), Some(picker));
        }
        assert_eq!(Picker::from_message("open"), None);
    }

    #[test]
    fn new_session_is_offered_only_for_new_names() {
        let existing = session_items(&[], &[("old".to_owned(), Duration::from_secs(90))]);
        assert_eq!(existing[0].detail, "exited 1m ago");
        assert!(new_session_item("old", &existing).is_none());
        assert!(new_session_item("  ", &existing).is_none());
        assert!(new_session_item("a/b", &existing).is_none());
        assert_eq!(
            new_session_item(" new ", &existing).map(|item| item.target),
            Some(Target::NewSession("new".to_owned()))
        );
    }

    fn task_items(tasks: &[Task], now: u64, usage_allows: fn(&Task) -> bool) -> Vec<Item> {
        ai_task_items(tasks, &[], None, now, 0, usage_allows)
            .into_iter()
            .map(|(_, item)| item)
            .collect()
    }

    #[test]
    fn tasks_are_listed_by_where_they_are_at() {
        let now = 1_000_000;
        let task = |id, at: Option<u64>, last_run: Option<u64>| Task {
            id,
            prompt: format!("task {}", id),
            cwd: "C:\\Users\\me\\source\\repos\\app".to_owned(),
            agent: "claude".to_owned(),
            at,
            usage_below: None,
            last_run,
            last_session: None,
            ..Default::default()
        };
        let tasks = vec![
            task(1, None, Some(now - 120)),
            task(2, None, None),
            task(3, Some(now + 7200), None),
            task(4, Some(now - 3600), None),
            task(5, Some(now + 60), None),
        ];
        let items = task_items(&tasks, now, |_| true);
        let badges: Vec<(String, String)> = items
            .iter()
            .map(|item| (item.label.clone(), item.badge.clone()))
            .collect();
        let expected = [
            ("task 5", "in 1m"),
            ("task 3", "in 2h"),
            ("task 4", "missed"),
            ("task 2", "not started"),
            ("task 1", "ran 2m ago"),
        ];
        assert_eq!(
            badges,
            expected
                .iter()
                .map(|(label, badge)| (label.to_string(), badge.to_string()))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            items[3].more,
            ["claude", "C:\\Users\\me\\source\\repos\\app"]
        );
        let waiting = Task {
            usage_below: Some(80),
            ..task(6, Some(now - 3600), None)
        };
        let items = task_items(&[waiting.clone()], now, |_| false);
        assert_eq!(items[0].badge, "waiting for usage");
        assert_eq!(items[0].more[0], "claude · when usage < 80%");
        let items = task_items(&[waiting], now, |_| true);
        assert_eq!(items[0].badge, "starting");
        // runs: running ones first
        let run = |id, status| Task {
            run_status: Some(status),
            run_updated: Some(now - 60),
            ..task(id, None, Some(now - 600))
        };
        let items = task_items(
            &[
                run(7, RunStatus::Done),
                run(8, RunStatus::Exited(Some(1))),
                run(9, RunStatus::Running),
            ],
            now,
            |_| true,
        );
        let badges: Vec<&str> = items.iter().map(|item| item.badge.as_str()).collect();
        assert_eq!(badges, ["running", "done 1m ago", "exit code 1, 1m ago"]);
        assert_eq!(
            new_task_item(" fix it ").target,
            Target::NewTask("fix it".to_owned())
        );
    }

    #[test]
    fn claude_sessions_are_listed_as_tasks() {
        let now = 1_000_000;
        let session = |id: &str, state, pane| Session {
            id: id.to_owned(),
            cwd: "/home/me/repo".to_owned(),
            zellij_session: Some("main".to_owned()),
            pane,
            state,
            activity: None,
            first_prompt: Some(format!("prompt {}", id)),
            last_prompt: None,
            claude_title: None,
            started: now - 100,
            updated: now - 60,
            last_event: 0,
            transcript: None,
            task_run: None,
            process: None,
        };
        // the run of a task: shown as the task, which needs input like its session
        let task = Task {
            id: 1,
            prompt: "the task".to_owned(),
            agent: "claude".to_owned(),
            last_run: Some(now - 110),
            last_session: Some("main".to_owned()),
            last_pane: Some(4),
            run_status: Some(RunStatus::Running),
            ..Default::default()
        };
        let sessions = vec![
            Session {
                activity: Some("permission for Bash".to_owned()),
                // (told it is the run, though in another pane)
                task_run: Some((1, now - 110)),
                // (shown rather than the task's prompt)
                claude_title: Some("Do the task".to_owned()),
                ..session("run", SessionState::NeedsInput, Some(9))
            },
            session(
                "other",
                SessionState::Ended(Some("exit".to_owned())),
                Some(5),
            ),
            Session {
                last_prompt: Some("and  the tests".to_owned()),
                // (the title Claude Code gave it is shown rather than its first prompt)
                claude_title: Some("Fix the  tests".to_owned()),
                ..session("here", SessionState::Idle, Some(6))
            },
            Session {
                zellij_session: None,
                pane: None,
                activity: Some("Edit".to_owned()),
                ..session("outside", SessionState::Working, None)
            },
        ];
        let items = ai_task_items(&[task], &sessions, Some("main"), now, 0, |_| true);
        let rows: Vec<(TaskState, &str, &str, Vec<&str>)> = items
            .iter()
            .map(|(state, item)| {
                (
                    *state,
                    item.label.as_str(),
                    item.badge.as_str(),
                    item.more.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (
                    TaskState::NeedsInput,
                    "Do the task",
                    "needs permission for Bash",
                    vec!["claude", ""]
                ),
                (
                    TaskState::Running,
                    "prompt outside",
                    "running Edit",
                    vec!["claude · outside Zellij", "/home/me/repo"]
                ),
                (
                    TaskState::Idle,
                    "Fix the tests",
                    "done 1m ago",
                    vec![
                        "claude · this session",
                        "/home/me/repo",
                        "last: and the tests"
                    ]
                ),
                (
                    TaskState::Ended,
                    "prompt other",
                    "ended 1m ago",
                    vec!["claude · ended: exit", "/home/me/repo"]
                ),
            ]
        );
    }

    #[test]
    fn panes_are_listed_in_tab_order_without_hidden_ones() {
        let pane = |id, title: &str, tab_y| PaneInfo {
            id,
            title: title.to_owned(),
            is_selectable: true,
            pane_y: tab_y,
            ..Default::default()
        };
        let mut manifest = PaneManifest::default();
        let background_plugin = PaneInfo {
            is_plugin: true,
            is_suppressed: true,
            ..pane(5, "(.) - zellij:bars", 0)
        };
        let hidden_terminal = PaneInfo {
            is_suppressed: true,
            ..pane(6, "d", 20)
        };
        manifest.panes.insert(
            1,
            vec![
                pane(3, "c", 0),
                pane(4, "palette", 0),
                background_plugin,
                hidden_terminal,
            ],
        );
        manifest
            .panes
            .insert(0, vec![pane(2, "b", 10), pane(1, "a", 0)]);
        let titles = |only_tab| {
            pane_items(&[], &manifest, only_tab, |p| p.title == "palette")
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(titles(None), vec!["a", "b", "c", "d"]);
        assert_eq!(titles(Some(1)), vec!["c", "d"]);
    }
}
