//! The AI agent panes that the menu of the AI usage meters lists, with how each is going. An AI
//! agent (Claude Code, Antigravity, OpenCode) reports its status to the terminal it runs in (OSC
//! 7501, eg. "working", "blocked" on a permission or a question, "done"), and the server passes it
//! on with each pane (`PaneInfo::program_status`): a pane runs an agent while its status names one
//! (see `AiAgent::from_status_app`). No hooks are needed.
//!
//! The list is in the order the agents last finished, the most recent first (those that have not
//! finished yet after them), and can be grouped by the folder each runs in.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};
use zellij_tile::prelude::*;

// the longest an agent's message (eg. the permission it asks for) is shown
const MAX_MESSAGE: usize = 40;
/// How much of an agent's title is shown
const MAX_TITLE: usize = 32;
// the longest a folder is shown (its whole path is cut short from the left)
const MAX_FOLDER: usize = 32;

/// An AI agent running in a pane, and how it is going.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentPane {
    pub pane_id: u32,
    pub agent: AiAgent,
    pub state: ProgramState,
    /// What it waits for, when it is blocked
    pub kind: Option<BlockedKind>,
    /// What it says it is doing or asks for (eg. "Approve Bash: echo hello")
    pub message: Option<String>,
    /// Since when it is in its state (milliseconds since the epoch)
    pub since_ms: u64,
    /// When it last finished (or was interrupted), if it did since this was known
    pub finished_ms: Option<u64>,
    /// Whether it was interrupted (it went back to idle without saying it was done)
    pub interrupted: bool,
    /// What it is about: the title it reports, or else the title it gave its pane (eg. Claude
    /// Code's conversation topic), if it is more than a program's name
    pub title: Option<String>,
}

/// A line of the list: a folder the panes after it run in (when they are grouped), or a pane
/// (its index in `AgentPanes::listed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Folder(String),
    Pane(usize),
}

#[derive(Debug, Default)]
pub struct AgentPanes {
    panes: BTreeMap<u32, AgentPane>,
    // the working directory of each terminal pane (from `Event::CwdChanged`)
    cwds: BTreeMap<u32, String>,
}

impl AgentPanes {
    /// Takes the status of the panes in `manifest`. Whether the list changed.
    pub fn update(&mut self, manifest: &PaneManifest) -> bool {
        let mut panes = BTreeMap::new();
        for pane in manifest.panes.values().flatten() {
            if pane.is_plugin {
                continue;
            }
            if let Some(cwd) = pane.command_state.cwd.as_ref() {
                // (the shell's report of its folder, until the process's is known)
                self.cwds.entry(pane.id).or_insert_with(|| cwd.path.clone());
            }
            let previous = self.panes.get(&pane.id);
            if let Some(agent_pane) = agent_pane(pane, previous) {
                panes.insert(pane.id, agent_pane);
            }
        }
        self.cwds.retain(|pane_id, _| {
            manifest
                .panes
                .values()
                .flatten()
                .any(|pane| !pane.is_plugin && pane.id == *pane_id)
        });
        let changed = panes != self.panes;
        self.panes = panes;
        changed
    }

    /// The working directory of the terminal pane `pane_id` changed. Whether the list changed.
    pub fn set_cwd(&mut self, pane_id: u32, cwd: String) -> bool {
        let changed = self.cwds.get(&pane_id) != Some(&cwd) && self.panes.contains_key(&pane_id);
        self.cwds.insert(pane_id, cwd);
        changed
    }

    pub fn cwd(&self, pane_id: u32) -> Option<&str> {
        self.cwds.get(&pane_id).map(String::as_str)
    }

    /// The panes, the one that finished last first: those that have not finished yet come after
    /// the others, the one that changed last first.
    pub fn listed(&self) -> Vec<&AgentPane> {
        let mut panes: Vec<&AgentPane> = self.panes.values().collect();
        panes.sort_by(|a, b| {
            let key =
                |pane: &AgentPane| (pane.finished_ms.is_some(), pane.finished_ms, pane.since_ms);
            key(b).cmp(&key(a)).then(a.pane_id.cmp(&b.pane_id))
        });
        panes
    }

    /// The lines of the list: the panes in `listed` order, after the folder they run in if
    /// `group_by_folder` (the folders in the order of the first of their panes).
    pub fn rows(&self, group_by_folder: bool, path: AgentPanesPath) -> Vec<Row> {
        let listed = self.listed();
        if !group_by_folder {
            return (0..listed.len()).map(Row::Pane).collect();
        }
        let mut groups: Vec<(String, Vec<usize>)> = vec![];
        for (index, pane) in listed.iter().enumerate() {
            let folder = self
                .cwd(pane.pane_id)
                .map(|cwd| shown_folder(cwd, path))
                .unwrap_or_else(|| "?".to_owned());
            match groups.iter_mut().find(|(name, _)| *name == folder) {
                Some((_, indices)) => indices.push(index),
                None => groups.push((folder, vec![index])),
            }
        }
        groups
            .into_iter()
            .flat_map(|(folder, indices)| {
                std::iter::once(Row::Folder(folder)).chain(indices.into_iter().map(Row::Pane))
            })
            .collect()
    }

    /// How the pane at `index` of `listed` is shown in the menu: its symbol, what it says, and
    /// how long ago it finished or since when it is in its state (at the right end).
    pub fn item_text(
        &self,
        index: usize,
        show_folder: bool,
        path: AgentPanesPath,
        now_ms: u64,
    ) -> Option<(String, String)> {
        let pane = *self.listed().get(index)?;
        let what = match (pane.state, &pane.message) {
            (ProgramState::Blocked, Some(message)) => message.clone(),
            (ProgramState::Blocked, None) => match pane.kind {
                Some(kind) => format!("waits for {}", kind.as_str()),
                None => "waits for you".to_owned(),
            },
            (ProgramState::Working, Some(message)) => message.clone(),
            (ProgramState::Idle, _) if pane.interrupted => "interrupted".to_owned(),
            (ProgramState::Idle, _) if pane.finished_ms.is_some() => "done".to_owned(),
            (state, _) => state.as_str().to_owned(),
        };
        let what = truncate(&sanitize_display_text(&what), MAX_MESSAGE);
        let folder = if show_folder {
            self.cwd(pane.pane_id).map(|cwd| shown_folder(cwd, path))
        } else {
            None
        };
        let mut parts = vec![format!("{} {}", symbol(pane), pane.agent.label())];
        if let Some(title) = &pane.title {
            parts.push(truncate(&sanitize_display_text(title), MAX_TITLE));
        }
        parts.extend(folder);
        parts.push(what);
        let label = parts.join("  ");
        let since = match pane.state {
            ProgramState::Working | ProgramState::Blocked => pane.since_ms,
            _ => pane.finished_ms.unwrap_or(pane.since_ms),
        };
        let ago = format_ago(now_ms.saturating_sub(since));
        Some((label, ago))
    }

    /// The pane at `index` of `listed`.
    pub fn pane_at(&self, index: usize) -> Option<&AgentPane> {
        self.listed().get(index).copied()
    }

    pub fn len(&self) -> usize {
        self.panes.len()
    }
}

/// The agent `pane` runs, as its status says, and how it is going (`previous`: as it was before,
/// to tell when it finished).
fn agent_pane(pane: &PaneInfo, previous: Option<&AgentPane>) -> Option<AgentPane> {
    let record = pane.program_status.iter().find(|record| record.is_root())?;
    let agent = record
        .app
        .as_deref()
        .and_then(AiAgent::from_status_app)
        .or(previous.map(|p| p.agent))?;
    let state = record.state.unwrap_or(ProgramState::Idle);
    let changed = previous.map_or(true, |p| p.state != state);
    let since_ms = match previous {
        Some(previous) if !changed => previous.since_ms,
        _ => record.updated_ms,
    };
    let was_busy = previous.map_or(false, |p| {
        matches!(p.state, ProgramState::Working | ProgramState::Blocked)
    });
    let (finished_ms, interrupted) = match state {
        ProgramState::Done | ProgramState::Error if changed => (Some(record.updated_ms), false),
        // (as it was when this was first known)
        ProgramState::Done | ProgramState::Error if previous.is_none() => {
            (Some(record.updated_ms), false)
        },
        // an agent that says when it is done went back to idle without it: interrupted
        ProgramState::Idle if was_busy => (Some(record.updated_ms), agent.reports_done()),
        _ => (
            previous.and_then(|p| p.finished_ms),
            previous.map_or(false, |p| p.interrupted && state == ProgramState::Idle),
        ),
    };
    Some(AgentPane {
        pane_id: pane.id,
        agent,
        state,
        kind: record.kind,
        message: record.msg.clone(),
        since_ms,
        finished_ms,
        interrupted,
        title: [record.title.as_deref(), Some(pane.title.as_str())]
            .into_iter()
            .flatten()
            .find_map(meaningful_title),
    })
}

/// `title` as the title of what an AI agent works on, without the spinner or sign it starts
/// with (eg. Claude Code's "✳ Fix the build"). None when it is only the name of a program or a
/// shell (eg. "claude", "pwsh.exe", "C:\\…\\agy.exe") or Zellij's name for a pane or tab.
pub fn meaningful_title(title: &str) -> Option<String> {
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

/// A sign of how it is going: blocked (it waits for you), working, done, interrupted, idle.
pub fn symbol(pane: &AgentPane) -> &'static str {
    match pane.state {
        ProgramState::Blocked => "●",
        ProgramState::Working => "◐",
        ProgramState::Error => "✗",
        ProgramState::Done => "✓",
        ProgramState::Idle if pane.interrupted => "■",
        ProgramState::Idle if pane.finished_ms.is_some() && !pane.agent.reports_done() => "✓",
        ProgramState::Idle => "○",
    }
}

/// A folder as the list shows it: its name, or its whole path (with `~` for the home folder, cut
/// short from the left).
pub fn shown_folder(path: &str, shown: AgentPanesPath) -> String {
    match shown {
        AgentPanesPath::Last => path
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(path)
            .to_owned(),
        AgentPanesPath::Full => {
            let path = home_as_tilde(path);
            let count = path.chars().count();
            if count <= MAX_FOLDER {
                path
            } else {
                let kept: String = path.chars().skip(count - (MAX_FOLDER - 1)).collect();
                format!("…{}", kept)
            }
        },
    }
}

/// A path with the home folder as `~` (`C:\Users\<name>`, `/home/<name>`, `/Users/<name>`).
fn home_as_tilde(path: &str) -> String {
    for prefix in ["C:\\Users\\", "c:\\Users\\", "/home/", "/Users/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let after = &rest[rest.find(['/', '\\']).unwrap_or(rest.len())..];
            return format!("~{}", after);
        }
    }
    path.to_owned()
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(width.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// How long `ms` is, in its largest unit: "12s", "5m", "3h", "2d".
fn format_ago(ms: u64) -> String {
    let seconds = ms / 1000;
    match seconds {
        0..=59 => format!("{}s", seconds),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn record(
        app: &str,
        state: ProgramState,
        msg: Option<&str>,
        updated_ms: u64,
    ) -> ProgramStatusRecord {
        ProgramStatusRecord {
            id: None,
            state: Some(state),
            kind: None,
            progress: None,
            app: Some(app.to_owned()),
            title: None,
            msg: msg.map(|m| m.to_owned()),
            updated_ms,
        }
    }

    fn manifest(panes: Vec<(u32, Vec<ProgramStatusRecord>)>) -> PaneManifest {
        let panes = panes
            .into_iter()
            .map(|(id, program_status)| PaneInfo {
                id,
                program_status,
                ..Default::default()
            })
            .collect();
        PaneManifest {
            panes: HashMap::from([(0, panes)]),
            ..Default::default()
        }
    }

    #[test]
    fn panes_are_listed_by_when_their_agent_finished() {
        let mut agents = AgentPanes::default();
        agents.update(&manifest(vec![
            (
                1,
                vec![record("claude-code", ProgramState::Working, None, 10)],
            ),
            (
                2,
                vec![record("antigravity", ProgramState::Working, None, 20)],
            ),
            (3, vec![record("opencode", ProgramState::Working, None, 30)]),
            // (not an agent)
            (
                4,
                vec![record("terraform", ProgramState::Working, None, 40)],
            ),
            (5, vec![]),
        ]));
        assert_eq!(agents.len(), 3);
        // claude finishes, then opencode (it goes back to idle), and agy waits for a permission
        assert!(agents.update(&manifest(vec![
            (
                1,
                vec![record("claude-code", ProgramState::Done, None, 100)]
            ),
            (
                2,
                vec![record(
                    "antigravity",
                    ProgramState::Blocked,
                    Some("Approve Bash: echo hello"),
                    150
                )]
            ),
            (3, vec![record("opencode", ProgramState::Idle, None, 200)]),
        ])));
        let order: Vec<u32> = agents.listed().iter().map(|p| p.pane_id).collect();
        assert_eq!(order, vec![3, 1, 2]);
        let (label, ago) = agents
            .item_text(0, false, AgentPanesPath::Last, 2_200)
            .unwrap();
        assert_eq!(label, "✓ OpenCode  done");
        assert_eq!(ago, "2s");
        let (label, _) = agents.item_text(2, false, AgentPanesPath::Last, 0).unwrap();
        assert_eq!(label, "● Antigravity  Approve Bash: echo hello");
    }

    #[test]
    fn a_pane_shows_its_agent_title_but_not_a_program_name() {
        let pane = |id: u32, title: &str| PaneInfo {
            id,
            title: title.to_owned(),
            program_status: vec![record(
                "claude-code",
                ProgramState::Done,
                None,
                10 * id as u64,
            )],
            ..Default::default()
        };
        let mut agents = AgentPanes::default();
        agents.update(&PaneManifest {
            panes: HashMap::from([(
                0,
                vec![
                    pane(1, "✳ Fix the build"),
                    pane(2, "pwsh.exe"),
                    pane(3, "C:\\Users\\me\\.local\\bin\\claude.exe"),
                    pane(4, "Pane #4"),
                ],
            )]),
            ..Default::default()
        });
        let titles: Vec<Option<String>> = (0..4)
            .map(|i| agents.pane_at(i).unwrap().title.clone())
            .collect();
        // (the one that finished last first)
        assert_eq!(
            titles,
            vec![None, None, None, Some("Fix the build".to_owned())]
        );
        let (label, _) = agents.item_text(3, false, AgentPanesPath::Last, 0).unwrap();
        assert_eq!(label, "✓ Claude  Fix the build  done");
    }

    #[test]
    fn going_back_to_idle_without_done_is_an_interruption_for_agents_that_say_done() {
        let mut agents = AgentPanes::default();
        agents.update(&manifest(vec![(
            1,
            vec![record("claude-code", ProgramState::Blocked, None, 10)],
        )]));
        agents.update(&manifest(vec![(
            1,
            vec![record("claude-code", ProgramState::Idle, None, 50)],
        )]));
        let pane = agents.pane_at(0).unwrap();
        assert!(pane.interrupted);
        assert_eq!(pane.finished_ms, Some(50));
        assert_eq!(symbol(pane), "■");
    }

    #[test]
    fn panes_are_grouped_by_folder_and_folders_are_shown_short_or_whole() {
        let mut agents = AgentPanes::default();
        agents.update(&manifest(vec![
            (
                1,
                vec![record("claude-code", ProgramState::Done, None, 300)],
            ),
            (
                2,
                vec![record("antigravity", ProgramState::Done, None, 200)],
            ),
            (
                3,
                vec![record("opencode", ProgramState::Working, None, 100)],
            ),
        ]));
        agents.set_cwd(1, "C:\\Users\\me\\src\\zellij".to_owned());
        agents.set_cwd(2, "/home/me/web".to_owned());
        agents.set_cwd(3, "C:\\Users\\me\\src\\zellij".to_owned());
        assert_eq!(
            agents.rows(true, AgentPanesPath::Last),
            vec![
                Row::Folder("zellij".to_owned()),
                Row::Pane(0),
                Row::Pane(2),
                Row::Folder("web".to_owned()),
                Row::Pane(1),
            ]
        );
        assert_eq!(
            agents.rows(false, AgentPanesPath::Last),
            vec![Row::Pane(0), Row::Pane(1), Row::Pane(2)]
        );
        assert_eq!(
            shown_folder("C:\\Users\\me\\src\\zellij", AgentPanesPath::Full),
            "~\\src\\zellij"
        );
        assert_eq!(
            shown_folder(
                "/home/me/a/very/long/path/to/some/project/folder",
                AgentPanesPath::Full
            ),
            "…ong/path/to/some/project/folder"
        );
        let (label, _) = agents.item_text(1, true, AgentPanesPath::Last, 0).unwrap();
        assert_eq!(label, "✓ Antigravity  web  done");
    }
}
