//! The blank stand-in that holds a docked pane's place in the tabs it isn't in.
//!
//! A docked pane (see `docs/DOCKS.md`) is a tiled pane at the edge of a tab, and docks are shown
//! in every tab. A pane can only be in one tab though, so it lives in the tab its clients are
//! looking at, and every other tab holds a `DockPlaceholderPane` of the same size in its place:
//! the panes of those tabs keep their size, and when a client switches to one of them the docked
//! pane swaps places with the placeholder there.

use crate::output::{CharacterChunk, KittyImageChunk, SixelImageChunk};
use crate::panes::{PaneId, EMPTY_TERMINAL_CHARACTER};
use crate::tab::Pane;
use crate::ui::pane_boundaries_frame::FrameParams;
use crate::ClientId;
use std::time::Instant;
use zellij_utils::data::{DockSide, InputMode, PaletteColor, PaneContents};
use zellij_utils::errors::prelude::*;
use zellij_utils::input::layout::Run;
use zellij_utils::pane_size::{Offset, PaneGeom};

/// Placeholders take plugin pane ids counting down from here, out of the way of real plugins
/// (whose ids count up from 1). Nothing runs under them: a plugin resize sent for one is ignored.
pub const FIRST_DOCK_PLACEHOLDER_ID: u32 = u32::MAX - 1;

pub struct DockPlaceholderPane {
    pid: PaneId,
    side: DockSide,
    geom: PaneGeom,
    geom_override: Option<PaneGeom>,
    should_render: bool,
    active_at: Instant,
    invoked_with: Option<Run>,
}

impl DockPlaceholderPane {
    pub fn new(pid: PaneId, side: DockSide, geom: PaneGeom) -> Self {
        DockPlaceholderPane {
            pid,
            side,
            geom,
            geom_override: None,
            should_render: true,
            active_at: Instant::now(),
            invoked_with: None,
        }
    }
}

/// Whether `pane_id` is one of the placeholders' ids (see `FIRST_DOCK_PLACEHOLDER_ID`).
pub fn is_dock_placeholder_id(pane_id: &PaneId) -> bool {
    // (far more than any session will have docked)
    matches!(pane_id, PaneId::Plugin(id) if *id > FIRST_DOCK_PLACEHOLDER_ID - 10_000)
}

impl Pane for DockPlaceholderPane {
    fn x(&self) -> usize {
        self.current_geom().x
    }
    fn y(&self) -> usize {
        self.current_geom().y
    }
    fn rows(&self) -> usize {
        self.current_geom().rows.as_usize()
    }
    fn cols(&self) -> usize {
        self.current_geom().cols.as_usize()
    }
    fn get_content_x(&self) -> usize {
        self.x()
    }
    fn get_content_y(&self) -> usize {
        self.y()
    }
    fn get_content_columns(&self) -> usize {
        self.cols()
    }
    fn get_content_rows(&self) -> usize {
        self.rows()
    }
    fn reset_size_and_position_override(&mut self) {
        self.geom_override = None;
        self.should_render = true;
    }
    fn set_geom(&mut self, position_and_size: PaneGeom) {
        self.geom = position_and_size;
        self.should_render = true;
    }
    fn set_geom_override(&mut self, pane_geom: PaneGeom) {
        self.geom_override = Some(pane_geom);
        self.should_render = true;
    }
    fn cursor_coordinates(&self, _client_id: Option<ClientId>) -> Option<(usize, usize, bool)> {
        None
    }
    fn position_and_size(&self) -> PaneGeom {
        self.geom
    }
    fn current_geom(&self) -> PaneGeom {
        self.geom_override.unwrap_or(self.geom)
    }
    fn geom_override(&self) -> Option<PaneGeom> {
        self.geom_override
    }
    fn should_render(&self) -> bool {
        self.should_render
    }
    fn set_should_render(&mut self, should_render: bool) {
        self.should_render = should_render;
    }
    fn selectable(&self) -> bool {
        false
    }
    fn set_selectable(&mut self, _selectable: bool) {}
    fn render(
        &mut self,
        _client_id: Option<ClientId>,
    ) -> Result<
        Option<(
            Vec<CharacterChunk>,
            Option<String>,
            Vec<SixelImageChunk>,
            Vec<KittyImageChunk>,
        )>,
    > {
        if !self.should_render {
            return Ok(None);
        }
        self.should_render = false;
        // (only seen by a client in another tab than the one the docked pane is in)
        let (x, y, rows, cols) = (self.x(), self.y(), self.rows(), self.cols());
        let chunks = (0..rows)
            .map(|line| CharacterChunk::new(vec![EMPTY_TERMINAL_CHARACTER; cols], x, y + line))
            .collect();
        Ok(Some((chunks, None, vec![], vec![])))
    }
    fn render_frame(
        &mut self,
        _client_id: ClientId,
        _frame_params: FrameParams,
        _input_mode: InputMode,
    ) -> Result<Option<(Vec<CharacterChunk>, Option<String>)>> {
        Ok(None)
    }
    fn render_fake_cursor(
        &mut self,
        _cursor_color: PaletteColor,
        _text_color: PaletteColor,
    ) -> Option<CharacterChunk> {
        None
    }
    fn render_terminal_title(&mut self, _input_mode: InputMode) -> String {
        String::new()
    }
    fn update_name(&mut self, _name: &str) {}
    fn pid(&self) -> PaneId {
        self.pid
    }
    fn reduce_height(&mut self, _percent: f64) {}
    fn increase_height(&mut self, _percent: f64) {}
    fn reduce_width(&mut self, _percent: f64) {}
    fn increase_width(&mut self, _percent: f64) {}
    fn push_down(&mut self, count: usize) {
        self.geom.y += count;
    }
    fn push_right(&mut self, count: usize) {
        self.geom.x += count;
    }
    fn pull_left(&mut self, count: usize) {
        self.geom.x = self.geom.x.saturating_sub(count);
    }
    fn pull_up(&mut self, count: usize) {
        self.geom.y = self.geom.y.saturating_sub(count);
    }
    fn clear_screen(&mut self) {}
    fn scroll_up(&mut self, _count: usize, _client_id: ClientId) {}
    fn scroll_down(&mut self, _count: usize, _client_id: ClientId) {}
    fn scroll_left(&mut self, _count: usize, _client_id: ClientId) {}
    fn scroll_right(&mut self, _count: usize, _client_id: ClientId) {}
    fn clear_scroll(&mut self) {}
    fn is_scrolled(&self) -> bool {
        false
    }
    fn active_at(&self) -> Instant {
        self.active_at
    }
    fn set_active_at(&mut self, instant: Instant) {
        self.active_at = instant;
    }
    fn set_frame(&mut self, _frame: bool) {}
    fn set_content_offset(&mut self, _offset: Offset) {}
    fn store_pane_name(&mut self) {}
    fn load_pane_name(&mut self) {}
    fn set_borderless(&mut self, _borderless: bool) {}
    fn borderless(&self) -> bool {
        true
    }
    fn set_exclude_from_sync(&mut self, _exclude_from_sync: bool) {}
    fn exclude_from_sync(&self) -> bool {
        true
    }
    fn add_red_pane_frame_color_override(&mut self, _error_text: Option<String>) {}
    fn clear_pane_frame_color_override(&mut self, _client_id: Option<ClientId>) {}
    fn frame_color_override(&self) -> Option<PaletteColor> {
        None
    }
    fn invoked_with(&self) -> &Option<Run> {
        &self.invoked_with
    }
    fn set_title(&mut self, _title: String) {}
    fn current_title(&self) -> String {
        String::new()
    }
    fn custom_title(&self) -> Option<String> {
        None
    }
    fn pane_contents(
        &self,
        _client_id: Option<ClientId>,
        _get_full_scrollback: bool,
        _max_scrollback_lines: Option<usize>,
    ) -> PaneContents {
        PaneContents::default()
    }
    fn docked(&self) -> Option<DockSide> {
        Some(self.side)
    }
    fn is_dock_placeholder(&self) -> bool {
        true
    }
}
