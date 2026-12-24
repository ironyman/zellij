//! Dock layouts: which pages are docked along which edge of the screen (see docs/DOCKS.md), and
//! whether each is shown or hidden there. Clicking a meter shows or hides its page's pane; a page
//! that isn't open yet opens where the layout puts it (docked, hidden or shown), or floating if
//! the layout doesn't place it. The Dock layouts page picks one (Minimal places nothing; Default docks Agent status on the left and Git changes on the right, both hidden, and shows the bottom bar, Minimal hides it).

use std::fs;

use zellij_tile::prelude::*;

use crate::pickers::Picker;

const LAYOUT_FILE: &str = "/cache/dock_layout";


/// A kind of pane that a meter shows or hides (and a layout can dock).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneKind {
    /// a page that lists things (eg. Agent status, Git changes)
    Page(Picker),
    /// the CPU and Memory pages (one pane shows either)
    Monitor,
    /// the Zellij Remote panel
    Bridge,
    /// the file manager (strider), not a page of this plugin
    Files,
}

impl PaneKind {
    pub fn title(self) -> &'static str {
        match self {
            PaneKind::Page(picker) => picker.title(),
            PaneKind::Monitor => "CPU",
            PaneKind::Bridge => "Zellij Remote",
            PaneKind::Files => "Files",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub kind: PaneKind,
    pub side: DockSide,
    /// shown, or docked there hidden (until its meter shows it)
    pub shown: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DockLayout {
    /// what is saved (see `LAYOUT_FILE`)
    pub id: &'static str,
    pub name: &'static str,
    pub placements: &'static [Placement],
    /// the settings it sets when it is applied (saved in the configuration file): what the
    /// layout list says, and the configuration line
    pub settings: &'static [(&'static str, &'static str)],
}

const BOTTOM_BAR_SHOWN: (&str, &str) = ("bottom bar with the keys", "bottom_bar_style \"default\"");
const BOTTOM_BAR_HIDDEN: (&str, &str) = ("no bottom bar", "bottom_bar_style \"hidden\"");

const AGENT_STATUS: PaneKind = PaneKind::Page(Picker::Status);
const GIT_CHANGES: PaneKind = PaneKind::Page(Picker::Changes);

pub const LAYOUTS: [DockLayout; 4] = [
    DockLayout {
        id: "default",
        name: "Default",
        placements: &[
            Placement {
                kind: AGENT_STATUS,
                side: DockSide::Left,
                shown: false,
            },
            Placement {
                kind: GIT_CHANGES,
                side: DockSide::Right,
                shown: false,
            },
        ],
        settings: &[BOTTOM_BAR_SHOWN],
    },
    DockLayout {
        id: "minimal",
        name: "Minimal",
        placements: &[],
        settings: &[BOTTOM_BAR_HIDDEN],
    },
    DockLayout {
        id: "agent_status_left",
        name: "Agent status on the left",
        placements: &[
            Placement {
                kind: AGENT_STATUS,
                side: DockSide::Left,
                shown: true,
            },
            Placement {
                kind: GIT_CHANGES,
                side: DockSide::Right,
                shown: false,
            },
        ],
        settings: &[],
    },
    DockLayout {
        id: "agent_status_bottom",
        name: "Agent status at the bottom",
        placements: &[
            Placement {
                kind: AGENT_STATUS,
                side: DockSide::Bottom,
                shown: true,
            },
            Placement {
                kind: PaneKind::Files,
                side: DockSide::Left,
                shown: false,
            },
            Placement {
                kind: GIT_CHANGES,
                side: DockSide::Right,
                shown: false,
            },
        ],
        settings: &[],
    },
];

impl DockLayout {
    pub fn by_id(id: &str) -> Option<DockLayout> {
        LAYOUTS.iter().copied().find(|layout| layout.id == id)
    }
    pub fn default_layout() -> DockLayout {
        LAYOUTS[0]
    }
    pub fn load() -> DockLayout {
        DockLayout::saved().unwrap_or_else(DockLayout::default_layout)
    }
    /// The dock layout that was picked, if one was (none on a fresh install, or after
    /// `zellij setup --reset-config`).
    pub fn saved() -> Option<DockLayout> {
        fs::read_to_string(LAYOUT_FILE)
            .ok()
            .and_then(|id| DockLayout::by_id(id.trim()))
    }
    pub fn save(&self) {
        if let Err(e) = fs::write(LAYOUT_FILE, self.id) {
            eprintln!("Failed to save {}: {}", LAYOUT_FILE, e);
        }
    }
    pub fn placement(&self, kind: PaneKind) -> Option<Placement> {
        self.placements.iter().copied().find(|p| p.kind == kind)
    }
    /// What it places where, and the settings it sets, eg. "Agent status: left · Git changes:
    /// right, hidden".
    pub fn description(&self) -> String {
        let mut parts: Vec<String> = self
            .placements
            .iter()
            .map(|p| {
                let hidden = if p.shown { "" } else { ", hidden" };
                format!("{}: {}{}", p.kind.title(), p.side, hidden)
            })
            .collect();
        if parts.is_empty() {
            parts.push("nothing docked".to_owned());
        }
        parts.extend(self.settings.iter().map(|(label, _)| label.to_string()));
        parts.join(" · ")
    }
    /// The configuration lines of its settings, if it has any.
    pub fn configuration(&self) -> Option<String> {
        if self.settings.is_empty() {
            return None;
        }
        let lines: Vec<&str> = self.settings.iter().map(|(_, line)| *line).collect();
        Some(lines.join("\n"))
    }
}

/// What showing or hiding a pane does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toggle {
    /// shows or hides the dock it is in
    Dock(DockSide),
    Hide(PaneId),
    /// shows it (and goes to it, in another tab)
    Show(PaneId),
    /// there is none: opens one
    Open,
}

/// Shows or hides `pane`, in the tab at `current_tab` (whose floating panes are shown or not).
pub fn toggle(
    pane: Option<(usize, &PaneInfo)>,
    current_tab: Option<usize>,
    floating_shown: bool,
) -> Toggle {
    let Some((tab, pane)) = pane else {
        return Toggle::Open;
    };
    let id = pane_id_of(pane);
    if let Some(side) = pane.dock {
        return Toggle::Dock(side);
    }
    if Some(tab) == current_tab && is_visible(pane, floating_shown) {
        Toggle::Hide(id)
    } else {
        Toggle::Show(id)
    }
}

/// Whether `pane` (in the current tab, whose floating panes are shown or not) can be seen.
fn is_visible(pane: &PaneInfo, floating_shown: bool) -> bool {
    !pane.is_suppressed && (!pane.is_floating || floating_shown)
}

pub fn pane_id_of(pane: &PaneInfo) -> PaneId {
    if pane.is_plugin {
        PaneId::Plugin(pane.id)
    } else {
        PaneId::Terminal(pane.id)
    }
}

/// Among `candidates` (tab position, pane), the one a meter shows or hides: a docked one first,
/// then one that can be seen in the current tab (whose floating panes are shown or not), then
/// any in the current tab, then any.
pub fn pick<'a>(
    candidates: Vec<(usize, &'a PaneInfo)>,
    current_tab: Option<usize>,
    floating_shown: bool,
) -> Option<(usize, &'a PaneInfo)> {
    let in_tab = |tab: &usize| Some(*tab) == current_tab;
    candidates
        .iter()
        .find(|(_, pane)| pane.dock.is_some())
        .or_else(|| {
            candidates
                .iter()
                .find(|(tab, pane)| in_tab(tab) && is_visible(pane, floating_shown))
        })
        .or_else(|| candidates.iter().find(|(tab, _)| in_tab(tab)))
        .or_else(|| candidates.first())
        .copied()
}

/// What applying `layout` does to a pane of a kind it places at `placement`, which is `pane`
/// (if there is one): docks it there, and shows or hides that dock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Apply {
    /// docks it along `side` (which shows that dock), then hides the dock if `hide`
    Dock {
        id: PaneId,
        side: DockSide,
        hide: bool,
    },
    /// already docked there: shows or hides the dock
    ToggleDock(DockSide),
    /// opens one, docked there (shown)
    Open(DockSide),
    Nothing,
}

pub fn apply(placement: Placement, pane: Option<&PaneInfo>) -> Apply {
    match pane {
        Some(pane) if pane.dock == Some(placement.side) => {
            let shown = !pane.is_suppressed;
            if shown != placement.shown {
                Apply::ToggleDock(placement.side)
            } else {
                Apply::Nothing
            }
        },
        Some(pane) => Apply::Dock {
            id: pane_id_of(pane),
            side: placement.side,
            hide: !placement.shown,
        },
        // (a hidden one is opened the first time its meter shows it)
        None if placement.shown => Apply::Open(placement.side),
        None => Apply::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: u32) -> PaneInfo {
        PaneInfo {
            id,
            is_plugin: true,
            ..Default::default()
        }
    }

    #[test]
    fn layouts_are_found_by_id_and_described() {
        assert_eq!(
            DockLayout::by_id("agent_status_left").unwrap().name,
            "Agent status on the left"
        );
        assert!(DockLayout::by_id("nope").is_none());
        assert_eq!(
            DockLayout::by_id("default").unwrap().description(),
            "Agent status: left, hidden · Git changes: right, hidden · bottom bar with the keys"
        );
        assert_eq!(
            DockLayout::by_id("minimal").unwrap().configuration().as_deref(),
            Some("bottom_bar_style \"hidden\"")
        );
        assert!(DockLayout::by_id("agent_status_left").unwrap().configuration().is_none());
        assert_eq!(
            DockLayout::by_id("agent_status_left")
                .unwrap()
                .description(),
            "Agent status: left · Git changes: right, hidden"
        );
    }

    #[test]
    fn a_docked_pane_toggles_its_dock_and_a_floating_one_hides_or_shows() {
        let mut docked = pane(1);
        docked.dock = Some(DockSide::Left);
        assert_eq!(
            toggle(Some((3, &docked)), Some(0), true),
            Toggle::Dock(DockSide::Left)
        );
        let mut floating = pane(2);
        floating.is_floating = true;
        assert_eq!(
            toggle(Some((0, &floating)), Some(0), true),
            Toggle::Hide(PaneId::Plugin(2))
        );
        // (the floating panes of the tab are hidden, or it is in another tab)
        assert_eq!(
            toggle(Some((0, &floating)), Some(0), false),
            Toggle::Show(PaneId::Plugin(2))
        );
        assert_eq!(
            toggle(Some((1, &floating)), Some(0), true),
            Toggle::Show(PaneId::Plugin(2))
        );
        floating.is_suppressed = true;
        assert_eq!(
            toggle(Some((0, &floating)), Some(0), true),
            Toggle::Show(PaneId::Plugin(2))
        );
        assert_eq!(toggle(None, Some(0), true), Toggle::Open);
    }

    #[test]
    fn a_docked_pane_is_picked_before_one_in_the_current_tab() {
        let (a, b, mut c) = (pane(1), pane(2), pane(3));
        assert_eq!(pick(vec![(1, &a), (0, &b)], Some(0), true).unwrap().1.id, 2);
        c.dock = Some(DockSide::Right);
        assert_eq!(
            pick(vec![(1, &a), (0, &b), (2, &c)], Some(0), true).unwrap().1.id,
            3
        );
        assert!(pick(vec![], Some(0), true).is_none());
        // (of two in this tab, the one that can be seen is hidden first)
        let mut hidden = pane(4);
        hidden.is_suppressed = true;
        assert_eq!(pick(vec![(0, &hidden), (0, &b)], Some(0), true).unwrap().1.id, 2);
        assert_eq!(pick(vec![(0, &hidden)], Some(0), true).unwrap().1.id, 4);
    }

    #[test]
    fn applying_a_layout_docks_shows_and_hides() {
        let left_shown = Placement {
            kind: AGENT_STATUS,
            side: DockSide::Left,
            shown: true,
        };
        let right_hidden = Placement {
            kind: GIT_CHANGES,
            side: DockSide::Right,
            shown: false,
        };
        assert_eq!(apply(left_shown, None), Apply::Open(DockSide::Left));
        assert_eq!(apply(right_hidden, None), Apply::Nothing);
        let floating = pane(4);
        assert_eq!(
            apply(right_hidden, Some(&floating)),
            Apply::Dock {
                id: PaneId::Plugin(4),
                side: DockSide::Right,
                hide: true
            }
        );
        let mut docked = pane(5);
        docked.dock = Some(DockSide::Left);
        assert_eq!(apply(left_shown, Some(&docked)), Apply::Nothing);
        docked.is_suppressed = true;
        assert_eq!(
            apply(left_shown, Some(&docked)),
            Apply::ToggleDock(DockSide::Left)
        );
    }
}
