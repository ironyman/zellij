//! Docks (see `docs/DOCKS.md`): panes docked along the left, right or bottom edge of the screen,
//! shown in every tab.
//!
//! A docked pane is a tiled pane at the edge of a tab (see `panes/tiled_panes/docks.rs`). It is
//! in the tab the clients last switched to (as sticky panes are), and every other tab has a
//! `DockPlaceholderPane` of the same size in its place, so their panes keep their size. When the
//! clients switch tabs, the docked panes swap places with the placeholders of the new tab.
//!
//! A hidden dock's panes are suppressed panes (they go on running, and their output on
//! reaching them) until the dock is shown again.

use super::Screen;
use crate::handoff::Dock;
use crate::panes::PaneId;
use crate::panes::{is_dock_placeholder_id, DockPlaceholderPane, FIRST_DOCK_PLACEHOLDER_ID};
use crate::tab::{Pane, PaneLocation, Tab};
use crate::ClientId;
use std::collections::{BTreeMap, HashMap};
use zellij_utils::data::DockSide;
use zellij_utils::errors::prelude::*;
use zellij_utils::pane_size::PaneGeom;

/// How much a dock grows or shrinks with each resize: columns of a left or right dock, rows of
/// a bottom dock.
const DOCK_RESIZE_STEP_COLS: usize = 4;
const DOCK_RESIZE_STEP_ROWS: usize = 2;

#[derive(Default)]
pub(crate) struct Docks {
    /// The id of the placeholder of each docked pane (shown or hidden), the same in every tab.
    placeholder_ids: HashMap<PaneId, PaneId>,
    next_placeholder_id: Option<u32>,
    /// The size each dock last had: columns of a left or right dock, rows of a bottom dock.
    sizes: HashMap<DockSide, usize>,
    /// The hidden docks: their panes, in order along the dock.
    hidden: BTreeMap<DockSide, Vec<PaneId>>,
}

impl Docks {
    fn placeholder_id_for(&mut self, pane_id: PaneId) -> PaneId {
        if let Some(placeholder_id) = self.placeholder_ids.get(&pane_id) {
            return *placeholder_id;
        }
        let id = self
            .next_placeholder_id
            .unwrap_or(FIRST_DOCK_PLACEHOLDER_ID);
        self.next_placeholder_id = Some(id - 1);
        let placeholder_id = PaneId::Plugin(id);
        self.placeholder_ids.insert(pane_id, placeholder_id);
        placeholder_id
    }
    pub fn is_empty(&self) -> bool {
        self.placeholder_ids.is_empty()
    }
}

fn new_placeholder(placeholder_id: PaneId, side: DockSide) -> Box<dyn Pane> {
    Box::new(DockPlaceholderPane::new(
        placeholder_id,
        side,
        PaneGeom::default(),
    ))
}

/// The panes docked in `tab` (not the placeholders), with their side.
fn docked_panes_in(tab: &Tab) -> Vec<(PaneId, DockSide)> {
    tab.docked_panes()
        .into_iter()
        .filter(|(pane_id, _)| !is_dock_placeholder_id(pane_id))
        .collect()
}

impl Screen {
    /// `client_id`, or a connected client if it has no tab (eg. a CLI client running an action)
    fn dock_client_id(&self, client_id: ClientId) -> ClientId {
        if self.get_active_tab(client_id).is_ok() {
            client_id
        } else {
            self.get_first_client_id().unwrap_or(client_id)
        }
    }
    /// The tab the docked panes are in (the other tabs have their placeholders).
    fn dock_tab_id(&self) -> Option<usize> {
        self.tabs
            .values()
            .find(|tab| !docked_panes_in(tab).is_empty())
            .map(|tab| tab.id)
    }
    /// The tab the docks go to: the one the clients last switched to.
    fn dock_target_tab_id(&self) -> Option<usize> {
        self.sticky_panes_tab
            .filter(|tab_id| {
                self.tabs
                    .get(tab_id)
                    .map(|tab| !tab.is_pending())
                    .unwrap_or(false)
            })
            .or_else(|| self.dock_tab_id())
    }
    /// The size a new dock along `side` gets, for `pane` in `tab`.
    fn new_dock_size(&self, side: DockSide, pane: &Box<dyn Pane>, tab: &Tab) -> usize {
        if let Some(size) = self.docks.sizes.get(&side) {
            return *size;
        }
        // as big as the pane was (eg. a floating pane sized to be docked), up to a third of the
        // tab
        let room = tab.room_for_dock(side);
        let pane_size = if side.is_vertical() {
            pane.cols()
        } else {
            pane.rows()
        };
        pane_size.min(room / 3).max(1)
    }
    /// Docks a pane (`pane_id`, or the client's focused pane) along `side`.
    pub(crate) fn dock_pane(
        &mut self,
        side: DockSide,
        pane_id: Option<PaneId>,
        client_id: ClientId,
    ) -> Result<()> {
        let client_id = self.dock_client_id(client_id);
        let Some(pane_id) = pane_id.or_else(|| {
            self.get_active_tab(client_id)
                .ok()
                .and_then(|tab| tab.get_active_pane_id(client_id))
        }) else {
            return Ok(());
        };
        if is_dock_placeholder_id(&pane_id) {
            return Ok(());
        }
        let Some(tab_id) = self.tab_id_containing_pane(pane_id) else {
            log::error!("Failed to dock {:?}: no such pane", pane_id);
            return Ok(());
        };
        let already_docked = self
            .tabs
            .get(&tab_id)
            .and_then(|tab| {
                docked_panes_in(tab)
                    .into_iter()
                    .find(|(id, _)| *id == pane_id)
            })
            .map(|(_, side)| side);
        match already_docked {
            Some(docked_side) if docked_side == side => return Ok(()),
            // (moving it to another dock)
            Some(_) => self.undock_pane_to(pane_id, false, client_id)?,
            None => {},
        }
        if self.docks.hidden.contains_key(&side) {
            self.toggle_dock(side)?;
        }
        // the docks are all in one tab: this one
        self.move_docks_to_tab(tab_id);
        let Some(tab) = self.tabs.get_mut(&tab_id) else {
            return Ok(());
        };
        let is_last_tiled_pane = matches!(tab.pane_location(&pane_id), PaneLocation::Tiled)
            && tab
                .get_tiled_panes()
                .filter(|(_, pane)| pane.selectable() && pane.docked().is_none())
                .count()
                <= 1;
        if is_last_tiled_pane {
            log::error!("Not docking {:?}: it is the tab's only pane", pane_id);
            return Ok(());
        }
        let Some(pane) = tab.extract_pane(pane_id, true) else {
            return Ok(());
        };
        let size = self.new_dock_size(side, &pane, self.tabs.get(&tab_id).unwrap());
        let tab = self.tabs.get_mut(&tab_id).unwrap();
        if let Err(pane) = tab.add_to_dock(side, size, pane) {
            log::error!("No room to dock {:?} along the {} edge", pane_id, side);
            tab.add_floating_pane(pane, pane_id, None, true, Some(client_id))
                .non_fatal();
            return Ok(());
        }
        let _ = tab.focus_pane_with_id(pane_id, false, false, client_id);
        if let Some(size) = tab.dock_size(side) {
            self.docks.sizes.insert(side, size);
        }
        let placeholder_id = self.docks.placeholder_id_for(pane_id);
        self.add_placeholders_to_other_tabs(tab_id, &[(placeholder_id, side)]);
        self.log_and_report_session_state()?;
        self.render(None)
    }
    /// Docks a pane along `side` at `index` among the panes docked there (eg. dragged next to
    /// one of them).
    pub(crate) fn dock_pane_at(
        &mut self,
        side: DockSide,
        pane_id: PaneId,
        index: usize,
        client_id: ClientId,
    ) -> Result<()> {
        self.dock_pane(side, Some(pane_id), client_id)?;
        self.move_in_dock(pane_id, index)
    }
    /// Moves a docked pane to `index` along its dock (its placeholders too, in the other tabs).
    pub(crate) fn move_in_dock(&mut self, pane_id: PaneId, index: usize) -> Result<()> {
        let (Some(tab_id), Some(side)) = (self.dock_tab_id(), self.docked_side(pane_id)) else {
            return Ok(());
        };
        let Some(mut ids) = self.tabs.get(&tab_id).map(|tab| tab.dock_pane_ids(side)) else {
            return Ok(());
        };
        let Some(at) = ids.iter().position(|id| *id == pane_id) else {
            return Ok(());
        };
        let index = index.min(ids.len() - 1);
        if at == index {
            return Ok(());
        }
        ids.remove(at);
        ids.insert(index, pane_id);
        let placeholders: Vec<PaneId> = ids
            .iter()
            .filter_map(|id| self.docks.placeholder_ids.get(id).copied())
            .collect();
        for tab in self.tabs.values_mut() {
            if tab.id == tab_id {
                tab.set_dock_order(side, &ids);
            } else if !tab.is_pending() {
                tab.set_dock_order(side, &placeholders);
            }
        }
        self.render(None)
    }
    /// Adds the placeholders to every tab but `tab_id` (to the ones whose layout is applied).
    fn add_placeholders_to_other_tabs(
        &mut self,
        tab_id: usize,
        placeholders: &[(PaneId, DockSide)],
    ) {
        let size_of = |side: &DockSide| self.docks.sizes.get(side).copied().unwrap_or(1);
        let placeholders: Vec<(PaneId, DockSide, usize)> = placeholders
            .iter()
            .map(|(id, side)| (*id, *side, size_of(side)))
            .collect();
        for tab in self.tabs.values_mut() {
            if tab.id == tab_id || tab.is_pending() {
                continue;
            }
            for (placeholder_id, side, size) in &placeholders {
                if tab.has_pane_with_pid(placeholder_id) {
                    continue;
                }
                let size = tab.dock_size(*side).unwrap_or(*size);
                if tab
                    .add_to_dock(*side, size, new_placeholder(*placeholder_id, *side))
                    .is_err()
                {
                    log::error!("No room in tab {} for the {} dock", tab.id, side);
                }
            }
        }
        // (in the order of the docked panes they stand for)
        let mut sides: Vec<DockSide> = placeholders.iter().map(|(_, side, _)| *side).collect();
        sides.dedup();
        for side in sides {
            let Some(ids) = self.tabs.get(&tab_id).map(|tab| tab.dock_pane_ids(side)) else {
                continue;
            };
            let order: Vec<PaneId> = ids
                .iter()
                .filter_map(|id| self.docks.placeholder_ids.get(id).copied())
                .collect();
            for tab in self.tabs.values_mut() {
                if tab.id != tab_id && !tab.is_pending() {
                    tab.set_dock_order(side, &order);
                }
            }
        }
    }
    /// Undocks a docked pane (`pane_id`, or the client's focused pane): it floats again.
    pub(crate) fn undock_pane(
        &mut self,
        pane_id: Option<PaneId>,
        client_id: ClientId,
    ) -> Result<()> {
        let client_id = self.dock_client_id(client_id);
        let Some(pane_id) = pane_id.or_else(|| {
            self.get_active_tab(client_id)
                .ok()
                .and_then(|tab| tab.get_active_pane_id(client_id))
        }) else {
            return Ok(());
        };
        self.undock_pane_to(pane_id, true, client_id)?;
        self.log_and_report_session_state()?;
        self.render(None)
    }
    /// Undocks a docked pane dragged away from its dock with the mouse: it floats with the middle
    /// of its title under the pointer, at `column` and `line`.
    pub(crate) fn undock_pane_at(
        &mut self,
        pane_id: PaneId,
        column: usize,
        line: usize,
        client_id: ClientId,
    ) -> Result<()> {
        let client_id = self.dock_client_id(client_id);
        let Some(tab_id) = self.dock_tab_id() else {
            return Ok(());
        };
        self.undock_pane_to(pane_id, true, client_id)?;
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.place_floating_pane_under_pointer(&pane_id, column, line)
                .non_fatal();
        }
        self.log_and_report_session_state()?;
        self.render(None)
    }
    /// Takes a docked pane out of its dock (and its placeholders out of the other tabs): floating
    /// it if `float` (else it is left out of the tab, eg. to be docked elsewhere: see
    /// `dock_pane`, which gets it with `extract_pane`).
    fn undock_pane_to(&mut self, pane_id: PaneId, float: bool, client_id: ClientId) -> Result<()> {
        let Some(tab_id) = self.dock_tab_id() else {
            return Ok(());
        };
        let is_docked = self
            .tabs
            .get(&tab_id)
            .map(|tab| docked_panes_in(tab).iter().any(|(id, _)| *id == pane_id))
            .unwrap_or(false);
        if !is_docked {
            return Ok(());
        }
        if let Some(placeholder_id) = self.docks.placeholder_ids.remove(&pane_id) {
            self.remove_placeholders(placeholder_id);
        }
        let Some(tab) = self.tabs.get_mut(&tab_id) else {
            return Ok(());
        };
        let Some(pane) = tab.take_from_dock(pane_id) else {
            return Ok(());
        };
        if float {
            tab.add_floating_pane(pane, pane_id, None, true, Some(client_id))?;
            // (the floating layer may be hidden, eg. when the pane was docked from it)
            tab.show_floating_panes();
        } else {
            // (for dock_pane to take it from here)
            tab.add_floating_pane(pane, pane_id, None, false, None)?;
        }
        Ok(())
    }
    fn remove_placeholders(&mut self, placeholder_id: PaneId) {
        for tab in self.tabs.values_mut() {
            if tab.has_pane_with_pid(&placeholder_id) {
                let _ = tab.take_from_dock(placeholder_id);
            }
        }
    }
    /// Shows or hides the dock along `side`.
    pub(crate) fn toggle_dock(&mut self, side: DockSide) -> Result<()> {
        if let Some(pane_ids) = self.docks.hidden.remove(&side) {
            self.show_dock(side, pane_ids);
        } else {
            self.hide_dock(side);
        }
        self.log_and_report_session_state()?;
        self.render(None)
    }
    /// Shows the docks that are hidden, for `hide_docks` to hide again.
    pub(crate) fn show_hidden_docks(&mut self) -> Vec<DockSide> {
        let hidden = std::mem::take(&mut self.docks.hidden);
        let sides = hidden.keys().copied().collect();
        for (side, pane_ids) in hidden {
            self.show_dock(side, pane_ids);
        }
        sides
    }
    pub(crate) fn hide_docks(&mut self, sides: &[DockSide]) {
        for side in sides {
            self.hide_dock(*side);
        }
    }
    /// The docks, all shown, for another server (see `handoff`): `hidden` are the ones to hide.
    pub(crate) fn docks_to_hand_off(&self, hidden: &[DockSide]) -> Vec<Dock> {
        let Some(tab) = self.dock_tab_id().and_then(|tab_id| self.tabs.get(&tab_id)) else {
            return vec![];
        };
        DockSide::ALL
            .iter()
            .filter_map(|side| {
                let splits = tab
                    .dock_pane_ids(*side)
                    .iter()
                    .skip(1)
                    .filter_map(|pane_id| tab.get_pane_with_id(*pane_id))
                    .map(|pane| {
                        if side.is_vertical() {
                            pane.y()
                        } else {
                            pane.x()
                        }
                    })
                    .collect();
                Some(Dock {
                    side: *side,
                    size: tab.dock_size(*side)?,
                    splits,
                    hidden: hidden.contains(side),
                })
            })
            .collect()
    }
    pub(crate) fn restore_docks(&mut self, docks: &[Dock]) {
        for dock in docks {
            self.resize_dock(dock.side, dock.size);
        }
        // (once every dock has its size: one takes from the length of another)
        for dock in docks {
            for (boundary, at) in dock.splits.iter().enumerate() {
                self.resize_dock_split(dock.side, boundary, *at);
            }
        }
        for dock in docks.iter().filter(|dock| dock.hidden) {
            self.hide_dock(dock.side);
        }
    }
    fn hide_dock(&mut self, side: DockSide) {
        let Some(tab_id) = self.dock_tab_id().or_else(|| self.dock_target_tab_id()) else {
            return;
        };
        let pane_ids: Vec<PaneId> = self
            .tabs
            .get(&tab_id)
            .map(|tab| {
                tab.dock_pane_ids(side)
                    .into_iter()
                    .filter(|id| !is_dock_placeholder_id(id))
                    .collect()
            })
            .unwrap_or_default();
        if pane_ids.is_empty() {
            return;
        }
        for pane_id in &pane_ids {
            if let Some(placeholder_id) = self.docks.placeholder_ids.get(pane_id).copied() {
                self.remove_placeholders(placeholder_id);
            }
        }
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            for pane_id in &pane_ids {
                if let Some(pane) = tab.take_from_dock(*pane_id) {
                    tab.park_hidden_dock_pane(pane, side);
                }
            }
        }
        self.docks.hidden.insert(side, pane_ids);
    }
    fn show_dock(&mut self, side: DockSide, pane_ids: Vec<PaneId>) {
        let Some(target_tab_id) = self
            .dock_target_tab_id()
            .or_else(|| self.tabs.keys().next().copied())
        else {
            return;
        };
        self.move_docks_to_tab(target_tab_id);
        let size = self.docks.sizes.get(&side).copied().unwrap_or(1);
        let mut placeholders = vec![];
        for pane_id in pane_ids {
            let Some(tab_id) = self.tab_id_containing_pane(pane_id) else {
                // (it was closed while the dock was hidden)
                self.docks.placeholder_ids.remove(&pane_id);
                continue;
            };
            let Some(pane) = self
                .tabs
                .get_mut(&tab_id)
                .and_then(|tab| tab.take_parked_dock_pane(pane_id))
            else {
                // (it is no longer hidden: something showed it)
                self.docks.placeholder_ids.remove(&pane_id);
                continue;
            };
            let Some(tab) = self.tabs.get_mut(&target_tab_id) else {
                return;
            };
            match tab.add_to_dock(side, size, pane) {
                Ok(()) => placeholders.push((self.docks.placeholder_id_for(pane_id), side)),
                Err(pane) => {
                    log::error!("No room to show the {} dock", side);
                    self.docks.placeholder_ids.remove(&pane_id);
                    tab.add_floating_pane(pane, pane_id, None, false, None)
                        .non_fatal();
                },
            }
        }
        if let Some(size) = self
            .tabs
            .get(&target_tab_id)
            .and_then(|tab| tab.dock_size(side))
        {
            self.docks.sizes.insert(side, size);
        }
        self.add_placeholders_to_other_tabs(target_tab_id, &placeholders);
    }
    /// Moves the docked panes to `target_tab_id`, where they swap places with their placeholders.
    pub(crate) fn move_docks_to_tab(&mut self, target_tab_id: usize) {
        let Some(source_tab_id) = self.dock_tab_id() else {
            return;
        };
        if source_tab_id == target_tab_id
            || self
                .tabs
                .get(&target_tab_id)
                .map(|tab| tab.is_pending())
                .unwrap_or(true)
        {
            return;
        }
        // (in their order along each dock, for a tab that has no placeholders yet to get them so)
        let docked: Vec<(PaneId, DockSide)> = self
            .tabs
            .get(&source_tab_id)
            .map(|tab| {
                let docked = docked_panes_in(tab);
                DockSide::ALL
                    .iter()
                    .flat_map(|side| {
                        tab.dock_pane_ids(*side)
                            .into_iter()
                            .filter(|id| docked.contains(&(*id, *side)))
                            .map(move |id| (id, *side))
                    })
                    .collect()
            })
            .unwrap_or_default();
        for (pane_id, side) in docked {
            let placeholder_id = self.docks.placeholder_id_for(pane_id);
            let target_has_placeholder = self
                .tabs
                .get(&target_tab_id)
                .map(|tab| tab.has_pane_with_pid(&placeholder_id))
                .unwrap_or(false);
            if !target_has_placeholder {
                let size = self.docks.sizes.get(&side).copied().unwrap_or(1);
                let added = self
                    .tabs
                    .get_mut(&target_tab_id)
                    .map(|tab| {
                        let size = tab.dock_size(side).unwrap_or(size);
                        tab.add_to_dock(side, size, new_placeholder(placeholder_id, side))
                            .is_ok()
                    })
                    .unwrap_or(false);
                if !added {
                    log::error!("No room in tab {} for the {} dock", target_tab_id, side);
                    continue;
                }
            }
            let Some(pane) = self.tabs.get_mut(&source_tab_id).and_then(|tab| {
                tab.swap_docked_pane(pane_id, new_placeholder(placeholder_id, side))
                    .ok()
            }) else {
                continue;
            };
            if let Some(tab) = self.tabs.get_mut(&target_tab_id) {
                if let Err(pane) = tab.swap_docked_pane(placeholder_id, pane) {
                    // (back where it was)
                    if let Some(source) = self.tabs.get_mut(&source_tab_id) {
                        let _ = source.swap_docked_pane(placeholder_id, pane);
                    }
                }
            }
        }
        if let Some(tab) = self.tabs.get_mut(&target_tab_id) {
            tab.set_force_render();
        }
    }
    /// Keeps the docks the same in every tab: called before each render. Moves them to the tab
    /// the clients switched to, gives new tabs their placeholders, and drops the placeholders
    /// of docked panes that are gone (closed, or undocked some other way).
    pub(crate) fn sync_docks(&mut self) {
        if self.docks.is_empty() {
            return;
        }
        if let Some(target_tab_id) = self.dock_target_tab_id() {
            self.move_docks_to_tab(target_tab_id);
        }
        let dock_tab_id = self.dock_tab_id();
        let docked: Vec<(PaneId, DockSide)> = dock_tab_id
            .and_then(|tab_id| self.tabs.get(&tab_id))
            .map(docked_panes_in)
            .unwrap_or_default();
        let hidden: Vec<PaneId> = self.docks.hidden.values().flatten().copied().collect();
        let gone: Vec<(PaneId, PaneId)> = self
            .docks
            .placeholder_ids
            .iter()
            .filter(|(pane_id, _)| {
                !docked.iter().any(|(id, _)| id == *pane_id) && !hidden.contains(pane_id)
            })
            .map(|(pane_id, placeholder_id)| (*pane_id, *placeholder_id))
            .collect();
        for (pane_id, placeholder_id) in gone {
            self.docks.placeholder_ids.remove(&pane_id);
            self.remove_placeholders(placeholder_id);
        }
        let mut hidden_and_gone = false;
        for pane_ids in self.docks.hidden.values_mut() {
            let before = pane_ids.len();
            let tabs = &self.tabs;
            pane_ids.retain(|pane_id| tabs.values().any(|tab| tab.has_pane_with_pid(pane_id)));
            hidden_and_gone |= pane_ids.len() != before;
        }
        if hidden_and_gone {
            self.docks.hidden.retain(|_, pane_ids| !pane_ids.is_empty());
        }
        if let Some(dock_tab_id) = dock_tab_id {
            let placeholders: Vec<(PaneId, DockSide)> = docked
                .iter()
                .filter_map(|(pane_id, side)| {
                    self.docks
                        .placeholder_ids
                        .get(pane_id)
                        .map(|placeholder_id| (*placeholder_id, *side))
                })
                .collect();
            let missing = self.tabs.values().any(|tab| {
                tab.id != dock_tab_id
                    && !tab.is_pending()
                    && placeholders
                        .iter()
                        .any(|(placeholder_id, _)| !tab.has_pane_with_pid(placeholder_id))
            });
            if missing {
                self.add_placeholders_to_other_tabs(dock_tab_id, &placeholders);
            }
        }
    }
    /// Grows or shrinks the dock the client's focused pane is docked in (in every tab): false if
    /// that pane is not docked.
    pub(crate) fn resize_focused_dock(&mut self, client_id: ClientId, grow: bool) -> bool {
        let Some(side) = self.get_active_tab(client_id).ok().and_then(|tab| {
            let pane_id = tab.get_active_pane_id(client_id)?;
            docked_panes_in(tab)
                .into_iter()
                .find(|(id, _)| *id == pane_id)
                .map(|(_, side)| side)
        }) else {
            return false;
        };
        let Some(size) = self
            .get_active_tab(client_id)
            .ok()
            .and_then(|tab| tab.dock_size(side))
        else {
            return false;
        };
        let step = if side.is_vertical() {
            DOCK_RESIZE_STEP_COLS
        } else {
            DOCK_RESIZE_STEP_ROWS
        };
        let new_size = if grow {
            size + step
        } else {
            size.saturating_sub(step)
        };
        self.resize_dock(side, new_size);
        true
    }
    /// Gives the dock along `side` a new size in every tab.
    /// Moves the border between two panes docked along `side`, in every tab (their placeholders
    /// in the others).
    pub(crate) fn resize_dock_split(&mut self, side: DockSide, boundary: usize, at: usize) {
        for tab in self.tabs.values_mut() {
            if tab.dock_size(side).is_some() {
                tab.resize_dock_split(side, boundary, at);
            }
        }
    }
    pub(crate) fn resize_dock(&mut self, side: DockSide, size: usize) {
        let Some(tab_id) = self.dock_tab_id() else {
            return;
        };
        let resized = self
            .tabs
            .get_mut(&tab_id)
            .map(|tab| tab.resize_dock(side, size))
            .unwrap_or(false);
        if !resized {
            return;
        }
        let Some(size) = self.tabs.get(&tab_id).and_then(|tab| tab.dock_size(side)) else {
            return;
        };
        self.docks.sizes.insert(side, size);
        for tab in self.tabs.values_mut() {
            if tab.id != tab_id && tab.dock_size(side).is_some() {
                tab.resize_dock(side, size);
            }
        }
    }
    /// Before closing `tab_id`: the docked panes go on to another tab rather than closing with it.
    pub(crate) fn move_docks_out_of_closing_tab(&mut self, tab_id: usize) {
        if self.dock_tab_id() != Some(tab_id) {
            return;
        }
        let other_tab_id = self
            .sticky_panes_tab
            .filter(|id| *id != tab_id && self.tabs.contains_key(id))
            .or_else(|| self.tabs.keys().copied().find(|id| *id != tab_id));
        if let Some(other_tab_id) = other_tab_id {
            self.move_docks_to_tab(other_tab_id);
        }
    }
    /// Whether the dock along `side` has panes and is shown.
    pub(crate) fn dock_is_shown(&self, side: DockSide) -> bool {
        !self.docks.hidden.contains_key(&side)
            && self
                .dock_tab_id()
                .and_then(|tab_id| self.tabs.get(&tab_id))
                .map_or(false, |tab| {
                    docked_panes_in(tab).iter().any(|(_, s)| *s == side)
                })
    }
    /// The side `pane_id` is docked along, if it is docked (not hidden).
    pub(crate) fn docked_side(&self, pane_id: PaneId) -> Option<DockSide> {
        let tab_id = self.dock_tab_id()?;
        docked_panes_in(self.tabs.get(&tab_id)?)
            .into_iter()
            .find(|(id, _)| *id == pane_id)
            .map(|(_, side)| side)
    }
}
