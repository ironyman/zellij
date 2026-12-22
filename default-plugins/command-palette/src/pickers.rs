//! Pages of the palette that list things in the session (tabs, panes, sessions, layouts) to jump
//! to or act on, rather than commands.

use std::time::Duration;

use zellij_tile::prelude::*;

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
}

impl Picker {
    pub const ALL: [Picker; 12] = [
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
    ];
    /// Whether this page is one of the pages' plugin (see `commands::PAGES_URL`), not the
    /// palette's.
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Tab { position: usize, tab_id: usize },
    Pane(PaneId),
    Session { name: String, current: bool },
    // an exited session that can be resurrected
    DeadSession(String),
    NewSession(String),
    Layout(LayoutInfo),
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
