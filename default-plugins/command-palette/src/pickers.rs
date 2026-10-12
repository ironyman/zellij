//! Pages of the palette that list things in the session (tabs, panes, sessions, layouts) to jump
//! to or act on, rather than commands.

use std::time::Duration;

use zellij_tile::prelude::*;

use crate::tasks::{self, RunStatus, Task};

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
}

impl Picker {
    pub const ALL: [Picker; 6] = [
        Picker::Tabs,
        Picker::Panes,
        Picker::TabPanes,
        Picker::Sessions,
        Picker::Layouts,
        Picker::Tasks,
    ];
    pub fn title(self) -> &'static str {
        match self {
            Picker::Tabs => "Tabs",
            Picker::Panes => "Panes",
            Picker::TabPanes => "Panes in tab",
            Picker::Sessions => "Sessions",
            Picker::Layouts => "Layouts",
            Picker::Tasks => "AI tasks",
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
        }
    }
    pub fn enter_hint(self) -> &'static str {
        match self {
            Picker::Tabs | Picker::Panes | Picker::TabPanes => "go to",
            Picker::Sessions => "switch",
            Picker::Layouts => "open in new tab",
            Picker::Tasks => "open or run",
        }
    }
    /// Whether Tab goes to the selected item while keeping the palette open.
    pub fn can_peek(self) -> bool {
        matches!(self, Picker::Tabs | Picker::Panes | Picker::TabPanes)
    }
    /// What Ctrl x does to the selected item, if anything.
    pub fn remove_hint(self) -> Option<&'static str> {
        match self {
            Picker::Tabs | Picker::Panes | Picker::TabPanes => Some("close"),
            Picker::Sessions => Some("kill"),
            Picker::Layouts => None,
            Picker::Tasks => Some("delete"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Tab { position: usize, tab_id: usize },
    Pane(PaneId),
    Session { name: String, current: bool },
    // an exited session that can be resurrected
    DeadSession(String),
    NewSession(String),
    Layout(LayoutInfo),
    Task(u64),
    // create a task, with what was typed as its prompt
    NewTask(String),
}

#[derive(Debug, Clone)]
pub struct Item {
    pub label: String,
    // shown dimmed next to the label
    pub detail: String,
    // shown on the right
    pub badge: String,
    pub target: Target,
}

impl Item {
    pub fn haystack(&self) -> String {
        format!("{} {} {}", self.label, self.detail, self.badge).to_lowercase()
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
        })
        .collect()
}

/// Upcoming scheduled tasks first (soonest first), then missed ones, then the ones that are run by
/// hand and have not run yet, then the rest (most recently run first).
/// `usage_allows`: whether the Claude usage lets a task that waits for it run.
pub fn task_items(
    tasks: &[Task],
    now: u64,
    offset: i32,
    usage_allows: impl Fn(&Task) -> bool,
) -> Vec<Item> {
    let upcoming = |task: &Task| task.at.map_or(false, |at| at > now);
    let running = |task: &Task| task.run_status == Some(RunStatus::Running);
    let mut sorted: Vec<&Task> = tasks.iter().collect();
    sorted.sort_by_key(|task| {
        if running(task) {
            (0, -(task.last_run.unwrap_or(0) as i64))
        } else if upcoming(task) {
            (1, task.at.unwrap_or(0) as i64)
        } else if task.is_pending(now) {
            (2, task.at.unwrap_or(0) as i64)
        } else if task.last_run.is_none() {
            (3, task.id as i64)
        } else {
            (4, -(task.last_run.unwrap_or(0) as i64))
        }
    });
    let ago = |time: Option<u64>| {
        time.map(|time| format!(" {} ago", tasks::format_duration(now.saturating_sub(time))))
            .unwrap_or_default()
    };
    sorted
        .into_iter()
        .map(|task| {
            let badge = if running(task) {
                "running".to_owned()
            } else if upcoming(task) {
                format!(
                    "in {}",
                    tasks::format_duration(task.at.unwrap_or(now) - now)
                )
            } else if task.is_missed(now) {
                "missed".to_owned()
            } else if task.is_pending(now) && !usage_allows(task) {
                "waiting for usage".to_owned()
            } else if task.is_pending(now) {
                "starting".to_owned()
            } else if let Some(status) = task.run_status {
                match status {
                    RunStatus::Done => format!("done{}", ago(task.run_updated)),
                    RunStatus::Exited(Some(code)) if code != 0 => {
                        format!("exit code {},{}", code, ago(task.run_updated))
                    },
                    _ => format!("exited{}", ago(task.run_updated)),
                }
            } else if let Some(last_run) = task.last_run {
                format!(
                    "ran {} ago",
                    tasks::format_duration(now.saturating_sub(last_run))
                )
            } else {
                "manual".to_owned()
            };
            let mut detail = vec![];
            // (a task that waits for usage was set to run when it was saved)
            let waits_for_usage = task.usage_below.is_some() && task.is_pending(now);
            if let Some(at) = task.at.filter(|_| !waits_for_usage) {
                detail.push(tasks::format_time(at, now, offset));
            }
            match task.usage_below {
                Some(100) => detail.push("when usage is available".to_owned()),
                Some(below) => detail.push(format!("when usage < {}%", below)),
                None => {},
            }
            detail.push(task.agent.clone());
            detail.push(short_path(&task.cwd));
            Item {
                label: task.prompt.split_whitespace().collect::<Vec<_>>().join(" "),
                detail: detail.join(" · "),
                badge,
                target: Target::Task(task.id),
            }
        })
        .collect()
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
    }
}

/// The last two folders of a path, eg. "repos/zellij".
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if parts.len() <= 2 {
        return path.to_owned();
    }
    format!("…/{}", parts[parts.len() - 2..].join("/"))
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

    #[test]
    fn upcoming_tasks_are_listed_first() {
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
        let items = task_items(&tasks, now, 0, |_| true);
        let badges: Vec<(String, String)> = items
            .iter()
            .map(|item| (item.label.clone(), item.badge.clone()))
            .collect();
        let expected = [
            ("task 5", "in 1m"),
            ("task 3", "in 2h"),
            ("task 4", "missed"),
            ("task 2", "manual"),
            ("task 1", "ran 2m ago"),
        ];
        assert_eq!(
            badges,
            expected
                .iter()
                .map(|(label, badge)| (label.to_string(), badge.to_string()))
                .collect::<Vec<_>>()
        );
        assert_eq!(items[3].detail, "claude · …/repos/app");
        let waiting = Task {
            usage_below: Some(80),
            ..task(6, Some(now - 3600), None)
        };
        let items = task_items(&[waiting.clone()], now, 0, |_| false);
        assert_eq!(items[0].badge, "waiting for usage");
        assert_eq!(items[0].detail, "when usage < 80% · claude · …/repos/app");
        let items = task_items(&[waiting], now, 0, |_| true);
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
            0,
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
