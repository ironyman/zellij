//! Docks in a tab (see `docs/DOCKS.md` and `panes/tiled_panes/docks.rs`): the tab's side of
//! docking. Which panes are docked, and keeping every tab's docks the same, is the screen's.

use super::{LayoutApplier, Pane, Tab};
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::resize_pty;
use zellij_utils::data::DockSide;
use zellij_utils::errors::prelude::*;

impl Tab {
    /// After the docks changed: offsets the viewport from them again, and lets the layout solver
    /// settle the panes (telling the programs in them their new size).
    pub(crate) fn after_dock_change(&mut self) {
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            &mut self.tiled_panes,
            self.pane_frame_style,
        );
        let display_area = *self.display_area.borrow();
        self.tiled_panes.resize(display_area);
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            &mut self.tiled_panes,
            self.pane_frame_style,
        );
        self.sync_floating_dock_insets();
        self.set_should_clear_display_before_rendering();
        self.set_force_render();
    }
    /// Tells the floating panes where the docks are: they can be over them too (eg. a menu of
    /// the bar opened over a dock).
    pub(crate) fn sync_floating_dock_insets(&mut self) {
        let viewport = *self.viewport.borrow();
        let inset = |side: DockSide| self.tiled_panes.dock_size(side).unwrap_or(0);
        let insets = (
            if self.tiled_panes.dock_rect(DockSide::Left).map_or(false, |r| r.x < viewport.x) {
                inset(DockSide::Left)
            } else {
                0
            },
            if self
                .tiled_panes
                .dock_rect(DockSide::Right)
                .map_or(false, |r| r.x >= viewport.x + viewport.cols)
            {
                inset(DockSide::Right)
            } else {
                0
            },
            if self
                .tiled_panes
                .dock_rect(DockSide::Bottom)
                .map_or(false, |r| r.y >= viewport.y + viewport.rows)
            {
                inset(DockSide::Bottom)
            } else {
                0
            },
        );
        self.floating_panes.set_dock_insets(insets);
    }
    /// Runs `change` (a change to the docks) with fullscreen and collapsed panes undone, which
    /// come back after it over the new geometry (as `resize_whole_tab` does).
    fn change_docks<T>(&mut self, change: impl FnOnce(&mut Self) -> T) -> T {
        let collapsed_panes = self.tiled_panes.take_collapsed_panes();
        let fullscreen_pane = self.tiled_panes.fullscreen_pane_id();
        let fullscreen_covered_ui = self.tiled_panes.fullscreen_covers_ui();
        if fullscreen_pane.is_some() {
            self.tiled_panes.unset_fullscreen();
        }
        // (the panes give the collapsed ones back their space only through the solver)
        let display_area = *self.display_area.borrow();
        self.tiled_panes.resize(display_area);
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            &mut self.tiled_panes,
            self.pane_frame_style,
        );
        let result = change(self);
        self.tiled_panes.restore_collapsed_panes(collapsed_panes);
        self.after_dock_change();
        if let Some(pane_id) = fullscreen_pane {
            if self.tiled_panes.panes_contain(&pane_id) {
                if fullscreen_covered_ui {
                    self.tiled_panes.toggle_pane_no_ui_fullscreen(pane_id);
                } else {
                    self.tiled_panes.toggle_pane_fullscreen(pane_id);
                }
            }
        }
        result
    }
    /// Docks `pane` along `side` in this tab (carving a dock of `size` if there is none): the
    /// pane is given back if there is no room for it.
    pub(crate) fn add_to_dock(
        &mut self,
        side: DockSide,
        size: usize,
        pane: Box<dyn Pane>,
    ) -> Result<(), Box<dyn Pane>> {
        self.change_docks(|tab| tab.tiled_panes.add_to_dock(side, size, pane))
    }
    /// Takes a docked pane (or placeholder) out of this tab's dock.
    pub(crate) fn take_from_dock(&mut self, pane_id: PaneId) -> Option<Box<dyn Pane>> {
        if !self.tiled_panes.panes_contain(&pane_id) {
            return None;
        }
        self.change_docks(|tab| tab.tiled_panes.take_from_dock(pane_id))
    }
    /// Puts the panes (or placeholders) docked along `side` in the order of `ids`.
    pub(crate) fn set_dock_order(&mut self, side: DockSide, ids: &[PaneId]) {
        if self.tiled_panes.dock_pane_ids(side).len() < 2 {
            return;
        }
        let ids = ids.to_vec();
        self.change_docks(|tab| tab.tiled_panes.set_dock_order(side, &ids));
    }
    /// Moves the border between two panes docked along `side` (see
    /// `TiledPanes::resize_dock_split`).
    pub(crate) fn resize_dock_split(&mut self, side: DockSide, boundary: usize, at: usize) {
        self.change_docks(|tab| tab.tiled_panes.resize_dock_split(side, boundary, at));
    }
    pub(crate) fn resize_dock(&mut self, side: DockSide, size: usize) -> bool {
        let (resized, homeless) = self.change_docks(|tab| tab.tiled_panes.resize_dock(side, size));
        self.float_homeless_dock_panes(homeless);
        resized
    }
    /// Floats the docked panes there was no room left to put back (and drops placeholders).
    fn float_homeless_dock_panes(&mut self, homeless: Vec<Box<dyn Pane>>) {
        for pane in homeless {
            if pane.is_dock_placeholder() {
                continue;
            }
            let pane_id = pane.pid();
            log::error!("No room left to dock {:?}, floating it", pane_id);
            if let Err(e) = self.add_floating_pane(pane, pane_id, None, false, None) {
                log::error!("Failed to float {:?}: {:?}", pane_id, e);
            }
        }
    }
    /// Puts `with_pane` in the place of the docked `pane_id` (a docked pane and its placeholder
    /// swapping places as it moves between tabs): the pane that was there.
    pub(crate) fn swap_docked_pane(
        &mut self,
        pane_id: PaneId,
        with_pane: Box<dyn Pane>,
    ) -> Result<Box<dyn Pane>, Box<dyn Pane>> {
        let new_pane_id = with_pane.pid();
        let replaced = self.tiled_panes.swap_docked_pane(pane_id, with_pane)?;
        // (the tabs can differ in size, eg. with clients of different sizes in them)
        if let Some(pane) = self.tiled_panes.get_pane_mut(new_pane_id) {
            resize_pty!(pane, self.os_api, self.senders, self.character_cell_size).non_fatal();
        }
        self.tiled_panes.reapply_pane_frames();
        self.set_force_render();
        Ok(replaced)
    }
    /// Keeps a pane of a hidden dock as a suppressed pane: it goes on running (and its output on
    /// reaching it) until the dock is shown again. It still says the side it is docked along (eg.
    /// for the command palette not to reuse a palette pane of a hidden dock for a new palette).
    pub(crate) fn park_hidden_dock_pane(&mut self, mut pane: Box<dyn Pane>, side: DockSide) {
        pane.set_docked(Some(side));
        let pane_id = pane.pid();
        self.insert_suppressed_pane(pane_id, (false, pane));
    }
    /// Takes back a pane `park_hidden_dock_pane` kept, if it is still suppressed.
    pub(crate) fn take_parked_dock_pane(&mut self, pane_id: PaneId) -> Option<Box<dyn Pane>> {
        if !matches!(
            self.pane_location(&pane_id),
            super::PaneLocation::Suppressed
        ) {
            return None;
        }
        self.take_suppressed_pane_by_pid(pane_id).map(|mut pane| {
            pane.set_docked(None);
            pane
        })
    }
    /// `geoms` (of this tab's tiled panes) as they would be without the docks: without the docked
    /// panes and placeholders, the other panes grown back over their space (eg. to serialize the
    /// tab, docked panes being saved as floating panes docked again when it is resurrected).
    pub(crate) fn tiled_geoms_without_docks(
        &self,
        geoms: Vec<(PaneId, zellij_utils::pane_size::PaneGeom)>,
    ) -> Vec<(PaneId, zellij_utils::pane_size::PaneGeom)> {
        let docked = self.tiled_panes.docked_panes();
        if docked.is_empty() {
            return geoms;
        }
        crate::panes::docks::geoms_without_docks(
            geoms,
            &docked,
            &self.tiled_panes.dock_order(),
            *self.viewport.borrow(),
        )
    }
    /// The docked panes and placeholders in this tab, with the side they are docked along.
    pub(crate) fn docked_panes(&self) -> Vec<(PaneId, DockSide)> {
        self.tiled_panes.docked_panes()
    }
    /// The docked panes and placeholders along `side`, in order along the dock.
    pub(crate) fn dock_pane_ids(&self, side: DockSide) -> Vec<PaneId> {
        self.tiled_panes.dock_pane_ids(side)
    }
    pub(crate) fn dock_size(&self, side: DockSide) -> Option<usize> {
        self.tiled_panes.dock_size(side)
    }
    /// The columns (rows for the bottom dock) of the tab's viewport a dock on `side` would be
    /// carved out of.
    pub(crate) fn room_for_dock(&self, side: DockSide) -> usize {
        let viewport = *self.viewport.borrow();
        if side.is_vertical() {
            viewport.cols
        } else {
            viewport.rows
        }
    }
    /// Takes the docks out while `apply` applies a layout to the tab's panes, and puts them back
    /// over the result. A pane there is no longer room for comes back floating, and a
    /// placeholder there is no room for is dropped.
    pub(crate) fn without_docks<T>(&mut self, apply: impl FnOnce(&mut Self) -> T) -> T {
        if !self.tiled_panes.has_docks() {
            return apply(self);
        }
        let docks = self.tiled_panes.take_docks();
        let result = apply(self);
        LayoutApplier::offset_viewport(
            self.viewport.clone(),
            self.display_area.clone(),
            &mut self.tiled_panes,
            self.pane_frame_style,
        );
        let homeless = self.tiled_panes.restore_docks(docks);
        self.after_dock_change();
        self.float_homeless_dock_panes(homeless);
        result
    }
}
