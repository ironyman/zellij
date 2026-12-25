//! Moving a tiled pane with the mouse: dragged by its
//! title, the pane is lifted out of the layout and follows the pointer, its place left empty.
//! Let go over another pane's title, the two swap places; let go over the rest of a pane, it is
//! split towards the edge the pointer is nearest and the dragged pane goes into that half, the
//! panes around its old place taking it over. Let go anywhere else (or back in its own place)
//! and it goes back.
//!
//! What moves is animated: the dropped pane goes from where it was let go to its new place, and
//! the panes whose place changed slide and grow into theirs (`LayoutAnimation`). Only what is
//! drawn is animated: the panes' real sizes (and their programs' terminal sizes) are the new
//! ones from the start.

use std::time::{Duration, Instant};

use zellij_utils::data::{Direction, PaletteColor};
use zellij_utils::pane_size::{PaneGeom, Viewport};
use zellij_utils::position::Position;

use crate::output::CharacterChunk;
use crate::panes::terminal_character::{AnsiCode, RcCharacterStyles, TerminalCharacter};
use crate::panes::PaneId;
use crate::ClientId;

/// How long the panes take to get to their places once a pane is let go.
pub const ANIMATION_DURATION: Duration = Duration::from_millis(180);
/// The time between two frames of the animation.
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// A tiled pane pressed on its title, and dragged.
#[derive(Debug, Clone, PartialEq)]
pub struct TiledDrag {
    pub pane_id: PaneId,
    pub client_id: ClientId,
    /// where it was pressed
    pub start: Position,
    /// its place in the layout when it was pressed (left empty while it is lifted)
    pub origin: PaneGeom,
    /// it moved: until then a press and release is a click (that focuses it)
    pub lifted: bool,
    /// where the pointer is
    pub position: Position,
    /// where it goes if let go now
    pub target: DropTarget,
}

/// Where a lifted pane goes when let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    /// back to its place
    Back,
    /// it swaps places with this pane
    Swap(PaneId),
    /// this pane is split, the dragged pane going into its half towards `Direction`
    Split(PaneId, Direction),
}

impl TiledDrag {
    pub fn new(pane_id: PaneId, client_id: ClientId, start: Position, origin: PaneGeom) -> Self {
        TiledDrag {
            pane_id,
            client_id,
            start,
            origin,
            lifted: false,
            position: start,
            target: DropTarget::Back,
        }
    }
    /// Where the lifted pane is drawn: where it was, moved as far as the pointer, kept in `area`
    /// with the frame drawn around it (`frame`: how far that goes past it).
    pub fn lifted_geom(&self, area: &Viewport, frame: FrameMargins) -> PaneGeom {
        let mut geom = self.origin.clone();
        let cols = geom.cols.as_usize();
        let rows = geom.rows.as_usize();
        let dx = self.position.column() as isize - self.start.column() as isize;
        let dy = self.position.line() - self.start.line();
        let min_x = area.x + frame.left;
        let max_x = (area.x + area.cols)
            .saturating_sub(cols + frame.right)
            .max(min_x) as isize;
        let max_y = (area.y + area.rows)
            .saturating_sub(rows + frame.bottom)
            .max(area.y) as isize;
        geom.x = (geom.x as isize + dx).clamp(min_x as isize, max_x) as usize;
        geom.y = (geom.y as isize + dy as isize).clamp(area.y as isize, max_y) as usize;
        geom
    }
}

/// How far the frame drawn around a lifted pane goes past it on each side (its title row is the
/// top of the frame): none where the pane draws its own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameMargins {
    pub left: usize,
    pub right: usize,
    pub bottom: usize,
}

impl FrameMargins {
    /// The frame's rect around a pane at `geom`.
    pub fn around(&self, geom: &PaneGeom) -> Viewport {
        Viewport {
            x: geom.x.saturating_sub(self.left),
            y: geom.y,
            cols: geom.cols.as_usize() + self.left + self.right,
            rows: geom.rows.as_usize() + self.bottom,
        }
    }
}

/// A frame all around `area`, `title` in its top: a lifted pane's (which may have no borders of
/// its own, eg. on the edge of the screen).
pub fn frame_chunks(area: &Viewport, title: &str, color: PaletteColor) -> Vec<CharacterChunk> {
    let mut chunks = outline_chunks(area, color, false, '─', '│');
    if area.cols > 6 && !chunks.is_empty() {
        let mut styles = RcCharacterStyles::reset();
        styles.update(|styles| {
            styles.bold = Some(AnsiCode::On);
            styles.foreground = Some(AnsiCode::from(color));
        });
        // (its top line again, the title in it: one chunk, as chunks drawn together may be
        // drawn in any order)
        let room = area.cols - 6;
        let title: String = title.chars().take(room).collect();
        let mut top = format!("┌─ {} ", title);
        let len = top.chars().count();
        top.push_str(&"─".repeat(area.cols.saturating_sub(len + 1)));
        top.push('┐');
        let text: Vec<TerminalCharacter> = top
            .chars()
            .map(|c| TerminalCharacter::new_singlewidth_styled(c, styles.clone()))
            .collect();
        chunks[0] = CharacterChunk::new(text, area.x, area.y);
    }
    chunks
}

/// Where a pane dragged from `hole` (its place) goes if let go at `position`, over the `panes`
/// it could go to (their places; the dragged one not among them).
pub fn drop_target_at(
    position: &Position,
    hole: &Viewport,
    panes: &[(PaneId, Viewport)],
) -> DropTarget {
    let line = position.line();
    if line < 0 {
        return DropTarget::Back;
    }
    let (line, column) = (line as usize, position.column());
    if contains(hole, line, column) {
        return DropTarget::Back;
    }
    let Some((pane_id, rect)) = panes.iter().find(|(_, rect)| contains(rect, line, column)) else {
        return DropTarget::Back;
    };
    // (its title: the two swap)
    if line == rect.y {
        return DropTarget::Swap(*pane_id);
    }
    // (else the edge it is nearest, as a share of the pane's width or height)
    let from_left = (column - rect.x) as f64 + 0.5;
    let from_top = (line - rect.y) as f64 + 0.5;
    let (cols, rows) = (rect.cols.max(1) as f64, rect.rows.max(1) as f64);
    let edges = [
        (from_left / cols, Direction::Left),
        ((cols - from_left) / cols, Direction::Right),
        (from_top / rows, Direction::Up),
        ((rows - from_top) / rows, Direction::Down),
    ];
    let nearest = edges
        .iter()
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(_, direction)| *direction)
        .unwrap_or(Direction::Right);
    DropTarget::Split(*pane_id, nearest)
}

/// Where the dragged pane would be if let go now on `target` (outlined while it is dragged).
pub fn preview_rect(
    target: DropTarget,
    hole: &Viewport,
    target_rect: Option<&Viewport>,
) -> Viewport {
    let Some(rect) = target_rect else {
        return *hole;
    };
    match target {
        DropTarget::Back => *hole,
        DropTarget::Swap(_) => *rect,
        DropTarget::Split(_, direction) => {
            let (left_cols, top_rows) = (rect.cols / 2, rect.rows / 2);
            match direction {
                Direction::Left => Viewport {
                    cols: left_cols,
                    ..*rect
                },
                Direction::Right => Viewport {
                    x: rect.x + left_cols,
                    cols: rect.cols - left_cols,
                    ..*rect
                },
                Direction::Up => Viewport {
                    rows: top_rows,
                    ..*rect
                },
                Direction::Down => Viewport {
                    y: rect.y + top_rows,
                    rows: rect.rows - top_rows,
                    ..*rect
                },
            }
        },
    }
}

fn contains(rect: &Viewport, line: usize, column: usize) -> bool {
    line >= rect.y && line < rect.y + rect.rows && column >= rect.x && column < rect.x + rect.cols
}

pub fn viewport_of(geom: &PaneGeom) -> Viewport {
    Viewport {
        x: geom.x,
        y: geom.y,
        cols: geom.cols.as_usize(),
        rows: geom.rows.as_usize(),
    }
}

/// The empty place a lifted pane left: blank, its outline dimmed.
pub fn hole_chunks(hole: &Viewport, color: PaletteColor) -> Vec<CharacterChunk> {
    if hole.cols < 2 || hole.rows < 2 {
        return vec![];
    }
    // (inside its outline: the chunks don't overlap, whatever order they are drawn in)
    let blank = TerminalCharacter::new_singlewidth_styled(' ', RcCharacterStyles::reset());
    let mut chunks: Vec<CharacterChunk> = (hole.y + 1..hole.y + hole.rows - 1)
        .filter(|_| hole.cols > 2)
        .map(|line| CharacterChunk::new(vec![blank.clone(); hole.cols - 2], hole.x + 1, line))
        .collect();
    chunks.extend(outline_chunks(hole, color, true, '┄', '┆'));
    chunks
}

/// Where the lifted pane would go: outlined, bold.
pub fn target_chunks(rect: &Viewport, color: PaletteColor) -> Vec<CharacterChunk> {
    outline_chunks(rect, color, false, '━', '┃')
}

fn outline_chunks(
    area: &Viewport,
    color: PaletteColor,
    dim: bool,
    horizontal: char,
    vertical: char,
) -> Vec<CharacterChunk> {
    if area.cols < 2 || area.rows < 2 {
        return vec![];
    }
    let mut styles = RcCharacterStyles::reset();
    styles.update(|styles| {
        if dim {
            styles.dim = Some(AnsiCode::On);
        } else {
            styles.bold = Some(AnsiCode::On);
        }
        styles.foreground = Some(AnsiCode::from(color));
    });
    let character = |c: char| TerminalCharacter::new_singlewidth_styled(c, styles.clone());
    let (top_left, top_right, bottom_left, bottom_right) = if horizontal == '━' {
        ('┏', '┓', '┗', '┛')
    } else {
        ('┌', '┐', '└', '┘')
    };
    let line = |left: char, right: char| {
        let mut line = Vec::with_capacity(area.cols);
        line.push(character(left));
        line.extend((0..area.cols - 2).map(|_| character(horizontal)));
        line.push(character(right));
        line
    };
    let mut chunks = vec![
        CharacterChunk::new(line(top_left, top_right), area.x, area.y),
        CharacterChunk::new(
            line(bottom_left, bottom_right),
            area.x,
            area.y + area.rows - 1,
        ),
    ];
    for y in area.y + 1..area.y + area.rows - 1 {
        chunks.push(CharacterChunk::new(vec![character(vertical)], area.x, y));
        chunks.push(CharacterChunk::new(
            vec![character(vertical)],
            area.x + area.cols - 1,
            y,
        ));
    }
    chunks
}

/// Panes going from where they are drawn to their places (see the module's comment).
#[derive(Debug, Clone)]
pub struct LayoutAnimation {
    pub started: Instant,
    pub duration: Duration,
    /// each pane: drawn from, to
    pub panes: Vec<(PaneId, PaneGeom, PaneGeom)>,
    /// the pane that was let go: drawn over the others on its way
    pub lead: Option<PaneId>,
}

impl LayoutAnimation {
    /// The panes that move (`from` is where each is drawn, `to` its place), if any does.
    pub fn new(
        panes: Vec<(PaneId, PaneGeom, PaneGeom)>,
        started: Instant,
        duration: Duration,
    ) -> Option<Self> {
        let panes: Vec<_> = panes
            .into_iter()
            .filter(|(_, from, to)| viewport_of(from) != viewport_of(to))
            .collect();
        (!panes.is_empty()).then_some(LayoutAnimation {
            started,
            duration,
            panes,
            lead: None,
        })
    }
    /// How far along it is at `now`, eased (fast, then slowing down): 0 to 1.
    pub fn progress(&self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f64();
        let t = (elapsed / self.duration.as_secs_f64().max(f64::EPSILON)).clamp(0.0, 1.0);
        1.0 - (1.0 - t).powi(3)
    }
    pub fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
    /// Where each pane is drawn at `now`.
    pub fn frame(&self, now: Instant) -> Vec<(PaneId, PaneGeom)> {
        let progress = self.progress(now);
        self.panes
            .iter()
            .map(|(pane_id, from, to)| (*pane_id, between(from, to, progress)))
            .collect()
    }
}

/// The place `progress` (0 to 1) of the way from `from` to `to`.
pub fn between(from: &PaneGeom, to: &PaneGeom, progress: f64) -> PaneGeom {
    let lerp = |a: usize, b: usize| (a as f64 + (b as f64 - a as f64) * progress).round() as usize;
    let mut geom = to.clone();
    geom.x = lerp(from.x, to.x);
    geom.y = lerp(from.y, to.y);
    geom.cols
        .set_inner(lerp(from.cols.as_usize(), to.cols.as_usize()).max(1));
    geom.rows
        .set_inner(lerp(from.rows.as_usize(), to.rows.as_usize()).max(1));
    geom
}

use std::collections::HashMap;

use zellij_utils::errors::prelude::*;

use super::Tab;
use crate::output::Output;
use crate::screen::ScreenInstruction;

impl Tab {
    /// The tiled pane whose title is at `position`, if a drag there would move it: a pane of the
    /// tab's layout (not docked, stacked, or alone), on its title rather than its frame's corners
    /// or buttons, with no floating or fullscreen pane over the layout.
    pub(super) fn tiled_pane_title_at(
        &self,
        position: &Position,
        client_id: ClientId,
    ) -> Option<PaneId> {
        // (a floating pane over the title takes the press; elsewhere they don't matter)
        let under_floating_pane = self.floating_panes.panes_are_visible()
            && matches!(
                self.floating_panes.get_pane_id_at(position, false),
                Ok(Some(_))
            );
        if under_floating_pane
            || self.tiled_panes.fullscreen_is_active()
            || !self.tiled_panes.draws_pane_titles()
            || self.layout_animation.is_some()
        {
            return None;
        }
        let line = usize::try_from(position.line()).ok()?;
        let column = position.column();
        let movable: Vec<&Box<dyn super::Pane>> = self
            .tiled_panes
            .get_panes()
            .map(|(_, pane)| pane)
            .filter(|pane| self.tiled_pane_can_move(pane.as_ref()))
            .collect();
        if movable.len() < 2 {
            return None;
        }
        movable
            .into_iter()
            .find(|pane| {
                line == pane.y()
                    && column > pane.x()
                    && column + 1 < pane.x() + pane.cols()
                    && self.on_title_text(pane.as_ref(), column)
                    && !pane.clicked_on_close_button(position, client_id)
                    && !pane.position_is_on_pin_button(position, client_id)
            })
            .map(|pane| pane.pid())
    }
    /// Whether `column` is on a pane's title text, or a couple of cells from it: what moves the
    /// pane. (The rest of its title row is a border, as the line above it looks to be one with
    /// it: dragged, it resizes.) Titles alone are drawn in the middle, in a frame on the left.
    fn on_title_text(&self, pane: &dyn super::Pane, column: usize) -> bool {
        use unicode_width::UnicodeWidthStr;
        const ROOM: usize = 2;
        let cols = pane.cols();
        let len = pane
            .current_title()
            .width()
            .min(cols.saturating_sub(8))
            .max(4);
        let (start, end) = if self.tiled_panes.draws_full_frames() {
            (pane.x() + 1, pane.x() + 3 + len)
        } else {
            let start = pane.x() + cols.saturating_sub(len) / 2;
            (start, start + len)
        };
        column + ROOM >= start && column < end + ROOM
    }
    fn tiled_pane_can_move(&self, pane: &dyn super::Pane) -> bool {
        pane.selectable()
            && pane.docked().is_none()
            && !pane.is_dock_placeholder()
            && !pane.position_and_size().is_stacked()
            && !self.tiled_panes.panes_to_hide_contains(pane.pid())
    }
    /// A tiled pane pressed on its title (see `tiled_pane_title_at`): focused, and moved if it
    /// is dragged.
    pub(super) fn press_tiled_pane_title(
        &mut self,
        pane_id: PaneId,
        position: Position,
        client_id: ClientId,
    ) {
        let Some(origin) = self
            .tiled_panes
            .get_pane(pane_id)
            .map(|pane| pane.position_and_size())
        else {
            return;
        };
        self.tiled_panes.focus_pane(pane_id, client_id);
        self.set_pane_active_at(pane_id);
        self.tiled_drag = Some(TiledDrag::new(pane_id, client_id, position, origin));
        self.set_force_render();
    }
    /// The pointer of a pane pressed on its title moved to `position`: the pane is lifted out of
    /// the layout and follows it.
    pub(super) fn move_tiled_drag(&mut self, position: Position) {
        let Some(mut drag) = self.tiled_drag.take() else {
            return;
        };
        if !self.tiled_panes.panes_contain(&drag.pane_id) {
            return;
        }
        if position == drag.position && drag.lifted {
            self.tiled_drag = Some(drag);
            return;
        }
        drag.position = position;
        drag.lifted |= position != drag.start;
        if drag.lifted {
            let area = self.tiled_panes.viewport_with_docks();
            let lifted = drag.lifted_geom(&area, self.lifted_frame_margins(drag.pane_id));
            let hole = viewport_of(&drag.origin);
            let others: Vec<(PaneId, Viewport)> = self
                .tiled_panes
                .get_panes()
                .filter(|(pane_id, pane)| {
                    **pane_id != drag.pane_id && self.tiled_pane_can_move(pane.as_ref())
                })
                .map(|(pane_id, pane)| (*pane_id, viewport_of(&pane.position_and_size())))
                .collect();
            drag.target = drop_target_at(&position, &hole, &others);
            // (a pane too small to split that way: the two swap, as the preview then shows)
            if let DropTarget::Split(other, direction) = drag.target {
                let can_split = match direction {
                    Direction::Left | Direction::Right => {
                        self.tiled_panes.can_split_pane_id_vertically(other)
                    },
                    _ => self.tiled_panes.can_split_pane_id_horizontally(other),
                };
                if !can_split {
                    drag.target = DropTarget::Swap(other);
                }
            }
            if let Some(pane) = self.tiled_panes.get_pane_mut(drag.pane_id) {
                pane.set_geom_override(lifted);
            }
            self.set_force_render();
        }
        self.tiled_drag = Some(drag);
    }
    /// The button of a pane pressed on its title was let go at `position`: a lifted pane goes
    /// where it was let go (see the module's comment), the panes that move animated.
    pub(super) fn drop_tiled_drag(&mut self, position: Position) {
        self.move_tiled_drag(position);
        let Some(drag) = self.tiled_drag.take() else {
            return;
        };
        if !drag.lifted {
            return;
        }
        let pane_id = drag.pane_id;
        self.tiled_panes.set_lifted_pane(None);
        let Some(drawn_at) = self
            .tiled_panes
            .get_pane(pane_id)
            .map(|pane| pane.current_geom())
        else {
            return;
        };
        let mut before: HashMap<PaneId, PaneGeom> = self
            .tiled_panes
            .get_panes()
            .map(|(id, pane)| (*id, pane.position_and_size()))
            .collect();
        before.insert(pane_id, drawn_at);
        if let Some(pane) = self.tiled_panes.get_pane_mut(pane_id) {
            pane.reset_size_and_position_override();
        }
        match drag.target {
            DropTarget::Back => {},
            DropTarget::Swap(other) => self.tiled_panes.swap_pane_positions(pane_id, other),
            DropTarget::Split(other, direction) => {
                self.split_with_dropped_pane(pane_id, other, direction)
            },
        }
        let _ = self.tiled_panes.resize_pty_all_panes();
        if self.tiled_panes.panes_contain(&pane_id) {
            self.tiled_panes.focus_pane(pane_id, drag.client_id);
            self.set_pane_active_at(pane_id);
        }
        let moved: Vec<(PaneId, PaneGeom, PaneGeom)> = self
            .tiled_panes
            .get_panes()
            .filter(|(_, pane)| pane.geom_override().is_none())
            .filter_map(|(id, pane)| {
                let to = pane.position_and_size();
                before.get(id).map(|from| (*id, from.clone(), to))
            })
            .collect();
        self.start_layout_animation(moved, Some(pane_id));
        self.swap_layouts.set_is_tiled_damaged();
        self.set_force_render();
    }
    /// The dropped pane goes into the half of `other` towards `direction`: taken out of the
    /// layout (the panes around its place taking it over), then `other` split. If its place
    /// can't be taken over, it stays where it was.
    fn split_with_dropped_pane(&mut self, pane_id: PaneId, other: PaneId, direction: Direction) {
        let vertical = matches!(direction, Direction::Left | Direction::Right);
        let can_split = if vertical {
            self.tiled_panes.can_split_pane_id_vertically(other)
        } else {
            self.tiled_panes.can_split_pane_id_horizontally(other)
        };
        if !can_split {
            return;
        }
        // (the docks out meanwhile: a docked pane beside it would take its space)
        self.without_docks(|tab| {
            let area = |tab: &Tab| -> usize {
                tab.tiled_panes
                    .get_panes()
                    .filter(|(_, pane)| pane.docked().is_none())
                    .map(|(_, pane)| {
                        pane.position_and_size().cols.as_usize()
                            * pane.position_and_size().rows.as_usize()
                    })
                    .sum()
            };
            let area_before = area(tab);
            let origin = tab
                .tiled_panes
                .get_pane(pane_id)
                .map(|pane| pane.position_and_size());
            let Some(pane) = tab.tiled_panes.remove_pane(pane_id) else {
                return;
            };
            if area(tab) != area_before {
                // (its place wasn't taken over: it goes back)
                let mut pane = pane;
                if let Some(origin) = origin {
                    pane.set_geom(origin);
                }
                tab.tiled_panes.add_pane_with_existing_geom(pane_id, pane);
                return;
            }
            let refused = if vertical {
                tab.tiled_panes
                    .split_pane_id_vertically(pane_id, pane, other)
            } else {
                tab.tiled_panes
                    .split_pane_id_horizontally(pane_id, pane, other)
            };
            if let Some(pane) = refused {
                // (split refused after all: it goes wherever there is room)
                tab.tiled_panes.insert_pane(pane_id, pane, None);
                return;
            }
            // (the new half is to the right or below: to the left or above, the two swap)
            if matches!(direction, Direction::Left | Direction::Up) {
                tab.tiled_panes.swap_pane_positions(pane_id, other);
            }
        });
    }
    /// A drag of a pane by its title ends without a drop (eg. another button pressed): the
    /// pane is drawn in its place again.
    pub(super) fn cancel_tiled_drag(&mut self) {
        let Some(drag) = self.tiled_drag.take() else {
            return;
        };
        self.tiled_panes.set_lifted_pane(None);
        if drag.lifted {
            if let Some(pane) = self.tiled_panes.get_pane_mut(drag.pane_id) {
                pane.reset_size_and_position_override();
            }
            self.set_force_render();
        }
    }
    /// Panes drawn from where they were to their places (see `LayoutAnimation`), a frame at a
    /// time on `ScreenInstruction::AnimationTick`.
    fn start_layout_animation(
        &mut self,
        panes: Vec<(PaneId, PaneGeom, PaneGeom)>,
        lead: Option<PaneId>,
    ) {
        self.finish_layout_animation();
        let Some(mut animation) = LayoutAnimation::new(panes, Instant::now(), ANIMATION_DURATION)
        else {
            return;
        };
        animation.lead = lead.filter(|lead| animation.panes.iter().any(|(id, _, _)| id == lead));
        for (pane_id, from, _) in &animation.panes {
            if let Some(pane) = self.tiled_panes.get_pane_mut(*pane_id) {
                pane.set_geom_override(from.clone());
            }
        }
        let frames = (ANIMATION_DURATION.as_millis() / FRAME_INTERVAL.as_millis()) as usize + 2;
        let senders = self.senders.clone();
        let _ = std::thread::Builder::new()
            .name("layout_animation".to_owned())
            .spawn(move || {
                for _ in 0..frames {
                    std::thread::sleep(FRAME_INTERVAL);
                    if senders
                        .send_to_screen(ScreenInstruction::AnimationTick)
                        .is_err()
                    {
                        break;
                    }
                }
            });
        self.layout_animation = Some(animation);
    }
    /// The next frame of the panes' animation, if one is going on: whether it goes on.
    pub fn progress_layout_animation(&mut self) -> bool {
        let Some(animation) = self.layout_animation.as_ref() else {
            return false;
        };
        let now = Instant::now();
        if animation.is_done(now) {
            self.finish_layout_animation();
            return false;
        }
        for (pane_id, geom) in animation.frame(now) {
            if let Some(pane) = self.tiled_panes.get_pane_mut(pane_id) {
                pane.set_geom_override(geom);
            }
        }
        self.set_force_render();
        true
    }
    /// The panes' animation, if one is going on, jumps to its end (eg. before the layout
    /// changes again).
    pub fn finish_layout_animation(&mut self) {
        let Some(animation) = self.layout_animation.take() else {
            return;
        };
        for (pane_id, _, _) in &animation.panes {
            if let Some(pane) = self.tiled_panes.get_pane_mut(*pane_id) {
                pane.reset_size_and_position_override();
            }
        }
        self.set_force_render();
    }
    /// While the panes go to their places: the tab's panes' area blank, under them.
    pub(super) fn render_under_layout_animation(&self, output: &mut Output) -> Result<()> {
        if self.layout_animation.is_none() {
            return Ok(());
        }
        let area = self.tiled_panes.viewport_with_docks();
        let blank = TerminalCharacter::new_singlewidth_styled(' ', RcCharacterStyles::reset());
        let chunks: Vec<CharacterChunk> = (area.y..area.y + area.rows)
            .map(|line| CharacterChunk::new(vec![blank.clone(); area.cols], area.x, line))
            .collect();
        let clients: Vec<ClientId> = self.connected_clients.borrow().iter().copied().collect();
        for client_id in clients {
            output.add_character_chunks_to_client(client_id, chunks.clone(), None)?;
        }
        Ok(())
    }
    /// The pane drawn over the others, if any: one dragged by its title, or let go and on its
    /// way to its place.
    pub(super) fn lifted_pane_id(&self) -> Option<PaneId> {
        match (&self.tiled_drag, &self.layout_animation) {
            (Some(drag), _) if drag.lifted => Some(drag.pane_id),
            (_, Some(animation)) => animation.lead,
            _ => None,
        }
    }
    /// A lifted pane's empty place, and where it would go if let go now.
    /// How far the frame of pane `pane_id` goes past it when it is lifted: where it has no
    /// border of its own (on the left; on the right and at the bottom if it reserves no room for
    /// the boundary with the next pane there, eg. on the edge of the screen). None if the panes
    /// draw full frames.
    pub(super) fn lifted_frame_margins(&self, pane_id: PaneId) -> FrameMargins {
        if self.tiled_panes.draws_full_frames() {
            return FrameMargins::default();
        }
        let Some(pane) = self.tiled_panes.get_pane(pane_id) else {
            return FrameMargins::default();
        };
        let offset = pane.get_content_offset();
        FrameMargins {
            left: 1,
            right: 1usize.saturating_sub(offset.right),
            bottom: 1usize.saturating_sub(offset.bottom),
        }
    }
    /// The rect a pane dragged by its title takes on the screen, its frame included.
    pub(super) fn lifted_rect(&self) -> Option<(PaneId, Viewport)> {
        let pane_id = self.lifted_pane_id()?;
        let geom = self.tiled_panes.get_pane(pane_id)?.current_geom();
        let dragged = self
            .tiled_drag
            .as_ref()
            .map_or(false, |drag| drag.lifted && drag.pane_id == pane_id);
        let rect = if dragged {
            // (kept on the screen: on a pane as tall or wide as it, over its last row or column)
            let area = self.tiled_panes.viewport_with_docks();
            let rect = self.lifted_frame_margins(pane_id).around(&geom);
            let (x, y) = (rect.x.max(area.x), rect.y.max(area.y));
            Viewport {
                x,
                y,
                cols: (rect.x + rect.cols)
                    .min(area.x + area.cols)
                    .saturating_sub(x),
                rows: (rect.y + rect.rows)
                    .min(area.y + area.rows)
                    .saturating_sub(y),
            }
        } else {
            viewport_of(&geom)
        };
        Some((pane_id, rect))
    }
    /// Where the floating pane dragged against an edge would be docked if let go now: its own
    /// share of the dock there, before the docked pane the pointer is past the middle of (a new
    /// dock, as wide as the pane up to a third of the tab, if there is none).
    pub(super) fn floating_dock_target_rect(&self) -> Option<Viewport> {
        use zellij_utils::data::DockSide;
        let (pane_id, side, position) = self.floating_dock_target?;
        if self.floating_panes.pane_being_moved_with_mouse() != Some(pane_id) {
            return None;
        }
        let area = self.tiled_panes.viewport_with_docks();
        let docked: Vec<Viewport> = self
            .tiled_panes
            .dock_pane_ids(side)
            .iter()
            .filter_map(|id| self.tiled_panes.get_pane(*id))
            .map(|pane| viewport_of(&pane.position_and_size()))
            .collect();
        let vertical = side.is_vertical();
        if let (Some(first), Some(last)) = (docked.first(), docked.last()) {
            let index = super::mouse_handler::MouseHandler::dock_index_at(
                self,
                side,
                &position,
                Some(pane_id),
            );
            let slots = docked.len() + 1;
            let index = index.min(slots - 1);
            let (start, end) = if vertical {
                (first.y, last.y + last.rows)
            } else {
                (first.x, last.x + last.cols)
            };
            let length = end.saturating_sub(start);
            let from = start + length * index / slots;
            let to = start + length * (index + 1) / slots;
            let rect = if vertical {
                Viewport {
                    x: first.x,
                    y: from,
                    cols: first.cols,
                    rows: to - from,
                }
            } else {
                Viewport {
                    x: from,
                    y: first.y,
                    cols: to - from,
                    rows: first.rows,
                }
            };
            return Some(rect);
        }
        let pane = self.floating_panes.get_pane(pane_id)?;
        let pane_size = if vertical { pane.cols() } else { pane.rows() };
        let size = pane_size.min(self.room_for_dock(side) / 3).max(1);
        Some(match side {
            DockSide::Left => Viewport {
                x: area.x,
                y: area.y,
                cols: size.min(area.cols),
                rows: area.rows,
            },
            DockSide::Right => Viewport {
                x: area.x + area.cols.saturating_sub(size),
                y: area.y,
                cols: size.min(area.cols),
                rows: area.rows,
            },
            DockSide::Bottom => Viewport {
                x: area.x,
                y: area.y + area.rows.saturating_sub(size),
                cols: area.cols,
                rows: size.min(area.rows),
            },
        })
    }
    /// The place a dragged floating pane would be docked at (see `floating_dock_target_rect`),
    /// outlined over everything but the popups.
    pub(super) fn render_floating_dock_target(&self, output: &mut Output) -> Result<()> {
        let Some(rect) = self.floating_dock_target_rect() else {
            return Ok(());
        };
        let chunks = target_chunks(&rect, self.style.colors.frame_highlight.base);
        let over_floating_panes = Some(super::POPUP_Z_INDEX - 1);
        let clients: Vec<ClientId> = self.connected_clients.borrow().iter().copied().collect();
        for client_id in clients {
            output.add_character_chunks_to_client(
                client_id,
                chunks.clone(),
                over_floating_panes,
            )?;
        }
        Ok(())
    }
    pub(super) fn render_tiled_drag(&self, output: &mut Output) -> Result<()> {
        let Some(drag) = self.tiled_drag.as_ref().filter(|drag| drag.lifted) else {
            return Ok(());
        };
        let hole = viewport_of(&drag.origin);
        let colors = &self.style.colors;
        let dim = colors
            .frame_unselected
            .map(|declaration| declaration.base)
            .unwrap_or(colors.frame_selected.base);
        let clients: Vec<ClientId> = self.connected_clients.borrow().iter().copied().collect();
        // (the empty place under the lifted pane, in the layer below it)
        let chunks = hole_chunks(&hole, dim);
        for client_id in &clients {
            output.add_character_chunks_to_client(*client_id, chunks.clone(), self.lifted_layer)?;
        }
        // (its frame, all around it: over it, in its layer)
        if !self.tiled_panes.draws_full_frames() {
            if let (Some((_, rect)), Some(pane)) =
                (self.lifted_rect(), self.tiled_panes.get_pane(drag.pane_id))
            {
                let chunks = frame_chunks(&rect, &pane.current_title(), colors.frame_selected.base);
                let over = self.lifted_layer.map(|layer| layer + 1);
                for client_id in &clients {
                    output.add_character_chunks_to_client(*client_id, chunks.clone(), over)?;
                }
            }
        }
        if drag.target != DropTarget::Back {
            let target_rect = match drag.target {
                DropTarget::Swap(id) | DropTarget::Split(id, _) => self
                    .tiled_panes
                    .get_pane(id)
                    .map(|pane| viewport_of(&pane.position_and_size())),
                DropTarget::Back => None,
            };
            let rect = preview_rect(drag.target, &hole, target_rect.as_ref());
            // (where it would go over it: it often covers that place)
            let chunks = target_chunks(&rect, colors.frame_highlight.base);
            let over = self.lifted_layer.map(|layer| layer + 1);
            for client_id in &clients {
                output.add_character_chunks_to_client(*client_id, chunks.clone(), over)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: usize, y: usize, cols: usize, rows: usize) -> Viewport {
        Viewport { x, y, cols, rows }
    }

    fn geom(x: usize, y: usize, cols: usize, rows: usize) -> PaneGeom {
        let mut geom = PaneGeom::default();
        geom.x = x;
        geom.y = y;
        geom.cols.set_inner(cols);
        geom.rows.set_inner(rows);
        geom
    }

    const A: PaneId = PaneId::Terminal(1);
    const B: PaneId = PaneId::Terminal(2);

    #[test]
    fn a_pane_let_go_on_another_s_title_swaps_with_it_and_on_its_body_splits_it_at_the_nearest_edge(
    ) {
        let hole = rect(0, 0, 40, 20);
        let panes = [(B, rect(40, 0, 40, 20))];
        let at = |column, line| drop_target_at(&Position::new(line, column), &hole, &panes);
        assert_eq!(at(60, 0), DropTarget::Swap(B));
        assert_eq!(at(42, 10), DropTarget::Split(B, Direction::Left));
        assert_eq!(at(78, 10), DropTarget::Split(B, Direction::Right));
        assert_eq!(at(60, 2), DropTarget::Split(B, Direction::Up));
        assert_eq!(at(60, 18), DropTarget::Split(B, Direction::Down));
        // its own place, or nowhere: back
        assert_eq!(at(10, 10), DropTarget::Back);
        assert_eq!(at(90, 10), DropTarget::Back);
    }

    #[test]
    fn the_preview_is_the_half_of_the_pane_it_would_go_into() {
        let hole = rect(0, 0, 40, 20);
        let b = rect(40, 0, 40, 20);
        let preview = |target| preview_rect(target, &hole, Some(&b));
        assert_eq!(preview(DropTarget::Swap(B)), b);
        assert_eq!(
            preview(DropTarget::Split(B, Direction::Left)),
            rect(40, 0, 20, 20)
        );
        assert_eq!(
            preview(DropTarget::Split(B, Direction::Right)),
            rect(60, 0, 20, 20)
        );
        assert_eq!(
            preview(DropTarget::Split(B, Direction::Up)),
            rect(40, 0, 40, 10)
        );
        assert_eq!(
            preview(DropTarget::Split(B, Direction::Down)),
            rect(40, 10, 40, 10)
        );
        assert_eq!(preview_rect(DropTarget::Back, &hole, None), hole);
    }

    #[test]
    fn the_lifted_pane_follows_the_pointer_and_stays_on_the_screen() {
        let mut drag = TiledDrag::new(A, 1, Position::new(5, 10), geom(0, 5, 40, 10));
        let area = rect(0, 0, 100, 30);
        drag.position = Position::new(8, 30);
        assert_eq!(
            viewport_of(&drag.lifted_geom(&area, FrameMargins::default())),
            rect(20, 8, 40, 10)
        );
        drag.position = Position::new(50, 200);
        assert_eq!(
            viewport_of(&drag.lifted_geom(&area, FrameMargins::default())),
            rect(60, 20, 40, 10)
        );
        // (room kept for the frame around it, on the left and the right)
        let frame = FrameMargins {
            left: 1,
            right: 1,
            bottom: 0,
        };
        assert_eq!(
            viewport_of(&drag.lifted_geom(&area, frame)),
            rect(59, 20, 40, 10)
        );
        assert_eq!(
            frame.around(&drag.lifted_geom(&area, frame)),
            rect(58, 20, 42, 10)
        );
    }

    #[test]
    fn the_animation_eases_each_pane_from_where_it_is_drawn_to_its_place() {
        let start = Instant::now();
        let animation = LayoutAnimation::new(
            vec![
                (A, geom(0, 0, 40, 20), geom(40, 0, 40, 20)),
                // (not moving: left out)
                (B, geom(0, 20, 80, 5), geom(0, 20, 80, 5)),
            ],
            start,
            Duration::from_millis(100),
        )
        .unwrap();
        assert_eq!(animation.panes.len(), 1);
        assert_eq!(animation.frame(start)[0].1.x, 0);
        let halfway = animation.frame(start + Duration::from_millis(50))[0].1.x;
        // (eased: more than half the way at half the time)
        assert!(halfway > 20 && halfway < 40, "{}", halfway);
        assert_eq!(
            animation.frame(start + Duration::from_millis(100))[0].1.x,
            40
        );
        assert!(animation.is_done(start + Duration::from_millis(100)));
        assert!(LayoutAnimation::new(
            vec![(B, geom(0, 0, 1, 1), geom(0, 0, 1, 1))],
            start,
            Duration::ZERO
        )
        .is_none());
    }
}
