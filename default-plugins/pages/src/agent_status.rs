//! The "Agent status" page: the AI agents running in panes, by what they need from the user (an
//! idea from herdr's sidebar). An agent reports its status to the terminal it runs in (OSC 7501,
//! see `ProgramStatusRecord`), and each row is one of
//! - needs you: it is blocked on a permission or a question (or failed),
//! - done: it finished a turn that wasn't looked at yet (the pane's attention isn't seen),
//! - working,
//! - idle: it finished and was looked at, or never started.
//!
//! The rows are in sections by those (the most urgent first, then the one that changed last), or
//! by tab. A section folds (its rows hidden, its count and most urgent sign kept) with a click
//! on its header. Docked (see docs/DOCKS.md), it is a sidebar of the agents that stays in view.

use std::collections::BTreeMap;

use zellij_tile::prelude::*;
use zellij_utils::attention::AttentionStatus;

use crate::pickers::{Item, Target};

/// What an agent needs, the most urgent first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    NeedsYou,
    Done,
    Working,
    Idle,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::NeedsYou => "Needs you",
            Section::Done => "Done",
            Section::Working => "Working",
            Section::Idle => "Idle",
        }
    }
    /// Its sign: `frame` turns the working one (a spinner, one step a render).
    pub fn mark(self, frame: usize) -> &'static str {
        const SPINNER: [&str; 4] = ["◐", "◓", "◑", "◒"];
        match self {
            Section::NeedsYou => "●",
            Section::Done => "●",
            Section::Working => SPINNER[frame % SPINNER.len()],
            Section::Idle => "○",
        }
    }
}

/// How the rows are put together: by what they need, or by the tab they are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Grouping {
    #[default]
    Priority,
    Tabs,
    Agents,
}

impl Grouping {
    /// The next one `Alt g` goes to: by need, by tab, by agent.
    pub fn next(self) -> Grouping {
        match self {
            Grouping::Priority => Grouping::Tabs,
            Grouping::Tabs => Grouping::Agents,
            Grouping::Agents => Grouping::Priority,
        }
    }
}

/// An agent running in a pane, as the page shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub pane_id: u32,
    pub section: Section,
    /// What it works on (its conversation's title), or the agent's name
    pub title: String,
    pub agent: String,
    /// The folder it runs in (its name)
    pub folder: String,
    /// The folder it runs in (its path), if known
    pub cwd: String,
    /// What it says it does or asks for (eg. "Approve Bash: cargo test")
    pub what: String,
    /// Since when it is in its section (milliseconds since the epoch): done and idle are one
    /// state for this, so looking at a finished agent doesn't make it new again
    pub since_ms: u64,
    pub tab_position: usize,
    pub tab_name: String,
    pub focused: bool,
}

impl Row {
    pub fn haystack(&self) -> String {
        format!(
            "{} {} {} {} {} {}",
            self.title,
            self.agent,
            self.folder,
            self.what,
            self.tab_name,
            self.section.title()
        )
        .to_lowercase()
    }
    pub fn item(&self, now_ms: u64) -> Item {
        Item {
            label: self.title.clone(),
            detail: self.detail(),
            badge: crate::inbox::ago(now_ms, self.since_ms),
            target: Target::Pane(PaneId::Terminal(self.pane_id)),
            more: vec![],
        }
    }
    /// What is shown dimmed after the title: the agent, its folder and what it says.
    pub fn detail(&self) -> String {
        [
            self.agent.as_str(),
            self.folder.as_str(),
            self.what.as_str(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }
    /// The key of the header it is under.
    pub fn group_key(&self, grouping: Grouping) -> String {
        match grouping {
            Grouping::Priority => self.section.title().to_owned(),
            Grouping::Tabs => format!("tab {}", self.tab_position),
            Grouping::Agents => format!("agent {}", self.agent),
        }
    }
}

/// What is known of an agent pane between updates (to tell since when it is in its state).
#[derive(Debug, Clone, PartialEq)]
struct Known {
    state: ProgramState,
    since_ms: u64,
    finished_ms: Option<u64>,
    busy_since_ms: u64,
    agent: AiAgent,
}

#[derive(Debug, Default)]
pub struct AgentStatus {
    known: BTreeMap<u32, Known>,
}

impl AgentStatus {
    /// The state of the agent in the pane, if one runs in it.
    pub fn state(&self, pane_id: u32) -> Option<ProgramState> {
        self.known.get(&pane_id).map(|known| known.state)
    }
    /// Takes the status of the panes in `manifest`. Whether an agent changed.
    pub fn update(&mut self, manifest: &PaneManifest) -> bool {
        let mut known = BTreeMap::new();
        for pane in manifest.panes.values().flatten() {
            if pane.is_plugin {
                continue;
            }
            let Some(record) = pane.program_status.iter().find(|record| record.is_root()) else {
                continue;
            };
            let previous = self.known.get(&pane.id);
            let Some(agent) = record
                .app
                .as_deref()
                .and_then(AiAgent::from_status_app)
                .or(previous.map(|p| p.agent))
            else {
                continue;
            };
            let state = record.state.unwrap_or(ProgramState::Idle);
            let changed = previous.map_or(true, |p| p.state != state);
            let since_ms = match previous {
                Some(previous) if !changed => previous.since_ms,
                _ => record.updated_ms,
            };
            let is_busy = |state: ProgramState| {
                matches!(state, ProgramState::Working | ProgramState::Blocked)
            };
            let busy_since_ms = match previous {
                Some(previous) if is_busy(previous.state) && is_busy(state) => {
                    previous.busy_since_ms
                },
                _ => since_ms,
            };
            let finished_ms = match state {
                ProgramState::Done | ProgramState::Error if changed || previous.is_none() => {
                    Some(record.updated_ms)
                },
                ProgramState::Idle if previous.map_or(false, |p| is_busy(p.state)) => {
                    Some(record.updated_ms)
                },
                _ => previous.and_then(|p| p.finished_ms),
            };
            known.insert(
                pane.id,
                Known {
                    state,
                    since_ms,
                    finished_ms,
                    busy_since_ms,
                    agent,
                },
            );
        }
        let changed = known != self.known;
        self.known = known;
        changed
    }

    /// The rows, in order: by section (or tab, then section), then the one that changed last.
    /// `is_hidden` leaves panes out.
    pub fn rows(
        &self,
        tabs: &[TabInfo],
        manifest: &PaneManifest,
        grouping: Grouping,
        is_hidden: impl Fn(&PaneInfo) -> bool,
    ) -> Vec<Row> {
        let mut rows = vec![];
        for (position, panes) in &manifest.panes {
            let tab_name = tabs
                .iter()
                .find(|tab| tab.position == *position)
                .map(|tab| tab.name.clone())
                .unwrap_or_default();
            for pane in panes {
                if pane.is_plugin || is_hidden(pane) {
                    continue;
                }
                let Some(known) = self.known.get(&pane.id) else {
                    continue;
                };
                let record = pane.program_status.iter().find(|record| record.is_root());
                let section = section_of(known, pane);
                let since_ms = match section {
                    Section::NeedsYou | Section::Working => known.since_ms,
                    Section::Done | Section::Idle => known.finished_ms.unwrap_or(known.since_ms),
                };
                let title = [
                    record.and_then(|record| record.title.as_deref()),
                    Some(pane.title.as_str()),
                ]
                .into_iter()
                .flatten()
                .find_map(meaningful_title)
                .unwrap_or_else(|| known.agent.label().to_owned());
                let what = match (section, record.and_then(|record| record.msg.as_deref())) {
                    (Section::NeedsYou | Section::Working, Some(message)) => message.to_owned(),
                    (Section::NeedsYou, None) => match record.and_then(|record| record.kind) {
                        Some(kind) => format!("waits for {}", kind.as_str()),
                        None => "waits for you".to_owned(),
                    },
                    _ => String::new(),
                };
                // (the pane's, else its conversation's: an agent started as a command may have
                // none known)
                let cwd = pane
                    .command_state
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.path.clone())
                    .filter(|cwd| !cwd.is_empty())
                    .or_else(|| pane.agent_conversation.as_ref().and_then(|c| c.cwd.clone()))
                    .unwrap_or_default();
                let folder = folder_name(&cwd);
                rows.push(Row {
                    pane_id: pane.id,
                    section,
                    title: sanitize_display_text(&title),
                    agent: known.agent.label().to_owned(),
                    folder,
                    cwd,
                    what: sanitize_display_text(&what),
                    since_ms,
                    tab_position: *position,
                    tab_name: tab_name.clone(),
                    focused: pane.is_focused,
                });
            }
        }
        rows.sort_by(|a, b| {
            let group = |row: &Row| match grouping {
                Grouping::Priority => (0, String::new()),
                Grouping::Tabs => (row.tab_position, String::new()),
                Grouping::Agents => (0, row.agent.to_lowercase()),
            };
            group(a)
                .cmp(&group(b))
                .then(a.section.cmp(&b.section))
                .then(b.since_ms.cmp(&a.since_ms))
                .then(a.pane_id.cmp(&b.pane_id))
        });
        rows
    }
}

/// What an agent pane needs: blocked (or failed) needs you; finished and not looked at since is
/// done; then working or idle.
fn section_of(known: &Known, pane: &PaneInfo) -> Section {
    let attention = pane.attention.effective_status();
    match known.state {
        ProgramState::Blocked | ProgramState::Error => return Section::NeedsYou,
        ProgramState::Working => return Section::Working,
        _ => {},
    }
    if attention == AttentionStatus::NeedsYou {
        return Section::NeedsYou;
    }
    let unseen = matches!(attention, AttentionStatus::Done | AttentionStatus::Failed)
        && !pane.attention.seen;
    if known.finished_ms.is_some() && unseen {
        Section::Done
    } else {
        Section::Idle
    }
}

/// `title` as the title of what an AI agent works on, without the spinner or sign it starts
/// with (eg. Claude Code's "✳ Fix the build"). None when it is only the name of a program or a
/// shell, or Zellij's name for a pane or tab (as the bars' AI menu tells them).
fn meaningful_title(title: &str) -> Option<String> {
    let title = title
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim();
    let lower = title.to_lowercase();
    let program = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    let program = program.strip_suffix(".exe").unwrap_or(program);
    let is_agent = AiAgent::ALL.into_iter().any(|agent| {
        [agent.name(), agent.label(), agent.program()]
            .iter()
            .any(|name| name.to_lowercase() == program)
            || agent.status_apps().contains(&program)
    });
    let is_shell = [
        "pwsh",
        "powershell",
        "cmd",
        "bash",
        "zsh",
        "fish",
        "sh",
        "nu",
    ]
    .contains(&program);
    let is_zellij_name = lower.starts_with("pane #") || lower.starts_with("tab #");
    (!title.is_empty() && !is_agent && !is_shell && !is_zellij_name).then(|| title.to_owned())
}

fn folder_name(path: &str) -> String {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// The count of rows in each section, for the headers of folded ones and the page's title.
pub fn counts(rows: &[Row]) -> BTreeMap<Section, usize> {
    let mut counts = BTreeMap::new();
    for row in rows {
        *counts.entry(row.section).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pane(id: u32, state: ProgramState, updated_ms: u64) -> PaneInfo {
        PaneInfo {
            id,
            title: format!("✳ Task {}", id),
            program_status: vec![ProgramStatusRecord {
                id: None,
                state: Some(state),
                kind: None,
                progress: None,
                app: Some("claude-code".to_owned()),
                title: None,
                msg: None,
                updated_ms,
            }],
            ..Default::default()
        }
    }

    fn manifest(panes: Vec<PaneInfo>) -> PaneManifest {
        PaneManifest {
            panes: HashMap::from([(0, panes)]),
            ..Default::default()
        }
    }

    #[test]
    fn agents_are_in_sections_by_what_they_need() {
        let mut status = AgentStatus::default();
        status.update(&manifest(vec![
            pane(1, ProgramState::Working, 10),
            pane(2, ProgramState::Working, 20),
            pane(3, ProgramState::Working, 30),
            pane(4, ProgramState::Idle, 40),
        ]));
        // 1 asks for a permission, 2 finishes (not looked at), 3 finishes and is looked at
        let mut done = pane(2, ProgramState::Done, 50);
        done.attention.status = AttentionStatus::Done;
        let mut seen = pane(3, ProgramState::Done, 60);
        seen.attention.status = AttentionStatus::Done;
        seen.attention.seen = true;
        assert!(status.update(&manifest(vec![
            pane(1, ProgramState::Blocked, 45),
            done,
            seen,
            pane(4, ProgramState::Idle, 40),
        ])));
        let rows = status.rows(&[], &manifest_again(&status), Grouping::Priority, |_| false);
        let sections: Vec<(u32, Section)> =
            rows.iter().map(|row| (row.pane_id, row.section)).collect();
        assert_eq!(
            sections,
            vec![
                (1, Section::NeedsYou),
                (2, Section::Done),
                (3, Section::Idle),
                (4, Section::Idle)
            ]
        );
        assert_eq!(rows[0].title, "Task 1");
    }

    // the same panes as the last update (`rows` reads the attention from the manifest)
    fn manifest_again(_status: &AgentStatus) -> PaneManifest {
        let mut done = pane(2, ProgramState::Done, 50);
        done.attention.status = AttentionStatus::Done;
        let mut seen = pane(3, ProgramState::Done, 60);
        seen.attention.status = AttentionStatus::Done;
        seen.attention.seen = true;
        manifest(vec![
            pane(1, ProgramState::Blocked, 45),
            done,
            seen,
            pane(4, ProgramState::Idle, 40),
        ])
    }
}
