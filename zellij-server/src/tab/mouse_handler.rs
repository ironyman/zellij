use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;
use zellij_utils::data::{
    ContextMenuKind, Direction, DockSide, InputMode, KeyModifier, MouseButton, Resize,
    ResizeStrategy,
};
use zellij_utils::data::{FloatingPaneCoordinates, PaletteColor};
use zellij_utils::errors::prelude::*;
use zellij_utils::input::actions::Action;
use zellij_utils::input::layout::RunPluginOrAlias;
use zellij_utils::input::mouse::{MouseEvent, MouseEventType};
use zellij_utils::input::mousebinds::{
    mouse_button_of_event, mouse_modifiers_of_event, MouseBehaviour, MouseBinding,
    MouseBindingKind, Mousebinds, PromptDirection, ResizeScrollDirection,
};
use zellij_utils::pane_size::{PaneGeom, Viewport};
use zellij_utils::position::Position;

use crate::background_jobs::BackgroundJob;
use crate::output::CharacterChunk;
use crate::panes::detected_paths::{self, PathDetectionMode};
use crate::panes::terminal_character::{AnsiCode, RcCharacterStyles, TerminalCharacter};
use crate::panes::PaneId;
use crate::plugins::PluginInstruction;
use crate::pty::PtyInstruction;
use crate::screen::{GuestModalOutcome, ScreenInstruction};
use crate::ClientId;

use super::clipboard::read_system_clipboard;
use super::{Pane, Tab, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};

pub(crate) const CLASSIC_WHEEL_LINES: usize = 3;

pub(crate) fn wheel_steps(event: &MouseEvent, bound_lines: usize) -> (usize, usize) {
    match event.wheel_lines {
        0 => (bound_lines, 1),
        lines => (usize::from(lines), usize::from(lines)),
    }
}

pub(super) fn clear_hover_for_client(tab: &mut Tab, client_id: ClientId) -> bool {
    clear_hover_for_client_keeping_plugin(tab, client_id, None)
}

fn clear_hover_for_client_keeping_plugin(
    tab: &mut Tab,
    client_id: ClientId,
    plugin_to_keep: Option<PaneId>,
) -> bool {
    let mut cleared = false;
    if let Some(prev_pid) = tab.mouse_hover_pane_id.remove(&client_id) {
        if let Some(pane) = tab.get_pane_with_id_mut(prev_pid) {
            pane.set_hover_position(None);
        }
        cleared = true;
    }
    let keeps_plugin_hover = plugin_to_keep.is_some()
        && tab.plugin_hover_pane_id.get(&client_id).copied() == plugin_to_keep;
    if keeps_plugin_hover {
        return cleared;
    }
    if let Some(prev_plugin_pid) = tab.plugin_hover_pane_id.remove(&client_id) {
        if let Some(pane) = tab.get_pane_with_id(prev_plugin_pid) {
            let _ = pane.mouse_event(
                &MouseEvent::new_buttonless_motion(Position::new(0, u16::MAX)),
                client_id,
            );
        }
        cleared = true;
    }
    cleared
}

/// The plugin panes (eg. a slot of a shared plugin) whose right clicks go to the plugin rather
/// than opening the pane's context menu.
static RIGHT_CLICK_PLUGINS: std::sync::Mutex<std::collections::BTreeSet<u32>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

pub fn set_plugin_right_clicks(plugin_id: u32, handled: bool) {
    if let Ok(mut plugins) = RIGHT_CLICK_PLUGINS.lock() {
        if handled {
            plugins.insert(plugin_id);
        } else {
            plugins.remove(&plugin_id);
        }
    }
}

fn plugin_handles_right_clicks(plugin_id: u32) -> bool {
    RIGHT_CLICK_PLUGINS
        .lock()
        .map(|plugins| plugins.contains(&plugin_id))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMenuRequest {
    pub kind: ContextMenuKind,
    pub pane_id: PaneId,
    pub is_floating: bool,
    pub position: Position,
    pub on_stack_titles: bool,
    /// on a detected path: the menu starts with what can be done with it
    pub on_detected_path: bool,
}

#[derive(Debug, Default, Clone)]
pub struct MouseEffect {
    pub state_changed: bool,
    pub leave_clipboard_message: bool,
    pub group_toggle: Option<PaneId>,
    pub group_add: Option<PaneId>,
    pub ungroup: bool,
    pub open_context_menu: Option<ContextMenuRequest>,
    pub run_actions: Option<Vec<Action>>,
    pub pane_resized: bool,
}

const CLICK_TIME_THRESHOLD_MS: u128 = 400;

pub const PANE_DRAWING_Z_INDEX: usize = usize::MAX;

#[derive(Debug, Clone, PartialEq)]
pub struct PaneDrawing {
    pub start: Position,
    pub end: Position,
    pub plugin: Option<Box<RunPluginOrAlias>>,
}

impl PaneDrawing {
    pub fn area(&self, viewport: &Viewport) -> Option<Viewport> {
        if viewport.cols == 0 || viewport.rows == 0 {
            return None;
        }
        let clamp_column = |column: usize| column.clamp(viewport.x, viewport.x + viewport.cols - 1);
        let clamp_line =
            |line: isize| (line.max(0) as usize).clamp(viewport.y, viewport.y + viewport.rows - 1);
        let (start_x, end_x) = (
            clamp_column(self.start.column()),
            clamp_column(self.end.column()),
        );
        let (start_y, end_y) = (clamp_line(self.start.line()), clamp_line(self.end.line()));
        Some(Viewport {
            x: start_x.min(end_x),
            y: start_y.min(end_y),
            cols: start_x.abs_diff(end_x) + 1,
            rows: start_y.abs_diff(end_y) + 1,
        })
    }
    pub fn pane_area(&self, viewport: &Viewport) -> Option<Viewport> {
        self.area(viewport)
            .filter(|area| area.cols >= MIN_TERMINAL_WIDTH && area.rows >= MIN_TERMINAL_HEIGHT)
    }
    pub fn action(self, area: &Viewport, tab_id: usize) -> Action {
        let coordinates = FloatingPaneCoordinates::default()
            .with_x_fixed(area.x)
            .with_y_fixed(area.y)
            .with_width_fixed(area.cols)
            .with_height_fixed(area.rows);
        match self.plugin {
            Some(plugin) => Action::NewFloatingPluginPane {
                plugin: *plugin,
                pane_name: None,
                skip_cache: false,
                cwd: None,
                coordinates: Some(coordinates),
                no_focus: false,
                tab_id: Some(tab_id),
            },
            None => Action::NewFloatingPane {
                command: None,
                pane_name: None,
                coordinates: Some(coordinates),
                near_current_pane: false,
                no_focus: false,
                tab_id: None,
            },
        }
    }
}

pub fn pane_drawing_outline(area: &Viewport, color: PaletteColor) -> Vec<CharacterChunk> {
    if area.cols < 2 || area.rows < 2 {
        return vec![];
    }
    let mut styles = RcCharacterStyles::reset();
    styles.update(|styles| {
        styles.bold = Some(AnsiCode::On);
        styles.foreground = Some(AnsiCode::from(color));
    });
    let character = |c: char| TerminalCharacter::new_singlewidth_styled(c, styles.clone());
    let horizontal_line = |left: char, right: char| {
        let mut line = Vec::with_capacity(area.cols);
        line.push(character(left));
        line.extend((0..area.cols - 2).map(|_| character('─')));
        line.push(character(right));
        line
    };
    let mut chunks = vec![
        CharacterChunk::new(horizontal_line('┌', '┐'), area.x, area.y),
        CharacterChunk::new(horizontal_line('└', '┘'), area.x, area.y + area.rows - 1),
    ];
    for line in area.y + 1..area.y + area.rows - 1 {
        chunks.push(CharacterChunk::new(vec![character('│')], area.x, line));
        chunks.push(CharacterChunk::new(
            vec![character('│')],
            area.x + area.cols - 1,
            line,
        ));
    }
    chunks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MousePressOwner {
    App(PaneId),
    Group,
    Swallow,
}

#[derive(Debug, Clone)]
pub struct MouseClickRecord {
    button: MouseButton,
    modifiers: BTreeSet<KeyModifier>,
    position: Position,
    time: Instant,
    count: u8,
}

impl MouseEffect {
    pub fn state_changed() -> Self {
        MouseEffect {
            state_changed: true,
            ..Default::default()
        }
    }
    pub fn pane_resized() -> Self {
        MouseEffect {
            state_changed: true,
            pane_resized: true,
            ..Default::default()
        }
    }
    pub fn leave_clipboard_message() -> Self {
        MouseEffect {
            leave_clipboard_message: true,
            ..Default::default()
        }
    }
    pub fn state_changed_and_leave_clipboard_message() -> Self {
        MouseEffect {
            state_changed: true,
            leave_clipboard_message: true,
            ..Default::default()
        }
    }
    pub fn group_toggle(pane_id: PaneId) -> Self {
        MouseEffect {
            state_changed: true,
            group_toggle: Some(pane_id),
            ..Default::default()
        }
    }
    pub fn group_add(pane_id: PaneId) -> Self {
        MouseEffect {
            state_changed: true,
            group_add: Some(pane_id),
            ..Default::default()
        }
    }
    pub fn ungroup() -> Self {
        MouseEffect {
            state_changed: true,
            ungroup: true,
            ..Default::default()
        }
    }
    pub fn open_context_menu(request: ContextMenuRequest) -> Self {
        MouseEffect {
            open_context_menu: Some(request),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum MouseAction {
    GroupToggle(PaneId),
    GroupAdd(PaneId),
    Ungroup,
    StartResize {
        pane_id: PaneId,
        edge: PaneEdge,
        is_floating: bool,
        position: Position,
    },
    ContinueResize {
        position: Position,
    },
    StopResize {
        position: Position,
    },
    FocusPane {
        pane_id: PaneId,
        position: Position,
    },
    FocusPaneAndClickThrough {
        pane_id: PaneId,
        position: Position,
        event: MouseEvent,
    },
    ShowFloatingPanesAndFocus {
        pane_id: PaneId,
        // (with `mouse_click_through`: the click, sent into the pane once it is focused)
        click_through: Option<MouseEvent>,
    },
    StartSelection {
        pane_id: PaneId,
        position: Position,
        modifiers: std::collections::BTreeSet<zellij_utils::data::KeyModifier>,
    },
    UpdateSelection {
        position: Position,
    },
    EndSelection {
        position: Position,
    },
    StartMovingFloatingPane {
        position: Position,
    },
    ContinueMovingFloatingPane {
        position: Position,
    },
    StopMovingFloatingPane {
        position: Position,
    },
    ScrollUp {
        pane_id: PaneId,
        lines: usize,
        app_first: bool,
        reports: usize,
    },
    ScrollDown {
        pane_id: PaneId,
        lines: usize,
        app_first: bool,
        reports: usize,
    },
    ScrollLeft {
        pane_id: PaneId,
        cols: usize,
        app_first: bool,
    },
    ScrollRight {
        pane_id: PaneId,
        cols: usize,
        app_first: bool,
    },
    PassWheelToApp {
        pane_id: PaneId,
        button: MouseButton,
    },
    ToggleFullscreen {
        pane_id: PaneId,
    },
    RunActions {
        pane_id: PaneId,
        actions: Vec<Action>,
    },
    ResizeScrollUp {
        pane_id: PaneId,
    },
    ResizeScrollDown {
        pane_id: PaneId,
    },
    ScrollToPreviousPrompt {
        pane_id: PaneId,
        app_first: bool,
    },
    ScrollToNextPrompt {
        pane_id: PaneId,
        app_first: bool,
    },
    UpdateHover {
        pane_id: Option<PaneId>,
        position: Option<Position>,
    },
    StartDrawingPane {
        pane_id: PaneId,
        position: Position,
        plugin: Option<Box<RunPluginOrAlias>>,
    },
    ContinueDrawingPane {
        position: Position,
    },
    StopDrawingPane {
        position: Position,
    },
    FocusOnHover {
        pane_id: PaneId,
        position: Position,
    },
    SendToTerminal {
        pane_id: PaneId,
        event: MouseEvent,
    },
    // a right click on a pane with selected text: copies it to the clipboard and clears the
    // selection (which shows that it was copied)
    CopySelection {
        pane_id: PaneId,
    },
    // a right click: pastes the clipboard (of the machine Zellij runs on) into the pane, at the
    // bottom of its scrollback (see the `pane_right_click` option)
    PasteClipboard {
        pane_id: PaneId,
    },
    // a right click: the menu of the detected path there (see the `path_detection` option), if
    // there is one, otherwise `otherwise` (the context menu, a paste, or the click sent to the
    // terminal)
    DetectedPathMenuOr {
        pane_id: PaneId,
        position: Position,
        otherwise: Box<MouseAction>,
    },
    FrameIntercepted {
        pane_id: PaneId,
    },
    OpenContextMenu {
        kind: ContextMenuKind,
        pane_id: PaneId,
        is_floating: bool,
        position: Position,
        on_stack_titles: bool,
    },
    ForwardRightClickToPlugin {
        pane_id: PaneId,
        position: Position,
    },
    // a click on the close button of the pane's frame
    ClosePane {
        pane_id: PaneId,
    },
    NoAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneResizeState {
    pub pane_id: PaneId,
    pub edge: PaneEdge,
    pub start_position: Position,
    pub start_geom: PaneGeom,
    pub is_floating: bool,
    // a corner of tiled panes: the panes across it kept in line with the pane (see
    // `MouseHandler::panes_across_corner`)
    pub across_corner: Option<(Option<PaneId>, Option<PaneId>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClickedPaneDetails {
    pane_id: PaneId,
    on_frame: bool,
    on_stack_titles: bool,
    frame_intercepted: bool,
    on_close_button: bool,
    edge: Option<PaneEdge>,
    is_floating: bool,
    terminal_wants_mouse: bool,
    is_unselectable_plugin: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct MouseEventContext {
    pane_id_at_position: Option<PaneId>,
    active_pane_id: Option<PaneId>,
    floating_visible: bool,
    pane_being_resized: bool,
    selecting_with_mouse: bool,
    pane_being_moved: bool,
    drawing_pane: bool,
    clicked_pane: Option<ClickedPaneDetails>,
    advanced_mouse_actions: bool,
    pinned_selectable: Option<PaneId>,
    pinned_unselectable: Option<PaneId>,
    focus_follows_mouse: bool,
    mouse_click_through: bool,
    mouse_scroll_resize: bool,
    passthrough_pane_id: Option<PaneId>,
    context_menu_enabled: bool,
    mousebinds: Arc<Mousebinds>,
    input_mode: InputMode,
    click_count: u8,
    press_owner: Option<MousePressOwner>,
    // (only looked up for right clicks)
    pane_at_position_has_selection: bool,
    pane_right_click: PaneRightClick,
}

fn edge_and_delta_to_strategies(
    edge: PaneEdge,
    delta_x: isize,
    delta_y: isize,
) -> Vec<ResizeStrategy> {
    use Direction::*;
    use Resize::*;

    match edge {
        PaneEdge::Left => {
            let resize = if delta_x < 0 { Increase } else { Decrease };
            vec![ResizeStrategy {
                resize,
                direction: Some(Left),
                invert_on_boundaries: false,
            }]
        },
        PaneEdge::Right => {
            let resize = if delta_x > 0 { Increase } else { Decrease };
            vec![ResizeStrategy {
                resize,
                direction: Some(Right),
                invert_on_boundaries: false,
            }]
        },
        PaneEdge::Top => {
            let resize = if delta_y < 0 { Increase } else { Decrease };
            vec![ResizeStrategy {
                resize,
                direction: Some(Up),
                invert_on_boundaries: false,
            }]
        },
        PaneEdge::Bottom => {
            let resize = if delta_y > 0 { Increase } else { Decrease };
            vec![ResizeStrategy {
                resize,
                direction: Some(Down),
                invert_on_boundaries: false,
            }]
        },
        PaneEdge::TopLeft => {
            let mut strategies = vec![];
            let resize_y = if delta_y < 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_y,
                direction: Some(Up),
                invert_on_boundaries: false,
            });
            let resize_x = if delta_x < 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_x,
                direction: Some(Left),
                invert_on_boundaries: false,
            });
            strategies
        },
        PaneEdge::TopRight => {
            let mut strategies = vec![];
            let resize_y = if delta_y < 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_y,
                direction: Some(Up),
                invert_on_boundaries: false,
            });
            let resize_x = if delta_x > 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_x,
                direction: Some(Right),
                invert_on_boundaries: false,
            });
            strategies
        },
        PaneEdge::BottomLeft => {
            let mut strategies = vec![];
            let resize_y = if delta_y > 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_y,
                direction: Some(Down),
                invert_on_boundaries: false,
            });
            let resize_x = if delta_x < 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_x,
                direction: Some(Left),
                invert_on_boundaries: false,
            });
            strategies
        },
        PaneEdge::BottomRight => {
            let mut strategies = vec![];
            let resize_y = if delta_y > 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_y,
                direction: Some(Down),
                invert_on_boundaries: false,
            });
            let resize_x = if delta_x > 0 { Increase } else { Decrease };
            strategies.push(ResizeStrategy {
                resize: resize_x,
                direction: Some(Right),
                invert_on_boundaries: false,
            });
            strategies
        },
    }
}

fn next_click_count(
    previous: Option<&MouseClickRecord>,
    button: MouseButton,
    modifiers: &BTreeSet<KeyModifier>,
    position: Position,
    now: Instant,
) -> u8 {
    match previous {
        Some(previous)
            if previous.button == button
                && &previous.modifiers == modifiers
                && previous.position == position
                && now.saturating_duration_since(previous.time).as_millis()
                    <= CLICK_TIME_THRESHOLD_MS
                && previous.count < 3 =>
        {
            previous.count + 1
        },
        _ => 1,
    }
}

pub struct MouseHandler;

/// A mouse gesture on a dock (see docs/DOCKS.md), held from the press to the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockMouseGesture {
    /// The border between a dock and the tabs dragged: resizes the dock. Where it meets the
    /// border of another dock across it (eg. the right dock's and the bottom dock's), that one
    /// is resized too (`also`: its side, its size at the start and the last one asked for).
    Resize {
        side: DockSide,
        start: Position,
        start_size: usize,
        last_size: usize,
        also: Option<(DockSide, usize, usize)>,
        /// where it meets a border between tiled panes (a T): that one moves along, across
        /// (the pane, its edge on that border, where the pointer was last)
        tiled: Option<(PaneId, PaneEdge, Position)>,
    },
    /// A docked pane dragged by its title: undocked as soon as it is pulled out of its dock (it
    /// then goes on being dragged, floating), or docked along another edge if let go on it; a
    /// click without moving focuses it.
    Drag {
        pane_id: PaneId,
        side: DockSide,
        start: Position,
    },
    /// The border between two docked panes dragged (`boundary`: the first's index along the
    /// dock, the second starting at `start_at`): moves it. Where it meets the dock's own border,
    /// the dock is resized too (`dock`: its size at the start, and the last one asked for).
    Split {
        side: DockSide,
        boundary: usize,
        start: Position,
        start_at: usize,
        last_at: usize,
        dock: Option<(usize, usize)>,
        /// where it meets the dock's border and a border between tiled panes across it (a
        /// cross): that one moves along too (see `Resize`)
        tiled: Option<(PaneId, PaneEdge, Position)>,
    },
    /// A docked pane pulled out of its dock, still dragged: waiting for the screen to undock it,
    /// to go on moving it as a floating pane.
    Undocking { pane_id: PaneId },
}

impl MouseHandler {
    /// Dock gestures come before the other mouse handling: dragging a dock's border resizes the
    /// dock, dragging a docked pane by its title undocks it. `None` if the event is not one.
    fn handle_dock_mouse_gesture(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<Option<MouseEffect>> {
        if let Some(gesture) = tab.dock_mouse_gesture {
            return match event.event_type {
                MouseEventType::Motion if event.left => {
                    match gesture {
                        DockMouseGesture::Drag {
                            pane_id,
                            side,
                            start,
                        } => {
                            return Self::pull_docked_pane(
                                tab,
                                pane_id,
                                side,
                                start,
                                event.position,
                                client_id,
                            )
                            .map(Some);
                        },
                        DockMouseGesture::Undocking { pane_id } => {
                            // (undocked: dragged on as a floating pane, from here)
                            if tab.floating_panes.get_pane(pane_id).is_some() {
                                // the screen placed it under the pointer as it was when it was
                                // pulled out, and the pointer went on moving while it undocked
                                // it (those motions are not the floating pane's): under the
                                // pointer again, so that it does not trail behind it
                                tab.place_floating_pane_under_pointer(
                                    &pane_id,
                                    event.position.column(),
                                    event.position.line().max(0) as usize,
                                )
                                .non_fatal();
                                if let Some(geom) = tab
                                    .floating_panes
                                    .get_pane(pane_id)
                                    .map(|pane| pane.position_and_size())
                                {
                                    tab.dock_mouse_gesture = None;
                                    tab.floating_panes
                                        .start_moving_pane_with_mouse(pane_id, event.position);
                                    tab.floating_drag_start = Some((pane_id, event.position, geom));
                                    tab.floating_overshoot = (0, 0);
                                    tab.floating_pushed.clear();
                                }
                            }
                            return Ok(Some(MouseEffect::state_changed()));
                        },
                        DockMouseGesture::Split {
                            side,
                            boundary,
                            start,
                            start_at,
                            last_at,
                            dock,
                            tiled,
                        } => {
                            let tiled = tiled
                                .map(|tiled| Self::move_tiled_border(tab, tiled, event.position));
                            let delta = if side.is_vertical() {
                                event.position.line() as isize - start.line() as isize
                            } else {
                                event.position.column() as isize - start.column() as isize
                            };
                            let at = (start_at as isize + delta).max(0) as usize;
                            if at != last_at {
                                let _ =
                                    tab.senders
                                        .send_to_screen(ScreenInstruction::ResizeDockSplit(
                                            side, boundary, at,
                                        ));
                            }
                            let dock = dock.map(|(start_size, last_size)| {
                                let size = Self::dragged_dock_size(
                                    side,
                                    start,
                                    start_size,
                                    event.position,
                                );
                                if size != last_size {
                                    let _ = tab
                                        .senders
                                        .send_to_screen(ScreenInstruction::ResizeDock(side, size));
                                }
                                (start_size, size)
                            });
                            tab.dock_mouse_gesture = Some(DockMouseGesture::Split {
                                side,
                                boundary,
                                start,
                                start_at,
                                last_at: at,
                                dock,
                                tiled,
                            });
                            return Ok(Some(MouseEffect::default()));
                        },
                        DockMouseGesture::Resize { .. } => {},
                    }
                    if let DockMouseGesture::Resize {
                        side,
                        start,
                        start_size,
                        last_size,
                        also,
                        tiled,
                    } = gesture
                    {
                        let tiled =
                            tiled.map(|tiled| Self::move_tiled_border(tab, tiled, event.position));
                        let size = Self::dragged_dock_size(side, start, start_size, event.position);
                        if size != last_size {
                            let _ = tab
                                .senders
                                .send_to_screen(ScreenInstruction::ResizeDock(side, size));
                        }
                        let also = also.map(|(other, other_start, other_last)| {
                            let other_size =
                                Self::dragged_dock_size(other, start, other_start, event.position);
                            if other_size != other_last {
                                let _ = tab.senders.send_to_screen(ScreenInstruction::ResizeDock(
                                    other, other_size,
                                ));
                            }
                            (other, other_start, other_size)
                        });
                        tab.dock_mouse_gesture = Some(DockMouseGesture::Resize {
                            side,
                            start,
                            start_size,
                            last_size: size,
                            also,
                            tiled,
                        });
                    }
                    Ok(Some(MouseEffect::default()))
                },
                MouseEventType::Release => {
                    tab.dock_mouse_gesture = None;
                    match gesture {
                        DockMouseGesture::Resize { .. }
                        | DockMouseGesture::Split { .. }
                        | DockMouseGesture::Undocking { .. } => {
                            Ok(Some(MouseEffect::state_changed()))
                        },
                        DockMouseGesture::Drag {
                            pane_id,
                            side,
                            start,
                        } => Self::drop_docked_pane(
                            tab,
                            pane_id,
                            side,
                            start,
                            event.position,
                            client_id,
                        )
                        .map(Some),
                    }
                },
                MouseEventType::Motion => Ok(Some(MouseEffect::default())),
                _ => {
                    tab.dock_mouse_gesture = None;
                    Ok(None)
                },
            };
        }
        let is_plain_left_press = event.event_type == MouseEventType::Press
            && event.left
            && !event.alt
            && !event.ctrl
            && !event.shift;
        if !is_plain_left_press || !tab.tiled_panes.has_docks() {
            return Ok(None);
        }
        if tab.floating_panes.panes_are_visible()
            && tab
                .floating_panes
                .get_pane_id_at(&event.position, false)
                .ok()
                .flatten()
                .is_some()
        {
            return Ok(None);
        }
        match Self::dock_gesture_at(tab, &event.position) {
            Some(gesture) => {
                tab.dock_mouse_gesture = Some(gesture);
                Ok(Some(MouseEffect::state_changed()))
            },
            None => Ok(None),
        }
    }

    /// Moving a tiled pane by its title (see tiled_drag.rs): pressed there it is focused, then
    /// it follows the pointer and goes where it is let go. `None` if the event is not part of it.
    fn handle_tiled_drag_gesture(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Option<MouseEffect> {
        let is_press = event.event_type == MouseEventType::Press
            && (event.left || event.right || event.middle);
        if is_press {
            // (the panes still going to their places from the last one get there first)
            tab.finish_layout_animation();
        }
        if let Some(drag) = tab.tiled_drag.as_ref() {
            if drag.client_id == client_id {
                match event.event_type {
                    MouseEventType::Motion if event.left => {
                        tab.move_tiled_drag(event.position);
                        return Some(MouseEffect::state_changed());
                    },
                    MouseEventType::Release => {
                        tab.drop_tiled_drag(event.position);
                        return Some(MouseEffect::state_changed());
                    },
                    MouseEventType::Motion => return Some(MouseEffect::default()),
                    _ => tab.cancel_tiled_drag(),
                }
            }
        }
        let is_plain_left_press = is_press
            && event.left
            && !event.right
            && !event.middle
            && !event.alt
            && !event.ctrl
            && !event.shift;
        if !is_plain_left_press {
            return None;
        }
        let pane_id = tab.tiled_pane_title_at(&event.position, client_id)?;
        tab.press_tiled_pane_title(pane_id, event.position, client_id);
        Some(MouseEffect::state_changed())
    }

    /// The dock gesture a press at `position` starts, if any: on a docked pane's title (but its
    /// border), dragging it; on the frame between a dock and the tabs, resizing the dock. A
    /// bottom dock's title row is also its border: the middle third of it is the title.
    fn dock_gesture_at(tab: &Tab, position: &Position) -> Option<DockMouseGesture> {
        if position.line() < 0 {
            return None;
        }
        let (line, column) = (position.line() as usize, position.column());
        let (pane_id, pane) = tab
            .tiled_panes
            .get_panes()
            .find(|(_, pane)| pane.contains(position))
            .map(|(pane_id, pane)| (*pane_id, pane))?;
        let on_frame = pane.position_is_on_frame(position);
        for side in DockSide::ALL {
            let (Some(rect), Some(size)) = (
                tab.tiled_panes.dock_rect(side),
                tab.tiled_panes.dock_size(side),
            ) else {
                continue;
            };
            let in_rows = line >= rect.y && line < rect.y + rect.rows;
            let in_cols = column >= rect.x && column < rect.x + rect.cols;
            // the dock's own border line (where its separator is drawn), or the frame of the pane
            // next to it
            let on_border = match side {
                DockSide::Right => {
                    in_rows && (column == rect.x || (on_frame && column + 1 == rect.x))
                },
                DockSide::Left => {
                    in_rows
                        && (column + 1 == rect.x + rect.cols
                            || (on_frame && column == rect.x + rect.cols))
                },
                DockSide::Bottom => in_cols && (line == rect.y || (on_frame && line + 1 == rect.y)),
            };
            // the border between two of its panes (and where it meets the dock's border: both)
            if let Some((boundary, start_at)) =
                Self::dock_split_at(tab, side, &rect, line, column, on_border)
            {
                return Some(DockMouseGesture::Split {
                    side,
                    boundary,
                    start: *position,
                    start_at,
                    last_at: start_at,
                    dock: on_border.then_some((size, size)),
                    tiled: on_border
                        .then(|| Self::tiled_border_across_dock(tab, side, &rect, line, column))
                        .flatten()
                        .map(|(pane_id, edge)| (pane_id, edge, *position)),
                });
            }
            if pane.docked() == Some(side) && !pane.is_dock_placeholder() && line == pane.y() {
                let on_title = match side {
                    DockSide::Bottom => {
                        let third = pane.cols() / 3;
                        column >= pane.x() + third && column < pane.x() + pane.cols() - third
                    },
                    _ => !on_border,
                };
                if on_title {
                    return Some(DockMouseGesture::Drag {
                        pane_id,
                        side,
                        start: *position,
                    });
                }
            }
            if on_border {
                // (where the border of a dock across this one meets it: that one too)
                let also = DockSide::ALL
                    .into_iter()
                    .filter(|other| other.is_vertical() != side.is_vertical())
                    .find_map(|other| {
                        let size = tab.tiled_panes.dock_size(other)?;
                        Self::near_dock_border(tab, other, line, column)
                            .then_some((other, size, size))
                    });
                return Some(DockMouseGesture::Resize {
                    side,
                    start: *position,
                    start_size: size,
                    last_size: size,
                    also,
                    tiled: Self::tiled_border_across_dock(tab, side, &rect, line, column)
                        .map(|(pane_id, edge)| (pane_id, edge, *position)),
                });
            }
        }
        None
    }

    /// A border between tiled panes moved along with a dock's (`tiled`: the pane before it, its
    /// edge on it, where the pointer was last), by as much as the pointer went across it.
    fn move_tiled_border(
        tab: &mut Tab,
        (pane_id, edge, last): (PaneId, PaneEdge, Position),
        position: Position,
    ) -> (PaneId, PaneEdge, Position) {
        let (dx, dy) = match edge {
            PaneEdge::Right | PaneEdge::Left => {
                (position.column() as isize - last.column() as isize, 0)
            },
            _ => (0, position.line() - last.line()),
        };
        if (dx, dy) == (0, 0) || !tab.tiled_panes.panes_contain(&pane_id) {
            return (pane_id, edge, last);
        }
        let strategies = edge_and_delta_to_strategies(edge, dx, dy);
        Self::resize_tiled_pane_with_strategies(
            tab,
            pane_id,
            &strategies,
            (dx.abs() as f64, dy.abs() as f64),
        )
        .non_fatal();
        tab.set_force_render();
        (pane_id, edge, position)
    }

    /// The border between two tiled panes that meets the border of the dock along `side` (at
    /// `rect`) at (`line`, `column`), or a cell from it: the pane before it and its edge on it
    /// (the bottom of the upper pane, for a side dock; the right of the left one, for the bottom
    /// dock).
    fn tiled_border_across_dock(
        tab: &Tab,
        side: DockSide,
        rect: &Viewport,
        line: usize,
        column: usize,
    ) -> Option<(PaneId, PaneEdge)> {
        let area = tab.tiled_panes.viewport_with_docks();
        tab.tiled_panes
            .get_panes()
            .filter(|(_, pane)| {
                pane.docked().is_none() && !pane.is_dock_placeholder() && pane.selectable()
            })
            .find_map(|(pane_id, pane)| {
                let geom = pane.position_and_size();
                let (x, y) = (geom.x, geom.y);
                let (right, bottom) = (x + geom.cols.as_usize(), y + geom.rows.as_usize());
                // (its border's row or column, or the title row of the pane past it)
                let on = |last: usize, at: usize| at == last || at == last + 1;
                match side {
                    DockSide::Left | DockSide::Right => {
                        let next_to_dock = match side {
                            DockSide::Left => x.abs_diff(rect.x + rect.cols) <= 1,
                            _ => right.abs_diff(rect.x) <= 1,
                        };
                        (next_to_dock && bottom < area.y + area.rows && on(bottom - 1, line))
                            .then_some((*pane_id, PaneEdge::Bottom))
                    },
                    DockSide::Bottom => (bottom.abs_diff(rect.y) <= 1
                        && right < area.x + area.cols
                        && on(right - 1, column))
                    .then_some((*pane_id, PaneEdge::Right)),
                }
            })
    }

    /// Whether (`line`, `column`) is on the border of the dock along `side`, or a cell from it:
    /// the line its separator is drawn on, or the frame line of the panes next to it.
    fn near_dock_border(tab: &Tab, side: DockSide, line: usize, column: usize) -> bool {
        let Some(rect) = tab.tiled_panes.dock_rect(side) else {
            return false;
        };
        let near = |a: usize, b: usize| a.abs_diff(b) <= 1;
        match side {
            DockSide::Right => {
                line >= rect.y && line < rect.y + rect.rows && near(column + 1, rect.x)
            },
            DockSide::Left => {
                line >= rect.y && line < rect.y + rect.rows && near(column, rect.x + rect.cols)
            },
            DockSide::Bottom => {
                column + 1 >= rect.x && column <= rect.x + rect.cols && near(line + 1, rect.y)
            },
        }
    }

    /// The border between two panes docked along `side` at (`line`, `column`), if there is one:
    /// the first's index along the dock, and where the second starts. It is the first's last row
    /// (or column, for the bottom dock), across the dock or on its border (`on_border`: there the
    /// second's first row, its title, is taken too, the two looking like one junction).
    fn dock_split_at(
        tab: &Tab,
        side: DockSide,
        rect: &Viewport,
        line: usize,
        column: usize,
        on_border: bool,
    ) -> Option<(usize, usize)> {
        let ids = tab.tiled_panes.dock_pane_ids(side);
        for (index, pair) in ids.windows(2).enumerate() {
            let first = tab.tiled_panes.get_pane(pair[0])?;
            let (end, at, across) = if side.is_vertical() {
                let end = first.y() + first.rows().saturating_sub(1);
                (end, line, column >= rect.x && column < rect.x + rect.cols)
            } else {
                let end = first.x() + first.cols().saturating_sub(1);
                (end, column, line > rect.y && line < rect.y + rect.rows)
            };
            if (at == end && (across || on_border)) || (on_border && at == end + 1) {
                return Some((index, end + 1));
            }
        }
        None
    }

    /// A docked pane dragged by its title from `start`, the pointer now at `position`: undocked as
    /// soon as it is pulled out of its dock (two columns past its border, or a row above a bottom
    /// dock), floating under the pointer.
    ///
    /// A floating pane dragged against an edge is docked with the pointer where it was, which
    /// can be outside the dock (eg. the pointer on the left end of a wide pane pushed into the
    /// right edge): it is pulled out only once the pointer goes as far again away from the edge,
    /// rather than at the next move (towards the edge), which would undock it right away.
    fn pull_docked_pane(
        tab: &mut Tab,
        pane_id: PaneId,
        side: DockSide,
        start: Position,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let is_docked = tab
            .tiled_panes
            .get_pane(pane_id)
            .map_or(false, |pane| pane.docked().is_some());
        // (not docked yet, eg. just pushed into the dock while dragged)
        let Some(rect) = tab.tiled_panes.dock_rect(side).filter(|_| is_docked) else {
            return Ok(MouseEffect::default());
        };
        let (line, column) = (position.line(), position.column());
        if Self::pulled_out_of_dock(rect, side, start, position) {
            let _ = tab.senders.send_to_screen(ScreenInstruction::UndockPaneAt(
                pane_id,
                column,
                line.max(0) as usize,
                client_id,
            ));
            tab.dock_mouse_gesture = Some(DockMouseGesture::Undocking { pane_id });
            return Ok(MouseEffect::state_changed());
        }
        // dragged along its dock: it goes where the pointer is among the others
        let ids = tab.tiled_panes.dock_pane_ids(side);
        if ids.len() > 1 {
            let index = Self::dock_index_at(tab, side, &position, Some(pane_id));
            if ids.iter().position(|id| *id == pane_id) != Some(index) {
                let _ = tab
                    .senders
                    .send_to_screen(ScreenInstruction::MoveInDock(pane_id, index));
                return Ok(MouseEffect::state_changed());
            }
        }
        Ok(MouseEffect::default())
    }

    /// Where among the panes docked along `side` (but `dragged`) a pane let go at `position`
    /// goes: before the first whose middle is past the pointer.
    pub(super) fn dock_index_at(
        tab: &Tab,
        side: DockSide,
        position: &Position,
        dragged: Option<PaneId>,
    ) -> usize {
        let along = if side.is_vertical() {
            position.line().max(0) as usize
        } else {
            position.column()
        };
        tab.tiled_panes
            .dock_pane_ids(side)
            .into_iter()
            .filter(|id| Some(*id) != dragged)
            .filter_map(|id| tab.tiled_panes.get_pane(id))
            .filter(|pane| {
                let middle = if side.is_vertical() {
                    pane.y() + pane.rows() / 2
                } else {
                    pane.x() + pane.cols() / 2
                };
                middle <= along
            })
            .count()
    }
    /// Docks a dragged pane along `side`: next to the panes docked there already, on the side of
    /// them the pointer is on.
    fn send_dock_pane(
        tab: &Tab,
        side: DockSide,
        pane_id: PaneId,
        position: &Position,
        client_id: ClientId,
    ) {
        let has_dock = tab.tiled_panes.dock_rect(side).is_some();
        let instruction = if has_dock {
            let index = Self::dock_index_at(tab, side, position, Some(pane_id));
            ScreenInstruction::DockPaneAt(side, pane_id, index, client_id)
        } else {
            ScreenInstruction::DockPane(side, Some(pane_id), client_id, None)
        };
        let _ = tab.senders.send_to_screen(instruction);
    }
    /// The size of a dock whose border was dragged from `start` to `position`.
    fn dragged_dock_size(
        side: DockSide,
        start: Position,
        start_size: usize,
        position: Position,
    ) -> usize {
        let delta = match side {
            DockSide::Left => position.column() as isize - start.column() as isize,
            DockSide::Right => start.column() as isize - position.column() as isize,
            DockSide::Bottom => (start.line() - position.line()) as isize,
        };
        (start_size as isize + delta).max(1) as usize
    }

    /// Whether a docked pane dragged from `start` to `position` is pulled out of its dock (`rect`,
    /// along `side`): two columns past its border, or a row above a bottom dock - and as far
    /// again from the edge as where it was docked, when that was outside the dock (see
    /// `pull_docked_pane`).
    fn pulled_out_of_dock(
        rect: Viewport,
        side: DockSide,
        start: Position,
        position: Position,
    ) -> bool {
        let (line, column) = (position.line(), position.column());
        match side {
            DockSide::Right => column + 2 <= rect.x.min(start.column()),
            DockSide::Left => column >= (rect.x + rect.cols + 1).max(start.column() + 2),
            DockSide::Bottom => line + 1 < (rect.y as isize).min(start.line()),
        }
    }

    /// A docked pane dragged by its title and let go at `position`: docked along another edge
    /// if let go on it, undocked if pulled out of its dock (see `pulled_out_of_dock`), focused if
    /// it wasn't moved.
    fn drop_docked_pane(
        tab: &mut Tab,
        pane_id: PaneId,
        side: DockSide,
        start: Position,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        if position == start {
            if tab.tiled_panes.panes_contain(&pane_id) {
                tab.tiled_panes.focus_pane(pane_id, client_id);
                tab.set_pane_active_at(pane_id);
            }
            return Ok(MouseEffect::state_changed());
        }
        if let Some(edge_side) = Self::dock_edge_at(tab, &position) {
            if edge_side != side {
                Self::send_dock_pane(tab, edge_side, pane_id, &position, client_id);
            }
            return Ok(MouseEffect::state_changed());
        }
        // (let go short of that, eg. right after it was pushed into the dock, it stays docked)
        let pulled_out = tab.tiled_panes.dock_rect(side).map_or(true, |rect| {
            Self::pulled_out_of_dock(rect, side, start, position)
        });
        if pulled_out {
            let _ = tab.senders.send_to_screen(ScreenInstruction::UndockPaneAt(
                pane_id,
                position.column(),
                position.line().max(0) as usize,
                client_id,
            ));
        }
        Ok(MouseEffect::state_changed())
    }
}

impl MouseHandler {
    pub(crate) fn handle_mouse_event(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
        mousebinds: Arc<Mousebinds>,
    ) -> Result<MouseEffect> {
        let gesture_was_held = tab.tab_wide_mouse_gesture_is_held();
        let guest_modal_hover_changed = Self::update_guest_modal_hover(tab, event, client_id)?;
        let effect = match Self::intercept_guest_modal_mouse_event(tab, event, client_id)? {
            Some(effect) => effect,
            None => {
                let mut effect = Self::handle_mouse_event_outside_guest_modal(
                    tab,
                    event,
                    client_id,
                    passthrough_pane_id,
                    mousebinds,
                )?;
                effect.state_changed |= guest_modal_hover_changed;
                effect
            },
        };
        match (gesture_was_held, tab.tab_wide_mouse_gesture_is_held()) {
            (false, true) => tab.mouse_gesture_owner = Some(client_id),
            (_, false) => tab.mouse_gesture_owner = None,
            (true, true) => {},
        }
        Ok(effect)
    }

    fn handle_mouse_event_outside_guest_modal(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
        mousebinds: Arc<Mousebinds>,
    ) -> Result<MouseEffect> {
        Self::forget_unfinished_pane_drawing(tab, event, client_id);
        if let Some(effect) = Self::handle_dock_mouse_gesture(tab, event, client_id)? {
            return Ok(effect);
        }
        if let Some(effect) = Self::handle_tiled_drag_gesture(tab, event, client_id) {
            return Ok(effect);
        }
        let click_count = Self::count_click(tab, event, client_id);
        let mut context =
            Self::gather_mouse_event_context(tab, event, client_id, passthrough_pane_id)?;
        context.mousebinds = mousebinds;
        context.input_mode = tab.get_client_input_mode(client_id).unwrap_or_default();
        context.click_count = click_count;
        context.press_owner = tab.mouse_press_owner.get(&client_id).copied();
        let action = Self::determine_mouse_action(event, &context)?;
        Self::record_press_owner(tab, event, &action, client_id);
        let double_clicked_plugin = Self::double_clicked_plugin(event, &action, &context);
        let effect = Self::execute_mouse_action(tab, action, event, client_id)?;
        if let Some(pane_id) = double_clicked_plugin {
            if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                let relative_position = pane.relative_position(&event.position);
                pane.mouse_double_click(&relative_position, client_id);
            }
        }
        Ok(effect)
    }

    fn forget_unfinished_pane_drawing(tab: &mut Tab, event: &MouseEvent, client_id: ClientId) {
        let is_button_press = event.event_type == MouseEventType::Press
            && (event.left || event.right || event.middle);
        if is_button_press && tab.pane_drawings.remove(&client_id).is_some() {
            tab.set_force_render();
        }
    }

    fn count_click(tab: &mut Tab, event: &MouseEvent, client_id: ClientId) -> u8 {
        if event.event_type != MouseEventType::Press {
            return 1;
        }
        let Some(button) = mouse_button_of_event(event) else {
            return 1;
        };
        if button.is_wheel() {
            return 1;
        }
        let modifiers = mouse_modifiers_of_event(event);
        let now = Instant::now();
        let count = next_click_count(
            tab.mouse_click_tracker.get(&client_id),
            button,
            &modifiers,
            event.position,
            now,
        );
        tab.mouse_click_tracker.insert(
            client_id,
            MouseClickRecord {
                button,
                modifiers,
                position: event.position,
                time: now,
                count,
            },
        );
        count
    }

    fn record_press_owner(
        tab: &mut Tab,
        event: &MouseEvent,
        action: &MouseAction,
        client_id: ClientId,
    ) {
        let is_button_press = event.event_type == MouseEventType::Press
            && (event.left || event.right || event.middle)
            && !(event.wheel_up || event.wheel_down || event.wheel_left || event.wheel_right);
        if is_button_press {
            let owner = match action {
                MouseAction::SendToTerminal { pane_id, .. }
                | MouseAction::FocusPaneAndClickThrough { pane_id, .. }
                | MouseAction::ShowFloatingPanesAndFocus {
                    pane_id,
                    click_through: Some(_),
                } => Some(MousePressOwner::App(*pane_id)),
                MouseAction::GroupToggle(_) => Some(MousePressOwner::Group),
                MouseAction::StartSelection { .. }
                | MouseAction::StartResize { .. }
                | MouseAction::StartMovingFloatingPane { .. }
                | MouseAction::FocusPane { .. }
                | MouseAction::ShowFloatingPanesAndFocus { .. }
                | MouseAction::ContinueResize { .. }
                | MouseAction::StopResize { .. }
                | MouseAction::UpdateSelection { .. }
                | MouseAction::EndSelection { .. }
                | MouseAction::ContinueMovingFloatingPane { .. }
                | MouseAction::StopMovingFloatingPane { .. }
                | MouseAction::StartDrawingPane { .. }
                | MouseAction::ContinueDrawingPane { .. }
                | MouseAction::StopDrawingPane { .. } => None,
                _ => Some(MousePressOwner::Swallow),
            };
            match owner {
                Some(owner) => {
                    tab.mouse_press_owner.insert(client_id, owner);
                },
                None => {
                    tab.mouse_press_owner.remove(&client_id);
                },
            }
        } else if event.event_type == MouseEventType::Release {
            tab.mouse_press_owner.remove(&client_id);
        }
    }

    fn double_clicked_plugin(
        event: &MouseEvent,
        action: &MouseAction,
        ctx: &MouseEventContext,
    ) -> Option<PaneId> {
        if ctx.click_count != 2
            || event.event_type != MouseEventType::Press
            || !event.left
            || mouse_button_of_event(event) != Some(MouseButton::Left)
        {
            return None;
        }
        let pane_id = ctx.pane_id_at_position?;
        if !matches!(pane_id, PaneId::Plugin(_)) {
            return None;
        }
        match action {
            MouseAction::StartSelection { pane_id: id, .. } if *id == pane_id => Some(pane_id),
            MouseAction::FocusPane { pane_id: id, .. }
            | MouseAction::FocusPaneAndClickThrough { pane_id: id, .. }
                if *id == pane_id =>
            {
                Some(pane_id)
            },
            _ => None,
        }
    }

    fn intercept_guest_modal_mouse_event(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<Option<MouseEffect>> {
        let pane_id = match Self::guest_modal_pane_at(tab, event, client_id)? {
            Some(pane_id) => pane_id,
            None => return Ok(None),
        };
        let is_left_press = event.event_type == MouseEventType::Press && event.left;
        let is_left_release = event.event_type == MouseEventType::Release && event.left;
        if is_left_press {
            if tab.get_active_pane_id(client_id) != Some(pane_id) {
                tab.mouse_press_owner
                    .insert(client_id, MousePressOwner::Swallow);
                return Self::execute_focus_pane(tab, event, true, client_id).map(Some);
            }
            tab.mouse_press_owner.remove(&client_id);
        }
        let press_started_elsewhere =
            is_left_release && tab.mouse_press_owner.remove(&client_id).is_some();
        let hit_option = if is_left_release && !press_started_elsewhere {
            Self::guest_modal_option_at(tab, pane_id, event, client_id)
        } else {
            None
        };
        if let Some(option) = hit_option {
            let outcome = match option {
                0 => GuestModalOutcome::Zoom,
                _ => GuestModalOutcome::Descend,
            };
            let _ = tab
                .senders
                .send_to_screen(ScreenInstruction::GuestModalChoice {
                    client_id,
                    pane_id,
                    outcome,
                });
        }
        Ok(Some(MouseEffect::state_changed()))
    }

    fn guest_modal_pane_at(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<Option<PaneId>> {
        let pane_id = Self::get_pane_at(tab, &event.position, false)?.map(|pane| pane.pid());
        Ok(pane_id.filter(|pane_id| tab.pane_has_guest_modal_for_client(*pane_id, client_id)))
    }

    fn update_guest_modal_hover(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<bool> {
        if event.event_type != MouseEventType::Motion {
            return Ok(false);
        }
        let hovered = Self::guest_modal_pane_at(tab, event, client_id)?.and_then(|pane_id| {
            Self::guest_modal_option_at(tab, pane_id, event, client_id)
                .map(|option| (pane_id, option))
        });
        Ok(tab.set_guest_modal_hover_for_client(client_id, hovered))
    }

    fn guest_modal_option_at(
        tab: &Tab,
        pane_id: PaneId,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Option<usize> {
        let pane = tab.get_pane_with_id(pane_id)?;
        if pane.position_is_on_frame(&event.position) {
            return None;
        }
        let relative_position = pane.relative_position(&event.position);
        let row = usize::try_from(relative_position.line()).ok()?;
        crate::panes::nested_session_modal::guest_modal_option_at_content_position(
            pane.get_content_rows(),
            pane.get_content_columns(),
            row,
            relative_position.column(),
            &tab.style,
            &pane.guest_session_name().unwrap_or_default(),
            pane.guest_modal_selection(client_id).unwrap_or(0),
            &pane.guest_modal_shortcuts(),
        )
    }

    fn gather_mouse_event_context(
        tab: &mut Tab,
        event: &MouseEvent,
        client_id: ClientId,
        passthrough_pane_id: Option<PaneId>,
    ) -> Result<MouseEventContext> {
        let err_context = || format!("failed to gather context for event {event:?}");

        Self::forget_selection_in_missing_pane(tab);
        let pane_id_at_position = Self::get_pane_at(tab, &event.position, false)
            .with_context(err_context)?
            .map(|p| p.pid());
        let active_pane_id = tab.get_active_pane_id(client_id);
        let floating_visible = tab.floating_panes.panes_are_visible();

        let clicked_pane = pane_id_at_position.and_then(|id| {
            Self::gather_clicked_pane_details(
                tab,
                id,
                &event.position,
                active_pane_id,
                event,
                client_id,
            )
        });

        let (pinned_selectable, pinned_unselectable) = if !floating_visible {
            let selectable = tab
                .floating_panes
                .get_pinned_pane_id_at(&event.position, true)
                .ok()
                .flatten();
            let unselectable = tab
                .floating_panes
                .get_pinned_pane_id_at(&event.position, false)
                .ok()
                .flatten();
            (selectable, unselectable)
        } else {
            (None, None)
        };

        let pane_at_position_has_selection = event.right
            && event.event_type == MouseEventType::Press
            && pane_id_at_position
                .and_then(|pane_id| tab.get_pane_with_id(pane_id))
                .and_then(|pane| pane.get_selected_text(client_id))
                .map_or(false, |text| !text.is_empty());

        Ok(MouseEventContext {
            pane_at_position_has_selection,
            pane_right_click: tab
                .pane_right_click_override
                .unwrap_or_else(pane_right_click),
            pane_id_at_position,
            active_pane_id,
            floating_visible,
            pane_being_resized: tab.pane_being_resized_with_mouse.is_some(),
            selecting_with_mouse: tab.selecting_with_mouse_in_pane.is_some(),
            pane_being_moved: tab.floating_panes.pane_is_being_moved_with_mouse(),
            drawing_pane: tab.pane_drawings.contains_key(&client_id),
            clicked_pane,
            advanced_mouse_actions: tab.advanced_mouse_actions,
            pinned_selectable,
            pinned_unselectable,
            focus_follows_mouse: tab.focus_follows_mouse,
            mouse_click_through: tab.mouse_click_through,
            mouse_scroll_resize: tab.mouse_scroll_resize,
            passthrough_pane_id,
            context_menu_enabled: tab.context_menu_enabled,
            mousebinds: Arc::new(Mousebinds::default()),
            input_mode: InputMode::default(),
            click_count: 1,
            press_owner: None,
        })
    }

    fn gather_clicked_pane_details(
        tab: &mut Tab,
        pane_id: PaneId,
        position: &Position,
        active_pane_id: Option<PaneId>,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Option<ClickedPaneDetails> {
        let is_floating = tab.floating_panes.panes_contain(&pane_id);
        let is_hidden_stack_list_member = tab.pane_is_hidden_stack_list_member(&pane_id);
        let on_stack_titles = tab.position_is_on_stack_list_titles(pane_id, position);
        let pane = Self::get_pane_at(tab, position, false).ok()??;

        let on_frame = !is_hidden_stack_list_member && pane.position_is_on_frame(position);
        let on_close_button = on_frame
            && event.left
            && event.event_type == MouseEventType::Press
            && pane.clicked_on_close_button(position, client_id);
        let frame_intercepted = on_frame
            && event.event_type == MouseEventType::Press
            && pane.position_is_on_pin_button(position, client_id);
        let is_unselectable_plugin = matches!(pane.pid(), PaneId::Plugin(_)) && !pane.selectable();
        let edge = if on_frame {
            pane.get_edge_at_position(position)
        } else {
            None
        };
        let terminal_wants_mouse = if event.shift {
            false
        } else if Some(pane_id) == active_pane_id {
            let relative_position = pane.relative_position(position);
            pane.mouse_left_click(&relative_position, false).is_some()
        } else {
            false
        };

        Some(ClickedPaneDetails {
            pane_id,
            on_frame,
            on_stack_titles,
            frame_intercepted,
            on_close_button,
            edge,
            is_floating,
            terminal_wants_mouse,
            is_unselectable_plugin,
        })
    }

    fn corner_edge_directions(edge: PaneEdge) -> Option<(Direction, Direction)> {
        match edge {
            PaneEdge::TopLeft => Some((Direction::Up, Direction::Left)),
            PaneEdge::TopRight => Some((Direction::Up, Direction::Right)),
            PaneEdge::BottomLeft => Some((Direction::Down, Direction::Left)),
            PaneEdge::BottomRight => Some((Direction::Down, Direction::Right)),
            _ => None,
        }
    }

    /// Which edge of tiled pane `pane_id` a press at `position` is on: one side (eg. its bottom,
    /// so that dragging it moves only that border, however the pointer wavers), or a corner
    /// where two of its sides meet, or where the border of a pane across one of its sides meets
    /// it (a T: both borders move). Inside the pane (eg. a Ctrl drag): `quadrant`, the corner of
    /// the quarter it was pressed in.
    fn tiled_edge_at(
        tab: &Tab,
        pane_id: PaneId,
        quadrant: PaneEdge,
        position: &Position,
    ) -> PaneEdge {
        let Some(geom) = tab
            .tiled_panes
            .get_pane(pane_id)
            .map(|pane| pane.position_and_size())
        else {
            return quadrant;
        };
        let (Ok(line), column) = (usize::try_from(position.line()), position.column()) else {
            return quadrant;
        };
        let (x, y) = (geom.x, geom.y);
        let (right, bottom) = (x + geom.cols.as_usize() - 1, y + geom.rows.as_usize() - 1);
        let on_left = column == x;
        let on_right = column == right;
        let on_top = line == y;
        let on_bottom = line == bottom;
        let corner = |top: bool, left: bool| match (top, left) {
            (true, true) => PaneEdge::TopLeft,
            (true, false) => PaneEdge::TopRight,
            (false, true) => PaneEdge::BottomLeft,
            (false, false) => PaneEdge::BottomRight,
        };
        match (on_top || on_bottom, on_left || on_right) {
            (true, true) => corner(on_top, on_left),
            (false, false) => quadrant,
            (true, false) => {
                // (the side of a pane across meets it here: a T)
                let meets = tab.tiled_panes.get_panes().any(|(id, pane)| {
                    let other = pane.position_and_size();
                    let across = if on_bottom {
                        other.y == bottom + 1
                    } else {
                        other.y + other.rows.as_usize() == y
                    };
                    let other_right = other.x + other.cols.as_usize() - 1;
                    *id != pane_id && across && (other_right == column || other.x == column)
                });
                match (meets, on_bottom) {
                    (true, _) => corner(on_top, column < x + geom.cols.as_usize() / 2),
                    (false, true) => PaneEdge::Bottom,
                    (false, false) => PaneEdge::Top,
                }
            },
            (false, true) => {
                let meets = tab.tiled_panes.get_panes().any(|(id, pane)| {
                    let other = pane.position_and_size();
                    let across = if on_right {
                        other.x == right + 1
                    } else {
                        other.x + other.cols.as_usize() == x
                    };
                    let other_bottom = other.y + other.rows.as_usize() - 1;
                    // (its last row, the border; or its first, the title of the pane under it)
                    *id != pane_id
                        && across
                        && (other_bottom == line || (other.y == line && other.y > y))
                });
                match (meets, on_right) {
                    (true, _) => corner(line < y + geom.rows.as_usize() / 2, on_left),
                    (false, true) => PaneEdge::Right,
                    (false, false) => PaneEdge::Left,
                }
            },
        }
    }

    fn tiled_corner_moves_both_ways(tab: &mut Tab, pane_id: PaneId, edge: PaneEdge) -> bool {
        match Self::corner_edge_directions(edge) {
            Some((vertical, horizontal)) => {
                tab.tiled_panes.pane_edge_can_move(pane_id, vertical)
                    && tab.tiled_panes.pane_edge_can_move(pane_id, horizontal)
            },
            None => false,
        }
    }

    fn corner_position(geom: &PaneGeom, edge: PaneEdge) -> Option<(isize, isize)> {
        let left = geom.x as isize;
        let top = geom.y as isize;
        let right = (geom.x + geom.cols.as_usize()) as isize - 1;
        let bottom = (geom.y + geom.rows.as_usize()) as isize - 1;
        match edge {
            PaneEdge::TopLeft => Some((top, left)),
            PaneEdge::TopRight => Some((top, right)),
            PaneEdge::BottomLeft => Some((bottom, left)),
            PaneEdge::BottomRight => Some((bottom, right)),
            _ => None,
        }
    }

    fn resolve_tiled_junction(
        tab: &mut Tab,
        pane_id: PaneId,
        edge: PaneEdge,
        position: &Position,
    ) -> (PaneId, PaneEdge) {
        if Self::corner_edge_directions(edge).is_none()
            || Self::tiled_corner_moves_both_ways(tab, pane_id, edge)
        {
            return (pane_id, edge);
        }
        let offsets: [(isize, isize); 8] = [
            (0, 1),
            (0, -1),
            (1, 0),
            (-1, 0),
            (1, 1),
            (1, -1),
            (-1, 1),
            (-1, -1),
        ];
        for (line_offset, column_offset) in offsets {
            let line = position.line() + line_offset;
            let column = position.column() as isize + column_offset;
            if line < 0 || column < 0 {
                continue;
            }
            let neighbor_position = Position::new(line as i32, column as u16);
            let Ok(Some(candidate_id)) = tab.get_pane_id_at(&neighbor_position, false) else {
                continue;
            };
            if candidate_id == pane_id || !tab.tiled_panes.panes_contain(&candidate_id) {
                continue;
            }
            let Some((candidate_edge, candidate_geom)) =
                tab.tiled_panes.get_pane(candidate_id).and_then(|pane| {
                    if !pane.position_is_on_frame(&neighbor_position) {
                        return None;
                    }
                    pane.get_edge_at_position(&neighbor_position)
                        .map(|edge| (edge, pane.position_and_size()))
                })
            else {
                continue;
            };
            let Some((corner_line, corner_column)) =
                Self::corner_position(&candidate_geom, candidate_edge)
            else {
                continue;
            };
            let near_corner = (corner_line - position.line()).abs() <= 1
                && (corner_column - position.column() as isize).abs() <= 1;
            if near_corner && Self::tiled_corner_moves_both_ways(tab, candidate_id, candidate_edge)
            {
                return (candidate_id, candidate_edge);
            }
        }
        (pane_id, edge)
    }

    /// For a corner of a tiled pane dragged with the mouse: the pane across its top or bottom
    /// border whose side lines up with the pane's dragged side, and the pane across that side
    /// whose top or bottom lines up with the pane's (eg. for the bottom right corner of the top
    /// left pane of a grid: the bottom left pane and the top right one). Resizing the pane moves
    /// only the borders it shares, so those may be left behind: see `align_across_corner`.
    fn panes_across_corner(
        tab: &Tab,
        pane_id: PaneId,
        edge: PaneEdge,
    ) -> Option<(Option<PaneId>, Option<PaneId>)> {
        let (vertical, horizontal) = Self::corner_edge_directions(edge)?;
        let geom = tab.tiled_panes.get_pane(pane_id)?.position_and_size();
        let (side, top_or_bottom) = Self::corner_borders(&geom, vertical, horizontal);
        let mut below_or_above = None;
        let mut beside = None;
        for (id, pane) in tab.tiled_panes.get_panes() {
            if *id == pane_id {
                continue;
            }
            let other = pane.position_and_size();
            let (other_side, other_top_or_bottom) =
                Self::corner_borders(&other, vertical, horizontal);
            // across the top or bottom border (it starts where the pane ends, or the other way
            // around), its side in line - or a cell off, which looks the same where the borders
            // meet (eg. sizes rounded differently on each side): the drag brings it in line
            let in_line = |a: usize, b: usize| a.abs_diff(b) <= 1;
            let across_top_or_bottom = match vertical {
                Direction::Down => other.y == geom.y + geom.rows.as_usize(),
                _ => other.y + other.rows.as_usize() == geom.y,
            };
            if across_top_or_bottom && in_line(other_side, side) {
                below_or_above = Some(*id);
            }
            let across_side = match horizontal {
                Direction::Right => other.x == geom.x + geom.cols.as_usize(),
                _ => other.x + other.cols.as_usize() == geom.x,
            };
            if across_side && in_line(other_top_or_bottom, top_or_bottom) {
                beside = Some(*id);
            }
        }
        Some((below_or_above, beside))
    }

    /// Where the dragged side (`horizontal`) and top or bottom (`vertical`) of a pane are.
    fn corner_borders(
        geom: &PaneGeom,
        vertical: Direction,
        horizontal: Direction,
    ) -> (usize, usize) {
        let side = match horizontal {
            Direction::Right => geom.x + geom.cols.as_usize(),
            _ => geom.x,
        };
        let top_or_bottom = match vertical {
            Direction::Down => geom.y + geom.rows.as_usize(),
            _ => geom.y,
        };
        (side, top_or_bottom)
    }

    /// After a corner of a tiled pane was dragged: the panes across it whose borders were in
    /// line with it (see `panes_across_corner`) moved along, so that dragging where borders
    /// meet moves the whole of each border, resizing all the panes around it.
    fn align_across_corner(
        tab: &mut Tab,
        pane_id: PaneId,
        edge: PaneEdge,
        (below_or_above, beside): (Option<PaneId>, Option<PaneId>),
    ) {
        let Some((vertical, horizontal)) = Self::corner_edge_directions(edge) else {
            return;
        };
        let Some(geom) = tab
            .tiled_panes
            .get_pane(pane_id)
            .map(|pane| pane.position_and_size())
        else {
            return;
        };
        let (side, top_or_bottom) = Self::corner_borders(&geom, vertical, horizontal);
        // (resizes go by percentages of the tab, which can land a cell off: measured again)
        const TRIES: usize = 3;
        for _ in 0..TRIES {
            let Some(other_id) = below_or_above else {
                break;
            };
            if let Some(other) = tab.tiled_panes.get_pane(other_id) {
                let (other_side, _) =
                    Self::corner_borders(&other.position_and_size(), vertical, horizontal);
                let delta_x = side as isize - other_side as isize;
                if delta_x == 0 {
                    break;
                }
                {
                    let other_edge = match horizontal {
                        Direction::Right => PaneEdge::Right,
                        _ => PaneEdge::Left,
                    };
                    let strategies = edge_and_delta_to_strategies(other_edge, delta_x, 0);
                    Self::resize_tiled_pane_with_strategies(
                        tab,
                        other_id,
                        &strategies,
                        (delta_x.abs() as f64, 0.0),
                    )
                    .non_fatal();
                }
            }
        }
        // (the pane itself, as the other one's resize may have moved it)
        let top_or_bottom = tab
            .tiled_panes
            .get_pane(pane_id)
            .map(|pane| Self::corner_borders(&pane.position_and_size(), vertical, horizontal).1)
            .unwrap_or(top_or_bottom);
        for _ in 0..TRIES {
            let Some(other_id) = beside else {
                break;
            };
            if let Some(other) = tab.tiled_panes.get_pane(other_id) {
                let (_, other_top_or_bottom) =
                    Self::corner_borders(&other.position_and_size(), vertical, horizontal);
                let delta_y = top_or_bottom as isize - other_top_or_bottom as isize;
                if delta_y == 0 {
                    break;
                }
                {
                    let other_edge = match vertical {
                        Direction::Down => PaneEdge::Bottom,
                        _ => PaneEdge::Top,
                    };
                    let strategies = edge_and_delta_to_strategies(other_edge, 0, delta_y);
                    Self::resize_tiled_pane_with_strategies(
                        tab,
                        other_id,
                        &strategies,
                        (0.0, delta_y.abs() as f64),
                    )
                    .non_fatal();
                }
            }
        }
    }

    fn start_pane_resize_with_mouse(
        tab: &mut Tab,
        pane_id: PaneId,
        edge: PaneEdge,
        position: Position,
        _client_id: ClientId,
    ) -> Result<()> {
        let is_floating = tab.floating_panes.panes_contain(&pane_id);
        let (pane_id, edge) = if is_floating {
            (pane_id, edge)
        } else {
            let edge = Self::tiled_edge_at(tab, pane_id, edge, &position);
            Self::resolve_tiled_junction(tab, pane_id, edge, &position)
        };
        let err_context = || format!("failed to start pane resize for pane {pane_id:?}");

        let start_geom = if is_floating {
            tab.floating_panes
                .get_pane(pane_id)
                .map(|p| p.position_and_size())
                .with_context(err_context)?
        } else {
            tab.tiled_panes
                .get_pane(pane_id)
                .map(|p| p.position_and_size())
                .with_context(err_context)?
        };

        // (where borders meet: the panes across the corner move along, see `align_across_corner`)
        let across_corner = if is_floating {
            None
        } else {
            Self::panes_across_corner(tab, pane_id, edge)
        };
        tab.pane_being_resized_with_mouse = Some(PaneResizeState {
            pane_id,
            edge,
            start_position: position,
            start_geom,
            is_floating,
            across_corner,
        });

        Ok(())
    }

    fn continue_pane_resize_with_mouse(
        tab: &mut Tab,
        current_position: Position,
        _client_id: ClientId,
    ) -> Result<bool> {
        let err_context = || "failed to continue pane resize with mouse";

        if let Some(resize_state) = &tab.pane_being_resized_with_mouse {
            let pane_still_exists = if resize_state.is_floating {
                tab.floating_panes.panes_contain(&resize_state.pane_id)
            } else {
                tab.tiled_panes.panes_contain(&resize_state.pane_id)
            };
            if !pane_still_exists {
                log::error!(
                    "Pane {:?} being resized with the mouse no longer exists",
                    resize_state.pane_id
                );
                tab.pane_being_resized_with_mouse = None;
                return Ok(false);
            }
        }

        let (pane_id, edge, is_floating, delta_x, delta_y) =
            if let Some(resize_state) = &tab.pane_being_resized_with_mouse {
                let delta_x = current_position.column() as isize
                    - resize_state.start_position.column() as isize;
                let delta_y = current_position.line() - resize_state.start_position.line();

                // (a tiled pane's border goes where the pointer is from the press: measured from
                // there, it may have to go back)
                if delta_x == 0 && delta_y == 0 && resize_state.is_floating {
                    return Ok(false);
                }

                (
                    resize_state.pane_id,
                    resize_state.edge,
                    resize_state.is_floating,
                    delta_x,
                    delta_y,
                )
            } else {
                return Ok(true);
            };

        let strategies = edge_and_delta_to_strategies(edge, delta_x, delta_y);
        let across_corner = tab
            .pane_being_resized_with_mouse
            .and_then(|state| state.across_corner);

        let resize_result = if is_floating {
            Self::resize_floating_pane_with_strategies(
                tab,
                pane_id,
                &strategies,
                (delta_x.unsigned_abs(), delta_y.unsigned_abs()),
            )
        } else {
            let start_geom = tab
                .pane_being_resized_with_mouse
                .map(|state| state.start_geom)
                .unwrap_or_default();
            Self::move_tiled_border_to(tab, pane_id, edge, &start_geom, (delta_x, delta_y))
        };
        if resize_result.is_err() {
            tab.pane_being_resized_with_mouse = None;
        }
        resize_result.with_context(err_context)?;
        if let Some(across_corner) = across_corner {
            Self::align_across_corner(tab, pane_id, edge, across_corner);
        }

        // (a tiled pane's is measured from the press, see `move_tiled_border_to`)
        if let Some(resize_state) = tab.pane_being_resized_with_mouse.as_mut() {
            if resize_state.is_floating {
                resize_state.start_position = current_position;
            }
        }

        tab.set_force_render();

        Ok(true)
    }

    fn stop_pane_resize_with_mouse(
        tab: &mut Tab,
        final_position: Position,
        client_id: ClientId,
    ) -> Result<bool> {
        let err_context = || "failed to stop pane resize with mouse";

        let start_geom = tab
            .pane_being_resized_with_mouse
            .as_ref()
            .map(|p| p.start_geom.clone());
        let pane_id = tab
            .pane_being_resized_with_mouse
            .as_ref()
            .map(|p| p.pane_id);
        let resize_result = Self::continue_pane_resize_with_mouse(tab, final_position, client_id)
            .with_context(err_context);
        tab.pane_being_resized_with_mouse = None;
        resize_result?;
        let last_geom = pane_id
            .and_then(|pane_id| tab.get_pane_with_id(pane_id))
            .map(|p| p.position_and_size());
        let never_resized = match (start_geom, last_geom) {
            (Some(start_geom), Some(last_geom)) => start_geom == last_geom,
            _ => false,
        };

        tab.pane_being_resized_with_mouse = None;

        Ok(never_resized)
    }

    fn resize_floating_pane_with_strategies(
        tab: &mut Tab,
        pane_id: PaneId,
        strategies: &[ResizeStrategy],
        change_by: (usize, usize),
    ) -> Result<()> {
        let err_context = || format!("failed to resize floating pane {pane_id:?}");

        tab.floating_panes
            .resize_pane_with_strategies(pane_id, strategies, change_by)
            .with_context(err_context)?;

        tab.swap_layouts.set_is_floating_damaged();

        Ok(())
    }

    /// Moves the `edge` of tiled pane `pane_id` to where it was at the press (`start_geom`) plus
    /// how far the pointer went since (`moved`). Resizes go by percentages of the tab, which land
    /// a cell off now and then: where the border is is measured again each time, so that it
    /// follows the pointer rather than drifting from it.
    fn move_tiled_border_to(
        tab: &mut Tab,
        pane_id: PaneId,
        edge: PaneEdge,
        start_geom: &PaneGeom,
        (moved_x, moved_y): (isize, isize),
    ) -> Result<()> {
        let border_of = |geom: &PaneGeom| -> (isize, isize) {
            let x = match edge {
                PaneEdge::Left | PaneEdge::TopLeft | PaneEdge::BottomLeft => geom.x,
                PaneEdge::Right | PaneEdge::TopRight | PaneEdge::BottomRight => {
                    geom.x + geom.cols.as_usize()
                },
                _ => 0,
            };
            let y = match edge {
                PaneEdge::Top | PaneEdge::TopLeft | PaneEdge::TopRight => geom.y,
                PaneEdge::Bottom | PaneEdge::BottomLeft | PaneEdge::BottomRight => {
                    geom.y + geom.rows.as_usize()
                },
                _ => 0,
            };
            (x as isize, y as isize)
        };
        let moves_x = !matches!(edge, PaneEdge::Top | PaneEdge::Bottom);
        let moves_y = !matches!(edge, PaneEdge::Left | PaneEdge::Right);
        let (start_x, start_y) = border_of(start_geom);
        let wanted = (start_x + moved_x, start_y + moved_y);
        // (a resize past a pane's smallest is refused whole: then half as far, and so on, to
        // go as far as it can)
        let mut scale = 1;
        const TRIES: usize = 10;
        for _ in 0..TRIES {
            let Some(geom) = tab
                .tiled_panes
                .get_pane(pane_id)
                .map(|pane| pane.position_and_size())
            else {
                break;
            };
            let (x, y) = border_of(&geom);
            let dx = if moves_x { (wanted.0 - x) / scale } else { 0 };
            let dy = if moves_y { (wanted.1 - y) / scale } else { 0 };
            // (there, or as near as it goes)
            if (dx, dy) == (0, 0) {
                break;
            }
            let strategies = edge_and_delta_to_strategies(edge, dx, dy);
            Self::resize_tiled_pane_with_strategies(
                tab,
                pane_id,
                &strategies,
                (dx.abs() as f64, dy.abs() as f64),
            )?;
            let moved = tab
                .tiled_panes
                .get_pane(pane_id)
                .map(|pane| border_of(&pane.position_and_size()))
                != Some((x, y));
            if !moved {
                scale *= 2;
            }
        }
        Ok(())
    }

    fn resize_tiled_pane_with_strategies(
        tab: &mut Tab,
        pane_id: PaneId,
        strategies: &[ResizeStrategy],
        change_by: (f64, f64),
    ) -> Result<()> {
        let err_context = || format!("failed to resize tiled pane {pane_id:?}");

        let viewport = tab.viewport.borrow();
        let viewport_cols = viewport.cols;
        let viewport_rows = viewport.rows;

        let change_by_percent = (
            if viewport_cols > 0 {
                (change_by.0 / viewport_cols as f64) * 100.0
            } else {
                0.0
            },
            if viewport_rows > 0 {
                (change_by.1 / viewport_rows as f64) * 100.0
            } else {
                0.0
            },
        );

        tab.tiled_panes
            .resize_pane_with_strategies(pane_id, strategies, change_by_percent)
            .with_context(err_context)?;

        tab.swap_layouts.set_is_tiled_damaged();

        Ok(())
    }

    fn resize_tiled_pane_with_stacked_resize(
        tab: &mut Tab,
        pane_id: PaneId,
        strategy: &ResizeStrategy,
    ) -> Result<()> {
        let err_context = || format!("failed to resize tiled pane {pane_id:?}");

        tab.tiled_panes
            .stacked_resize_pane_with_id(pane_id, strategy, Some((5.0, 5.0)))
            .with_context(err_context)?;

        tab.swap_layouts.set_is_tiled_damaged();

        Ok(())
    }

    fn execute_mouse_action(
        tab: &mut Tab,
        action: MouseAction,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context =
            || format!("failed to execute mouse action {action:?} for client {client_id}");

        let preserves_help_text = matches!(&action, MouseAction::UpdateHover { .. })
            || matches!(
                &action,
                MouseAction::SendToTerminal { event, .. }
                    if event.event_type == MouseEventType::Motion
            );
        if !preserves_help_text {
            tab.mouse_help_text_visible.remove(&client_id);
        }

        match action {
            MouseAction::GroupToggle(pane_id) => {
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    let relative_position = pane.relative_position(&event.position);
                    if let Some((hit_plugin_id, pattern, matched_string, context)) =
                        pane.plugin_highlight_at(&relative_position)
                    {
                        let _ = tab
                            .senders
                            .send_to_plugin(PluginInstruction::HighlightClicked {
                                plugin_id: hit_plugin_id,
                                client_id,
                                pane_id,
                                pattern,
                                matched_string,
                                context,
                            });
                        return Ok(MouseEffect::state_changed());
                    }
                }
                Ok(MouseEffect::group_toggle(pane_id))
            },
            MouseAction::GroupAdd(pane_id) => Ok(MouseEffect::group_add(pane_id)),
            MouseAction::Ungroup => Ok(MouseEffect::ungroup()),
            MouseAction::StartResize {
                pane_id,
                edge,
                is_floating: _,
                position,
            } => {
                clear_hover_for_client(tab, client_id);
                Self::start_pane_resize_with_mouse(tab, pane_id, edge, position, client_id)
                    .with_context(err_context)?;
                Ok(MouseEffect::state_changed())
            },
            MouseAction::ContinueResize { position } => {
                let state_changed = Self::continue_pane_resize_with_mouse(tab, position, client_id)
                    .with_context(err_context)?;
                if state_changed {
                    Ok(MouseEffect::pane_resized())
                } else {
                    Ok(MouseEffect::default())
                }
            },
            MouseAction::StopResize { position } => {
                Self::execute_stop_resize(tab, position, client_id)
            },
            MouseAction::FocusPane {
                pane_id: _,
                position,
            } => {
                let mut event = *event;
                event.position = position;
                Self::execute_focus_pane(tab, &event, event.left, client_id)
            },
            MouseAction::FocusPaneAndClickThrough {
                pane_id: _,
                position,
                event: click_event,
            } => Self::execute_focus_pane_and_click_through(tab, position, click_event, client_id),
            MouseAction::ShowFloatingPanesAndFocus {
                pane_id,
                click_through,
            } => {
                tab.show_floating_panes();
                tab.floating_panes.focus_pane(pane_id, client_id);
                if let Some(click_event) = click_through {
                    Self::execute_focus_pane_and_click_through(
                        tab,
                        click_event.position,
                        click_event,
                        client_id,
                    )?;
                }
                Ok(MouseEffect::state_changed())
            },
            MouseAction::StartSelection {
                pane_id,
                position,
                modifiers,
            } => {
                let osc133_command_selection = tab.osc133_command_selection;
                let word_separators = tab.word_separators.clone();
                let pane = tab
                    .get_pane_with_id_mut(pane_id)
                    .ok_or_else(|| anyhow!("Failed to find pane {pane_id:?}"))?;
                let relative_position = pane.relative_position(&position);
                pane.set_mouse_modifiers(modifiers);

                let mut leave_clipboard_message = false;
                pane.set_selection_options(osc133_command_selection, &word_separators);
                pane.start_selection(&relative_position, client_id);
                if pane.get_selected_text(client_id).is_some() {
                    leave_clipboard_message = true;
                }
                if pane.supports_mouse_selection() || matches!(pane_id, PaneId::Plugin(_)) {
                    tab.selecting_with_mouse_in_pane = Some(pane_id);
                }
                if leave_clipboard_message {
                    Ok(MouseEffect::state_changed_and_leave_clipboard_message())
                } else {
                    Ok(MouseEffect::default())
                }
            },
            MouseAction::UpdateSelection { position } => {
                if let Some(pane_id_with_selection) = tab.selecting_with_mouse_in_pane {
                    if let Some(pane_with_selection) =
                        tab.get_pane_with_id_mut(pane_id_with_selection)
                    {
                        let relative_position = pane_with_selection.relative_position(&position);
                        pane_with_selection.update_selection(&relative_position, client_id);
                    }
                }
                Ok(MouseEffect::default())
            },
            MouseAction::EndSelection { position } => {
                Self::execute_end_selection(tab, position, client_id)
            },
            MouseAction::StartMovingFloatingPane { position } => {
                Self::execute_start_moving_floating_pane(tab, position)
            },
            MouseAction::ContinueMovingFloatingPane { position } => {
                Self::execute_move_floating_pane(tab, position, client_id)
            },
            MouseAction::StopMovingFloatingPane { position } => {
                Self::execute_stop_moving_floating_pane(tab, position, client_id)
            },
            MouseAction::ScrollUp {
                pane_id,
                lines,
                app_first,
                reports,
            } => {
                let focused = Self::focus_on_scroll(tab, pane_id, &event.position, client_id)
                    .with_context(err_context)?;
                let mut effect = Self::scroll_wheel_up(
                    tab,
                    &event.position,
                    lines,
                    app_first,
                    reports,
                    client_id,
                )
                .with_context(err_context)?;
                effect.state_changed |= focused;
                Ok(effect)
            },
            MouseAction::ScrollDown {
                pane_id,
                lines,
                app_first,
                reports,
            } => {
                let focused = Self::focus_on_scroll(tab, pane_id, &event.position, client_id)
                    .with_context(err_context)?;
                let mut effect = Self::scroll_wheel_down(
                    tab,
                    &event.position,
                    lines,
                    app_first,
                    reports,
                    client_id,
                )
                .with_context(err_context)?;
                effect.state_changed |= focused;
                Ok(effect)
            },
            MouseAction::ScrollLeft {
                pane_id,
                cols,
                app_first,
            } => {
                let focused = Self::focus_on_scroll(tab, pane_id, &event.position, client_id)
                    .with_context(err_context)?;
                let mut effect =
                    Self::handle_scrollwheel_left(tab, &event.position, cols, app_first, client_id)
                        .with_context(err_context)?;
                effect.state_changed |= focused;
                Ok(effect)
            },
            MouseAction::ScrollRight {
                pane_id,
                cols,
                app_first,
            } => {
                let focused = Self::focus_on_scroll(tab, pane_id, &event.position, client_id)
                    .with_context(err_context)?;
                let mut effect = Self::handle_scrollwheel_right(
                    tab,
                    &event.position,
                    cols,
                    app_first,
                    client_id,
                )
                .with_context(err_context)?;
                effect.state_changed |= focused;
                Ok(effect)
            },
            MouseAction::PassWheelToApp { pane_id, button } => {
                Self::execute_pass_wheel_to_app(tab, pane_id, button, event, client_id)
                    .with_context(err_context)
            },
            MouseAction::ToggleFullscreen { pane_id } => {
                clear_hover_for_client(tab, client_id);
                tab.toggle_pane_fullscreen(pane_id);
                tab.set_force_render();
                Ok(MouseEffect::state_changed())
            },
            MouseAction::RunActions { pane_id, actions } => {
                Self::execute_run_actions(tab, pane_id, actions, event, client_id)
            },
            MouseAction::ResizeScrollUp { pane_id } => {
                Self::handle_resize_scroll_up(tab, pane_id, client_id).with_context(err_context)
            },
            MouseAction::ResizeScrollDown { pane_id } => {
                Self::handle_resize_scroll_down(tab, pane_id, client_id).with_context(err_context)
            },
            MouseAction::ScrollToPreviousPrompt { pane_id, app_first } => {
                Self::handle_prompt_jump(tab, pane_id, true, app_first, event, client_id)
            },
            MouseAction::ScrollToNextPrompt { pane_id, app_first } => {
                Self::handle_prompt_jump(tab, pane_id, false, app_first, event, client_id)
            },
            MouseAction::UpdateHover { pane_id, position } => {
                Self::execute_update_hover(tab, pane_id, position, client_id)
            },
            MouseAction::FocusOnHover { pane_id, position } => {
                Self::execute_focus_on_hover(tab, pane_id, position, client_id)
            },
            MouseAction::SendToTerminal { pane_id, event } => {
                Self::execute_send_to_terminal(tab, pane_id, event, client_id)
            },
            MouseAction::CopySelection { pane_id } => {
                let selected_text = tab
                    .get_pane_with_id(pane_id)
                    .and_then(|pane| pane.get_selected_text(client_id));
                let Some(selected_text) = selected_text else {
                    return Ok(MouseEffect::default());
                };
                tab.write_selection_to_clipboard(&selected_text)
                    .with_context(err_context)?;
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    pane.reset_selection(Some(client_id));
                }
                // (rendered, so that the selection disappears)
                Ok(MouseEffect {
                    state_changed: true,
                    ..MouseEffect::leave_clipboard_message()
                })
            },
            MouseAction::PasteClipboard { pane_id } => {
                if Some(pane_id) != tab.get_active_pane_id(client_id) {
                    return Ok(MouseEffect::default());
                }
                let Some(text) = read_system_clipboard() else {
                    return Ok(MouseEffect::default());
                };
                // (what is pasted goes to the command line, at the bottom)
                tab.clear_active_terminal_scroll(client_id)
                    .with_context(err_context)?;
                tab.paste_to_pane_id(text.into_bytes(), pane_id, None)
                    .with_context(err_context)?;
                Ok(MouseEffect::state_changed())
            },
            MouseAction::ClosePane { pane_id } => {
                tab.close_pane(pane_id, false, None);
                tab.senders
                    .send_to_pty(PtyInstruction::ClosePane(pane_id, None))
                    .with_context(err_context)?;
                Ok(MouseEffect::state_changed())
            },
            MouseAction::DetectedPathMenuOr {
                pane_id,
                position,
                otherwise,
            } => {
                // (an app that handles the mouse gets its right clicks)
                let app_wants_mouse = tab
                    .get_pane_with_id(pane_id)
                    .map_or(true, |pane| pane.terminal_emulator_wants_mouse());
                // the path's options in the context menu (in the menu of the path, when the
                // context menu is off)
                if !app_wants_mouse
                    && detected_paths::mode() != PathDetectionMode::Off
                    && tab.context_menu_enabled
                    && tab.detected_path_at_position(pane_id, &position).is_some()
                {
                    return Ok(MouseEffect::open_context_menu(ContextMenuRequest {
                        kind: ContextMenuKind::Pane,
                        pane_id,
                        is_floating: tab.pane_id_is_floating(&pane_id),
                        position,
                        on_stack_titles: false,
                        on_detected_path: true,
                    }));
                }
                if !app_wants_mouse
                    && detected_paths::mode() != PathDetectionMode::Off
                    && tab
                        .show_menu_of_detected_path_at(pane_id, &position, client_id)
                        .with_context(|| {
                            format!("failed to show the detected path menu for client {client_id}")
                        })?
                {
                    return Ok(MouseEffect::state_changed());
                }
                Self::execute_mouse_action(tab, *otherwise, event, client_id)
            },
            MouseAction::FrameIntercepted { pane_id } => {
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    pane.intercept_mouse_event_on_frame(event, client_id);
                }
                tab.set_force_render();
                Ok(MouseEffect::state_changed())
            },
            MouseAction::OpenContextMenu {
                kind,
                pane_id,
                is_floating,
                position,
                on_stack_titles,
            } => Ok(MouseEffect::open_context_menu(ContextMenuRequest {
                kind,
                pane_id,
                is_floating,
                position,
                on_stack_titles,
                on_detected_path: false,
            })),
            MouseAction::ForwardRightClickToPlugin { pane_id, position } => {
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    let relative_position = pane.relative_position(&position);
                    pane.handle_right_click(&relative_position, client_id);
                }
                Ok(MouseEffect::default())
            },
            MouseAction::StartDrawingPane {
                pane_id,
                position,
                plugin,
            } => Self::execute_start_drawing_pane(tab, pane_id, position, plugin, client_id),
            MouseAction::ContinueDrawingPane { position } => {
                if let Some(drawing) = tab.pane_drawings.get_mut(&client_id) {
                    if drawing.end != position {
                        drawing.end = position;
                        tab.set_force_render();
                    }
                }
                Ok(MouseEffect::default())
            },
            MouseAction::StopDrawingPane { position } => {
                Self::execute_stop_drawing_pane(tab, position, client_id)
            },
            MouseAction::NoAction => Ok(MouseEffect::default()),
        }
    }

    fn execute_start_drawing_pane(
        tab: &mut Tab,
        pane_id: PaneId,
        position: Position,
        plugin: Option<Box<RunPluginOrAlias>>,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let is_selectable = tab
            .get_pane_with_id(pane_id)
            .map(|pane| pane.selectable())
            .unwrap_or(false);
        let is_active = tab.get_active_pane_id(client_id) == Some(pane_id);
        let would_hide_floating_panes =
            tab.floating_panes.panes_are_visible() && !tab.floating_panes.panes_contain(&pane_id);
        clear_hover_for_client(tab, client_id);
        let mut state_changed = false;
        if is_selectable && !is_active && !would_hide_floating_panes {
            Self::focus_pane_at(tab, &position, client_id)?;
            state_changed = true;
        }
        tab.pane_drawings.insert(
            client_id,
            PaneDrawing {
                start: position,
                end: position,
                plugin,
            },
        );
        Ok(MouseEffect {
            state_changed,
            ..Default::default()
        })
    }

    fn execute_stop_drawing_pane(
        tab: &mut Tab,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let Some(mut drawing) = tab.pane_drawings.remove(&client_id) else {
            return Ok(MouseEffect::default());
        };
        tab.set_force_render();
        drawing.end = position;
        let viewport = *tab.viewport.borrow();
        match drawing.pane_area(&viewport) {
            Some(area) => Ok(MouseEffect {
                state_changed: true,
                run_actions: Some(vec![drawing.action(&area, tab.id)]),
                ..Default::default()
            }),
            None => Ok(MouseEffect::state_changed()),
        }
    }

    fn execute_run_actions(
        tab: &mut Tab,
        pane_id: PaneId,
        actions: Vec<Action>,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let is_selectable = tab
            .get_pane_with_id(pane_id)
            .map(|pane| pane.selectable())
            .unwrap_or(false);
        let is_active = tab.get_active_pane_id(client_id) == Some(pane_id);
        let mut state_changed = false;
        if is_selectable && !is_active {
            clear_hover_for_client(tab, client_id);
            Self::focus_pane_at(tab, &event.position, client_id)?;
            state_changed = true;
        }
        Ok(MouseEffect {
            state_changed,
            run_actions: Some(actions),
            ..Default::default()
        })
    }

    fn execute_pass_wheel_to_app(
        tab: &mut Tab,
        pane_id: PaneId,
        button: MouseButton,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let point = event.position;
        let Some(pane) = tab.get_pane_with_id_mut(pane_id) else {
            return Ok(MouseEffect::default());
        };
        if matches!(pane_id, PaneId::Plugin(_)) {
            match button {
                MouseButton::ScrollUp => pane.scroll_up(3, client_id),
                MouseButton::ScrollDown => pane.scroll_down(3, client_id),
                MouseButton::ScrollLeft => pane.scroll_left(4, client_id),
                MouseButton::ScrollRight => pane.scroll_right(4, client_id),
                _ => {},
            }
            return Ok(MouseEffect::default());
        }
        let relative_position = pane.relative_position(&point);
        let report = match button {
            MouseButton::ScrollUp => pane.mouse_scroll_up(&relative_position),
            MouseButton::ScrollDown => pane.mouse_scroll_down(&relative_position),
            MouseButton::ScrollLeft => pane.mouse_scroll_left(&relative_position),
            MouseButton::ScrollRight => pane.mouse_scroll_right(&relative_position),
            _ => None,
        };
        if let Some(report) = report {
            tab.write_to_terminal_at(report.into_bytes(), &point, client_id)?;
            return Ok(MouseEffect::default());
        }
        let arrow = match button {
            MouseButton::ScrollUp => Some("\u{1b}[A"),
            MouseButton::ScrollDown => Some("\u{1b}[B"),
            _ => None,
        };
        if let Some(arrow) = arrow {
            if pane.is_alternate_mode_active() {
                for _ in 0..3 {
                    tab.write_to_terminal_at(arrow.as_bytes().to_owned(), &point, client_id)?;
                }
            }
        }
        Ok(MouseEffect::default())
    }

    fn execute_stop_resize(
        tab: &mut Tab,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || "failed to stop resize";
        let never_resized = Self::stop_pane_resize_with_mouse(tab, position, client_id)
            .with_context(err_context)?;
        if never_resized {
            let pane_id_at_position = Self::get_pane_at(tab, &position, false)
                .with_context(err_context)?
                .map(|p| p.pid());
            let active_pane_id = tab
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("Failed to find active pane"))?;
            if let Some(pane_id) = pane_id_at_position {
                if pane_id != active_pane_id {
                    Self::focus_pane_at(tab, &position, client_id).with_context(err_context)?;
                }
            }
            return Ok(MouseEffect::state_changed());
        }
        Ok(MouseEffect::pane_resized())
    }

    fn execute_focus_pane(
        tab: &mut Tab,
        event: &MouseEvent,
        left_button: bool,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let position = event.position;
        let err_context = || "failed to focus pane";
        let clicked_unselectable_plugin = Self::unselectable_pane_at_position(tab, &position)
            .map(|pane| pane.pid())
            .filter(|pane_id| matches!(pane_id, PaneId::Plugin(_)));
        clear_hover_for_client_keeping_plugin(tab, client_id, clicked_unselectable_plugin);
        let active_pane_id_before = tab
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("Failed to find active pane"))?;

        if Self::unselectable_pane_at_position(tab, &position).is_none() {
            Self::focus_pane_at(tab, &position, client_id).with_context(err_context)?;
        }

        let osc133_command_selection = tab.osc133_command_selection;
        let word_separators = tab.word_separators.clone();
        let mut dragging_in_plugin = None;
        if let Some(pane_at_position) = Self::unselectable_pane_at_position(tab, &position) {
            let relative_position = pane_at_position.relative_position(&position);
            pane_at_position.set_selection_options(osc133_command_selection, &word_separators);
            // (eg. a Ctrl click on a bar's meter, see `Event::MouseWithModifiers`)
            pane_at_position.set_mouse_modifiers(click_modifiers(event));
            pane_at_position.start_selection(&relative_position, client_id);
            let pane_id = pane_at_position.pid();
            if left_button
                && matches!(pane_id, PaneId::Plugin(_))
                && !pane_at_position.supports_mouse_selection()
            {
                dragging_in_plugin = Some(pane_id);
            }
        }
        if dragging_in_plugin.is_some() {
            tab.selecting_with_mouse_in_pane = dragging_in_plugin;
        }

        if tab.floating_panes.panes_are_visible() {
            let search_selectable = false;
            let moved_pane_with_mouse = tab
                .floating_panes
                .move_pane_with_mouse(position, search_selectable);
            if moved_pane_with_mouse && dragging_in_plugin.is_some() {
                tab.selecting_with_mouse_in_pane = None;
            }
            let active_pane_id_after = tab
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("Failed to find active pane"))?;
            if moved_pane_with_mouse || active_pane_id_before != active_pane_id_after {
                return Ok(MouseEffect::state_changed());
            } else {
                return Ok(MouseEffect::default());
            }
        }

        let active_pane_id_after = tab
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("Failed to find active pane"))?;
        if active_pane_id_before != active_pane_id_after {
            Ok(MouseEffect::state_changed())
        } else {
            Ok(MouseEffect::default())
        }
    }

    fn execute_focus_pane_and_click_through(
        tab: &mut Tab,
        position: Position,
        click_event: MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || "failed to focus pane and click through";

        clear_hover_for_client(tab, client_id);
        Self::focus_pane_at(tab, &position, client_id).with_context(err_context)?;

        let osc133_command_selection = tab.osc133_command_selection;
        let word_separators = tab.word_separators.clone();
        if let Some(pane_at_position) = Self::unselectable_pane_at_position(tab, &position) {
            let relative_position = pane_at_position.relative_position(&position);
            pane_at_position.set_selection_options(osc133_command_selection, &word_separators);
            pane_at_position.set_mouse_modifiers(click_modifiers(&click_event));
            pane_at_position.start_selection(&relative_position, client_id);
            let pane_id = pane_at_position.pid();
            if click_event.left
                && matches!(pane_id, PaneId::Plugin(_))
                && !pane_at_position.supports_mouse_selection()
            {
                tab.selecting_with_mouse_in_pane = Some(pane_id);
            }
            return Ok(MouseEffect::state_changed());
        }

        let active_pane_id = tab
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("Failed to find active pane"))
            .with_context(err_context)?;

        let pane = tab
            .get_pane_with_id(active_pane_id)
            .ok_or_else(|| anyhow!("Failed to find pane {active_pane_id:?}"))
            .with_context(err_context)?;

        let terminal_wants_mouse = !click_event.shift && pane.terminal_emulator_wants_mouse();

        if terminal_wants_mouse {
            let relative_position = pane.relative_position(&click_event.position);
            let mut event_for_pane = click_event;
            event_for_pane.position = relative_position;
            if let Some(mouse_event) = pane.mouse_event(&event_for_pane, client_id) {
                if !pane.position_is_on_frame(&click_event.position) {
                    tab.write_to_active_terminal(&None, mouse_event.into_bytes(), false, client_id)
                        .with_context(err_context)?;
                }
            }
        } else {
            if let Some(pane) = tab.get_pane_with_id_mut(active_pane_id) {
                let relative_position = pane.relative_position(&position);
                pane.set_selection_options(osc133_command_selection, &word_separators);
                pane.start_selection(&relative_position, client_id);
                if pane.supports_mouse_selection() || matches!(active_pane_id, PaneId::Plugin(_)) {
                    tab.selecting_with_mouse_in_pane = Some(active_pane_id);
                }
            }
        }

        Ok(MouseEffect::state_changed())
    }

    fn forget_selection_in_missing_pane(tab: &mut Tab) {
        if let Some(pane_id) = tab.selecting_with_mouse_in_pane {
            if tab.get_pane_with_id(pane_id).is_none() {
                tab.selecting_with_mouse_in_pane = None;
            }
        }
    }

    fn execute_end_selection(
        tab: &mut Tab,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || "failed to end selection";
        let mut leave_clipboard_message = false;
        let copy_on_release = tab.copy_on_select;

        // Zellij consumed the press that started this selection (it never reached the pane's
        // program), so the release is ours as well, even if the program wants the mouse
        if let Some(pane_with_selection) = tab
            .selecting_with_mouse_in_pane
            .take()
            .and_then(|p_id| tab.get_pane_with_id_mut(p_id))
        {
            let relative_position = pane_with_selection.relative_position(&position);
            pane_with_selection.end_selection(&relative_position, client_id);
            if pane_with_selection.supports_mouse_selection() {
                if copy_on_release {
                    let selected_text = pane_with_selection.get_selected_text(client_id);
                    if let Some(selected_text) = selected_text {
                        leave_clipboard_message = true;
                        tab.write_selection_to_clipboard(&selected_text)
                            .with_context(err_context)?;
                    }
                }
            }
        }

        if leave_clipboard_message {
            Ok(MouseEffect::leave_clipboard_message())
        } else {
            Ok(MouseEffect::default())
        }
    }

    fn execute_start_moving_floating_pane(
        tab: &mut Tab,
        position: Position,
    ) -> Result<MouseEffect> {
        let search_selectable = false;
        if tab
            .floating_panes
            .move_pane_with_mouse_from_anywhere(position, search_selectable)
        {
            tab.floating_overshoot = (0, 0);
            tab.floating_pushed.clear();
            tab.floating_drag_start =
                tab.floating_panes
                    .pane_being_moved_with_mouse()
                    .and_then(|pane_id| {
                        tab.floating_panes
                            .get_pane(pane_id)
                            .map(|pane| (pane_id, position, pane.position_and_size()))
                    });
            tab.swap_layouts.set_is_floating_damaged();
            tab.set_force_render();
            Ok(MouseEffect::state_changed())
        } else {
            Ok(MouseEffect::default())
        }
    }

    fn execute_move_floating_pane(
        tab: &mut Tab,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        // pushed against a side (or the pointer on its edge): where it would be docked along it
        // is outlined, and it is docked there when let go (see docs/DOCKS.md); it goes on
        // following the pointer meanwhile
        let _ = client_id;
        let moved_pane_id = tab.floating_panes.pane_being_moved_with_mouse();
        let search_selectable = false;
        let moved = tab
            .floating_panes
            .move_pane_with_mouse(position, search_selectable);
        if moved {
            tab.swap_layouts.set_is_floating_damaged();
        }
        Self::reanchor_floating_drag(tab, moved_pane_id, &position);
        let target = moved_pane_id.and_then(|pane_id| {
            let pushed = Self::dock_edges_pushed_into(tab, moved_pane_id, &position);
            // (a side newly pushed against takes over from the one outlined; else that one,
            // while it is still pushed against)
            let current = tab
                .floating_dock_target
                .filter(|(id, _, _)| *id == pane_id)
                .map(|(_, side, _)| side);
            let before = std::mem::replace(&mut tab.floating_pushed, pushed.clone());
            let side = pushed
                .iter()
                .copied()
                .find(|side| !before.contains(side))
                .or_else(|| current.filter(|side| pushed.contains(side)))
                .or_else(|| pushed.first().copied())
                .or_else(|| Self::dock_edge_at(tab, &position));
            side.map(|side| (pane_id, side, position))
        });
        let target_changed = target != tab.floating_dock_target;
        tab.floating_dock_target = target;
        if moved || target_changed {
            tab.set_force_render();
            Ok(MouseEffect::state_changed())
        } else {
            Ok(MouseEffect::default())
        }
    }

    fn execute_stop_moving_floating_pane(
        tab: &mut Tab,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || "failed to stop moving floating pane";
        let moved_pane_id = tab.floating_panes.pane_being_moved_with_mouse();
        // (where the outline was, as it was drawn; else, let go without a motion first, where
        // it is pushed to now)
        let outlined = tab
            .floating_dock_target
            .take()
            .filter(|(id, _, _)| Some(*id) == moved_pane_id)
            .map(|(_, side, _)| side);
        if outlined.is_some() {
            tab.set_force_render();
        }
        let pushed_into = outlined.or_else(|| {
            Self::dock_edges_pushed_into(tab, moved_pane_id, &position)
                .first()
                .copied()
        });
        tab.floating_drag_start = None;
        let never_moved = tab.floating_panes.stop_moving_pane_with_mouse(position);
        if let (false, Some(pane_id), Some(side)) = (
            never_moved,
            moved_pane_id,
            pushed_into.or_else(|| Self::dock_edge_at(tab, &position)),
        ) {
            // dragged all the way to an edge of the screen, or pushed against one: docked along
            // it (see docs/DOCKS.md), next to the panes there on the pointer's side
            Self::send_dock_pane(tab, side, pane_id, &position, client_id);
            return Ok(MouseEffect::state_changed());
        }
        if never_moved {
            let active_pane_id = tab
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("Failed to find active pane"))?;
            let pane_id_at_position = Self::get_pane_at(tab, &position, false)
                .with_context(err_context)?
                .ok_or_else(|| anyhow!("Failed to find pane at position"))?
                .pid();
            if active_pane_id != pane_id_at_position {
                Self::focus_pane_at(tab, &position, client_id).with_context(err_context)?;
            }
        }
        Ok(MouseEffect::default())
    }

    /// The edge a dragged floating pane was pushed against when let go at `position`: it stopped
    /// at the edge of the area floating panes can be in, and the pointer went on past the edge of
    /// the screen's panes (two columns, or a row at the bottom), the docks shown there included:
    /// pushed into a dock's border, it isn't docked yet.
    fn dock_edges_pushed_into(
        tab: &Tab,
        pane_id: Option<PaneId>,
        position: &Position,
    ) -> Vec<DockSide> {
        let Some((dragged_id, start, geom)) = tab.floating_drag_start else {
            return vec![];
        };
        if Some(dragged_id) != pane_id {
            return vec![];
        }
        let viewport = tab.tiled_panes.viewport_with_docks();
        let (over_x, over_y) = tab.floating_overshoot;
        let wanted_x =
            geom.x as isize + position.column() as isize - start.column() as isize + over_x;
        let wanted_y = geom.y as isize + (position.line() - start.line()) as isize + over_y;
        let (cols, rows) = (geom.cols.as_usize() as isize, geom.rows.as_usize() as isize);
        let mut sides = vec![];
        if wanted_x <= viewport.x as isize - 2 {
            sides.push(DockSide::Left);
        } else if wanted_x + cols >= (viewport.x + viewport.cols) as isize + 2 {
            sides.push(DockSide::Right);
        }
        if wanted_y + rows >= (viewport.y + viewport.rows) as isize + 1 {
            sides.push(DockSide::Bottom);
        }
        sides
    }

    /// After a motion of the dragged floating pane: how far the pointer went past where the pane
    /// could go. Along an axis the pane moved on, only this motion's (so coming back off an edge
    /// it was pushed against ends that push at once); along one it stayed on (eg. against the
    /// edge), added to what it was.
    fn reanchor_floating_drag(tab: &mut Tab, pane_id: Option<PaneId>, position: &Position) {
        let Some((dragged_id, start, geom)) = tab.floating_drag_start else {
            return;
        };
        if Some(dragged_id) != pane_id {
            return;
        }
        let Some(now) = tab
            .floating_panes
            .get_pane(dragged_id)
            .map(|pane| pane.position_and_size())
        else {
            return;
        };
        let pointer_x = position.column() as isize - start.column() as isize;
        let pointer_y = (position.line() - start.line()) as isize;
        let pane_x = now.x as isize - geom.x as isize;
        let pane_y = now.y as isize - geom.y as isize;
        let (over_x, over_y) = tab.floating_overshoot;
        let over = |over: isize, pointer: isize, pane: isize| {
            if pane != 0 {
                pointer - pane
            } else {
                over + pointer
            }
        };
        tab.floating_overshoot = (
            over(over_x, pointer_x, pane_x),
            over(over_y, pointer_y, pane_y),
        );
        tab.floating_drag_start = Some((dragged_id, *position, now));
    }

    /// The edge of the screen `position` is on that panes can be docked along (the left, right
    /// or bottom one), if it is on one.
    fn dock_edge_at(tab: &Tab, position: &Position) -> Option<zellij_utils::data::DockSide> {
        use zellij_utils::data::DockSide;
        let display_area = *tab.display_area.borrow();
        let column = position.column();
        let line = position.line();
        if line < 0 {
            return None;
        }
        if column == 0 {
            Some(DockSide::Left)
        } else if column + 1 >= display_area.cols {
            Some(DockSide::Right)
        } else if line as usize + 1 >= display_area.rows {
            Some(DockSide::Bottom)
        } else {
            None
        }
    }

    fn execute_focus_on_hover(
        tab: &mut Tab,
        pane_id: PaneId,
        position: Position,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || format!("failed to focus pane on hover for client {client_id}");

        if !Self::can_focus_pane_implicitly(tab, pane_id, client_id) {
            return Self::execute_update_hover(tab, Some(pane_id), Some(position), client_id);
        }

        Self::focus_pane_at(tab, &position, client_id).with_context(err_context)?;

        clear_hover_for_client(tab, client_id);

        Ok(MouseEffect::state_changed())
    }

    /// Whether a pane may be focused by a passive mouse gesture (hover or scroll) rather than a
    /// click: it must be selectable, not already active, not behind visible floating panes and
    /// not a collapsed stack member.
    fn can_focus_pane_implicitly(tab: &mut Tab, pane_id: PaneId, client_id: ClientId) -> bool {
        let is_selectable = tab
            .get_pane_with_id(pane_id)
            .map(|p| p.selectable())
            .unwrap_or(false);
        if !is_selectable {
            return false;
        }

        let floating_visible = tab.floating_panes.panes_are_visible();
        let is_floating = tab.floating_panes.get_pane(pane_id).is_some();
        if floating_visible && !is_floating {
            return false;
        }

        let is_stacked_one_liner = tab
            .get_pane_with_id(pane_id)
            .map(|p| {
                let geom = p.current_geom();
                geom.is_stacked() && geom.rows.is_fixed()
            })
            .unwrap_or(false);
        if is_stacked_one_liner {
            return false;
        }

        if tab.pane_is_hidden_stack_list_member(&pane_id) {
            return false;
        }

        tab.get_active_pane_id(client_id) != Some(pane_id)
    }

    /// Focuses the scrolled pane when `focus_on_scroll` is enabled, returning whether focus
    /// changed.
    fn focus_on_scroll(
        tab: &mut Tab,
        pane_id: PaneId,
        position: &Position,
        client_id: ClientId,
    ) -> Result<bool> {
        if !tab.focus_on_scroll || !Self::can_focus_pane_implicitly(tab, pane_id, client_id) {
            return Ok(false);
        }
        Self::focus_pane_at(tab, position, client_id)
            .with_context(|| format!("failed to focus pane on scroll for client {client_id}"))?;
        Ok(true)
    }

    fn execute_update_hover(
        tab: &mut Tab,
        pane_id: Option<PaneId>,
        position: Option<Position>,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let mut should_render = false;
        let previous_hover_pane_id = tab.mouse_hover_pane_id.get(&client_id).copied();

        if tab.mouse_hover_effects {
            let previous_plugin_hover_pane_id = tab.plugin_hover_pane_id.get(&client_id).copied();
            let current_plugin_hover_pane_id = match pane_id {
                Some(pid) if matches!(pid, PaneId::Plugin(_)) => Some(pid),
                _ => None,
            };
            if let (Some(pid), Some(position)) = (current_plugin_hover_pane_id, position) {
                if let Some(pane) = tab.get_pane_with_id(pid) {
                    let relative_position = pane.relative_position(&position);
                    let _ = pane.mouse_event(
                        &MouseEvent::new_buttonless_motion(relative_position),
                        client_id,
                    );
                }
            }
            if previous_plugin_hover_pane_id != current_plugin_hover_pane_id {
                if let Some(previous_pid) = previous_plugin_hover_pane_id {
                    if let Some(pane) = tab.get_pane_with_id(previous_pid) {
                        let _ = pane.mouse_event(
                            &MouseEvent::new_buttonless_motion(Position::new(0, u16::MAX)),
                            client_id,
                        );
                    }
                }
                match current_plugin_hover_pane_id {
                    Some(pid) => {
                        tab.plugin_hover_pane_id.insert(client_id, pid);
                    },
                    None => {
                        tab.plugin_hover_pane_id.remove(&client_id);
                    },
                }
            }
        }
        match pane_id {
            Some(pid) => {
                if let Some(pane) = tab.get_pane_with_id(pid) {
                    let pane_is_selectable = pane.selectable();
                    if tab.advanced_mouse_actions && tab.mouse_hover_effects && pane_is_selectable {
                        tab.mouse_hover_pane_id.insert(client_id, pid);
                    } else if tab.advanced_mouse_actions || !tab.mouse_hover_effects {
                        tab.mouse_hover_pane_id.remove(&client_id);
                    }
                    tab.mouse_last_pane_id.insert(client_id, pid);
                    should_render = true;
                }
            },
            None => {
                tab.mouse_last_pane_id.remove(&client_id);
                let removed = tab.mouse_hover_pane_id.remove(&client_id);
                if removed.is_some() {
                    should_render = true;
                }
            },
        }

        if let Some(prev_pane_id) = previous_hover_pane_id {
            if Some(prev_pane_id) != pane_id {
                if let Some(pane) = tab.get_pane_with_id_mut(prev_pane_id) {
                    pane.set_hover_position(None);
                }
            }
        }

        if tab.mouse_help_text_visible.remove(&client_id).is_some() {
            should_render = true;
        }

        let mut mouse_effect = if should_render {
            MouseEffect::state_changed()
        } else {
            MouseEffect::default()
        };
        mouse_effect.leave_clipboard_message = true;
        Ok(mouse_effect)
    }

    fn execute_send_to_terminal(
        tab: &mut Tab,
        pane_id: PaneId,
        event: MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || format!("failed to send to terminal for pane {pane_id:?}");
        let mut should_render = false;
        let active_pane_id = tab
            .get_active_pane_id(client_id)
            .ok_or_else(|| anyhow!("Failed to find active pane"))?;
        if pane_id == active_pane_id {
            let pane = tab
                .get_pane_with_id(pane_id)
                .ok_or_else(|| anyhow!("Failed to find pane {pane_id:?}"))?;
            let relative_position = pane.relative_position(&event.position);
            let mut event_for_pane = event.clone();
            event_for_pane.position = relative_position;
            if let Some(mouse_event) = pane.mouse_event(&event_for_pane, client_id) {
                if !pane.position_is_on_frame(&event.position) {
                    tab.write_to_active_terminal(&None, mouse_event.into_bytes(), false, client_id)
                        .with_context(err_context)?;
                }
            }
            if clear_hover_for_client(tab, client_id) {
                should_render = true;
            }
            if event.event_type == MouseEventType::Motion {
                if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
                    if !pane.terminal_emulator_wants_mouse() {
                        let relative = pane.relative_position(&event.position);
                        if pane.set_hover_position(Some(relative)) {
                            should_render = true;
                        }
                    }
                }
            }

            if event.event_type == MouseEventType::Motion && tab.mouse_hover_effects {
                tab.last_mouse_activity_time
                    .insert(client_id, Instant::now());
                let entered_pane = tab.mouse_last_pane_id.get(&client_id) != Some(&pane_id);
                tab.mouse_last_pane_id.insert(client_id, pane_id);
                if entered_pane && tab.mouse_hover_tips {
                    let was_visible = tab
                        .mouse_help_text_visible
                        .get(&client_id)
                        .copied()
                        .unwrap_or(false);
                    tab.mouse_help_text_visible.insert(client_id, true);
                    if !was_visible {
                        should_render = true;
                    }

                    tab.senders
                        .send_to_background_jobs(BackgroundJob::ClearHelpText { client_id })
                        .with_context(err_context)?;
                }
            }
        }
        let mouse_effect = if should_render {
            MouseEffect::state_changed()
        } else {
            MouseEffect::default()
        };
        Ok(mouse_effect)
    }

    fn determine_mouse_action(event: &MouseEvent, ctx: &MouseEventContext) -> Result<MouseAction> {
        if ctx.drawing_pane {
            return Ok(match event.event_type {
                MouseEventType::Motion => MouseAction::ContinueDrawingPane {
                    position: event.position,
                },
                MouseEventType::Release => MouseAction::StopDrawingPane {
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            });
        }

        if ctx.pane_being_resized {
            return Ok(match event.event_type {
                MouseEventType::Motion => MouseAction::ContinueResize {
                    position: event.position,
                },
                MouseEventType::Release => MouseAction::StopResize {
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            });
        }

        if ctx.selecting_with_mouse {
            return Ok(match event.event_type {
                MouseEventType::Motion if event.left => MouseAction::UpdateSelection {
                    position: event.position,
                },
                MouseEventType::Release if event.left => MouseAction::EndSelection {
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            });
        }

        if ctx.pane_being_moved {
            return Ok(match event.event_type {
                MouseEventType::Motion if event.left => MouseAction::ContinueMovingFloatingPane {
                    position: event.position,
                },
                MouseEventType::Release if event.left => MouseAction::StopMovingFloatingPane {
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            });
        }

        if event.alt || event.event_type == MouseEventType::Press {
            if let Some(action) = Self::passthrough_pane_action(event, ctx) {
                return Ok(action);
            }
        }

        let button = mouse_button_of_event(event);
        let is_wheel = button.map(|button| button.is_wheel()).unwrap_or(false);

        if event.event_type != MouseEventType::Press && !is_wheel {
            let has_button = event.left || event.right || event.middle;
            if !has_button {
                if event.event_type == MouseEventType::Motion && !event.alt {
                    return Ok(Self::hover_action(event, ctx));
                }
                return Ok(MouseAction::NoAction);
            }
            return Ok(Self::follow_up_action(event, ctx));
        }

        let Some(button) = button else {
            return Ok(MouseAction::NoAction);
        };

        if button == MouseButton::Left && !event.alt {
            if let Some(details) = ctx.clicked_pane.as_ref() {
                if details.on_frame && details.on_close_button {
                    return Ok(MouseAction::ClosePane {
                        pane_id: details.pane_id,
                    });
                }
                if details.on_frame && details.frame_intercepted {
                    return Ok(MouseAction::FrameIntercepted {
                        pane_id: details.pane_id,
                    });
                }
            }
        }

        let on_frame = ctx
            .clicked_pane
            .as_ref()
            .map(|details| details.on_frame)
            .unwrap_or(false);
        let binding = ctx
            .mousebinds
            .resolve(
                ctx.input_mode,
                button,
                &mouse_modifiers_of_event(event),
                ctx.click_count,
                on_frame,
            )
            .map(|(_, binding)| binding.clone())
            .unwrap_or_else(|| MouseBinding::behaviour(MouseBehaviour::PassToApp));
        let app_first = binding.app_first();

        if !button.is_wheel() && app_first {
            if let Some(details) = ctx.clicked_pane.as_ref() {
                if Some(details.pane_id) == ctx.active_pane_id
                    && !details.on_frame
                    && details.terminal_wants_mouse
                {
                    return Ok(MouseAction::SendToTerminal {
                        pane_id: details.pane_id,
                        event: *event,
                    });
                }
            }
        }

        match binding.kind {
            MouseBindingKind::Actions(actions) => Ok(match ctx.pane_id_at_position {
                Some(pane_id) => MouseAction::RunActions { pane_id, actions },
                None => MouseAction::NoAction,
            }),
            MouseBindingKind::Behaviour(behaviour) => Ok(Self::behaviour_action(
                behaviour, app_first, button, event, ctx,
            )),
        }
    }

    fn passthrough_pane_action(event: &MouseEvent, ctx: &MouseEventContext) -> Option<MouseAction> {
        let passthrough_pane_id = ctx.passthrough_pane_id?;
        let details = ctx.clicked_pane.as_ref()?;
        if details.pane_id == passthrough_pane_id
            && !details.on_frame
            && details.terminal_wants_mouse
        {
            Some(MouseAction::SendToTerminal {
                pane_id: details.pane_id,
                event: *event,
            })
        } else {
            None
        }
    }

    fn follow_up_action(event: &MouseEvent, ctx: &MouseEventContext) -> MouseAction {
        match ctx.press_owner {
            Some(MousePressOwner::App(pane_id)) => MouseAction::SendToTerminal {
                pane_id,
                event: *event,
            },
            Some(MousePressOwner::Group) => {
                match (event.left, event.event_type, ctx.pane_id_at_position) {
                    (true, MouseEventType::Motion, Some(pane_id)) => MouseAction::GroupAdd(pane_id),
                    _ => MouseAction::NoAction,
                }
            },
            Some(MousePressOwner::Swallow) => MouseAction::NoAction,
            None => {
                if event.alt {
                    return match (event.left, event.event_type, ctx.pane_id_at_position) {
                        (true, MouseEventType::Motion, Some(pane_id)) => {
                            MouseAction::GroupAdd(pane_id)
                        },
                        _ => MouseAction::NoAction,
                    };
                }
                let Some(details) = &ctx.clicked_pane else {
                    return MouseAction::NoAction;
                };
                let is_active_pane = Some(details.pane_id) == ctx.active_pane_id;
                if is_active_pane && details.terminal_wants_mouse {
                    MouseAction::SendToTerminal {
                        pane_id: details.pane_id,
                        event: *event,
                    }
                } else {
                    MouseAction::NoAction
                }
            },
        }
    }

    fn hover_action(event: &MouseEvent, ctx: &MouseEventContext) -> MouseAction {
        let Some(pane_id) = ctx.pane_id_at_position else {
            return MouseAction::UpdateHover {
                pane_id: None,
                position: None,
            };
        };
        let is_active_pane = Some(pane_id) == ctx.active_pane_id;
        if is_active_pane {
            return MouseAction::SendToTerminal {
                pane_id,
                event: *event,
            };
        }
        if ctx.focus_follows_mouse {
            return MouseAction::FocusOnHover {
                pane_id,
                position: event.position,
            };
        }
        MouseAction::UpdateHover {
            pane_id: Some(pane_id),
            position: Some(event.position),
        }
    }

    fn behaviour_action(
        behaviour: MouseBehaviour,
        app_first: bool,
        button: MouseButton,
        event: &MouseEvent,
        ctx: &MouseEventContext,
    ) -> MouseAction {
        let details = ctx.clicked_pane.as_ref();
        let is_active = |pane_id: PaneId| Some(pane_id) == ctx.active_pane_id;
        match behaviour {
            MouseBehaviour::Click => {
                if button == MouseButton::Left {
                    Self::left_click_action(event, ctx)
                } else {
                    match details {
                        Some(details) if is_active(details.pane_id) => {
                            Self::pass_to_app_action(button, event, ctx)
                        },
                        _ => Self::focus_action(event, ctx),
                    }
                }
            },
            MouseBehaviour::Select => match details {
                Some(details) if button == MouseButton::Left && !details.on_frame => {
                    if is_active(details.pane_id) && !details.is_unselectable_plugin {
                        MouseAction::StartSelection {
                            pane_id: details.pane_id,
                            position: event.position,
                            modifiers: click_modifiers(event),
                        }
                    } else {
                        Self::left_click_action(event, ctx)
                    }
                },
                _ => MouseAction::NoAction,
            },
            MouseBehaviour::FocusPane => Self::focus_action(event, ctx),
            MouseBehaviour::MovePane => {
                let Some(details) = details else {
                    return MouseAction::NoAction;
                };
                if button != MouseButton::Left {
                    return MouseAction::NoAction;
                }
                let is_pinned_pane = ctx.pinned_selectable == Some(details.pane_id);
                if details.on_frame {
                    if ctx.floating_visible || is_pinned_pane {
                        return MouseAction::StartMovingFloatingPane {
                            position: event.position,
                        };
                    }
                    if let Some(edge) = details.edge {
                        return MouseAction::StartResize {
                            pane_id: details.pane_id,
                            edge,
                            is_floating: false,
                            position: event.position,
                        };
                    }
                    return MouseAction::NoAction;
                }
                if details.is_floating && (ctx.floating_visible || is_pinned_pane) {
                    return MouseAction::StartMovingFloatingPane {
                        position: event.position,
                    };
                }
                MouseAction::NoAction
            },
            MouseBehaviour::ResizePane => match details {
                Some(details) if button == MouseButton::Left && details.on_frame => {
                    match details.edge {
                        Some(edge) => MouseAction::StartResize {
                            pane_id: details.pane_id,
                            edge,
                            is_floating: details.is_floating,
                            position: event.position,
                        },
                        None => MouseAction::NoAction,
                    }
                },
                _ => MouseAction::NoAction,
            },
            MouseBehaviour::ToggleFullscreen => match details {
                Some(details) if !details.is_unselectable_plugin => MouseAction::ToggleFullscreen {
                    pane_id: details.pane_id,
                },
                _ => MouseAction::NoAction,
            },
            MouseBehaviour::GroupToggle => match ctx.pane_id_at_position {
                Some(pane_id) => MouseAction::GroupToggle(pane_id),
                None => MouseAction::NoAction,
            },
            MouseBehaviour::Ungroup => MouseAction::Ungroup,
            MouseBehaviour::ContextMenu => Self::determine_right_button_action(event, ctx),
            MouseBehaviour::Scroll(amount) => match (button, ctx.pane_id_at_position) {
                (MouseButton::ScrollUp, Some(pane_id)) => {
                    let (lines, reports) = wheel_steps(event, amount);
                    MouseAction::ScrollUp {
                        pane_id,
                        lines,
                        app_first,
                        reports,
                    }
                },
                (MouseButton::ScrollDown, Some(pane_id)) => {
                    let (lines, reports) = wheel_steps(event, amount);
                    MouseAction::ScrollDown {
                        pane_id,
                        lines,
                        app_first,
                        reports,
                    }
                },
                (MouseButton::ScrollLeft, Some(pane_id)) => MouseAction::ScrollLeft {
                    pane_id,
                    cols: amount,
                    app_first,
                },
                (MouseButton::ScrollRight, Some(pane_id)) => MouseAction::ScrollRight {
                    pane_id,
                    cols: amount,
                    app_first,
                },
                _ => MouseAction::NoAction,
            },
            MouseBehaviour::ScrollColumns(amount) => match (button, ctx.pane_id_at_position) {
                (MouseButton::ScrollUp | MouseButton::ScrollLeft, Some(pane_id)) => {
                    MouseAction::ScrollLeft {
                        pane_id,
                        cols: amount,
                        app_first,
                    }
                },
                (MouseButton::ScrollDown | MouseButton::ScrollRight, Some(pane_id)) => {
                    MouseAction::ScrollRight {
                        pane_id,
                        cols: amount,
                        app_first,
                    }
                },
                _ => MouseAction::NoAction,
            },
            MouseBehaviour::ScrollToPrompt(direction) => {
                if !ctx.advanced_mouse_actions {
                    return MouseAction::NoAction;
                }
                match (direction, ctx.pane_id_at_position) {
                    (PromptDirection::Previous, Some(pane_id)) => {
                        MouseAction::ScrollToPreviousPrompt { pane_id, app_first }
                    },
                    (PromptDirection::Next, Some(pane_id)) => {
                        MouseAction::ScrollToNextPrompt { pane_id, app_first }
                    },
                    _ => MouseAction::NoAction,
                }
            },
            MouseBehaviour::ResizeScroll(direction) => {
                if !ctx.mouse_scroll_resize {
                    return MouseAction::NoAction;
                }
                match (direction, ctx.pane_id_at_position) {
                    (ResizeScrollDirection::Increase, Some(pane_id)) => {
                        MouseAction::ResizeScrollUp { pane_id }
                    },
                    (ResizeScrollDirection::Decrease, Some(pane_id)) => {
                        MouseAction::ResizeScrollDown { pane_id }
                    },
                    _ => MouseAction::NoAction,
                }
            },
            MouseBehaviour::DrawFloatingPane(plugin) => match details {
                Some(details) if button == MouseButton::Left && !details.is_unselectable_plugin => {
                    MouseAction::StartDrawingPane {
                        pane_id: details.pane_id,
                        position: event.position,
                        plugin,
                    }
                },
                _ => Self::pass_to_app_action(button, event, ctx),
            },
            MouseBehaviour::PassToApp => Self::pass_to_app_action(button, event, ctx),
            MouseBehaviour::Ignore => MouseAction::NoAction,
        }
    }

    fn clicked_pinned_unselectable_plugin(ctx: &MouseEventContext) -> bool {
        match (&ctx.clicked_pane, ctx.pinned_unselectable) {
            (Some(details), Some(pinned_id)) => {
                details.is_unselectable_plugin && details.pane_id == pinned_id && !details.on_frame
            },
            _ => false,
        }
    }

    fn focus_action(event: &MouseEvent, ctx: &MouseEventContext) -> MouseAction {
        let Some(details) = &ctx.clicked_pane else {
            return MouseAction::NoAction;
        };
        if !ctx.floating_visible {
            if let Some(pinned_id) = ctx.pinned_selectable {
                return MouseAction::ShowFloatingPanesAndFocus {
                    pane_id: pinned_id,
                    click_through: None,
                };
            }
            if ctx.pinned_unselectable.is_some() && !Self::clicked_pinned_unselectable_plugin(ctx) {
                return MouseAction::NoAction;
            }
        }
        if Some(details.pane_id) == ctx.active_pane_id && !details.is_unselectable_plugin {
            return MouseAction::NoAction;
        }
        MouseAction::FocusPane {
            pane_id: details.pane_id,
            position: event.position,
        }
    }

    fn left_click_action(event: &MouseEvent, ctx: &MouseEventContext) -> MouseAction {
        let Some(details) = &ctx.clicked_pane else {
            return MouseAction::NoAction;
        };

        let is_active_pane = Some(details.pane_id) == ctx.active_pane_id;
        let is_pinned_pane = ctx
            .pinned_selectable
            .map(|id| id == details.pane_id)
            .unwrap_or(false);

        if details.on_frame {
            let should_start_moving = ctx.floating_visible || is_pinned_pane;
            if should_start_moving {
                return MouseAction::StartMovingFloatingPane {
                    position: event.position,
                };
            }

            if let Some(edge) = details.edge {
                return MouseAction::StartResize {
                    pane_id: details.pane_id,
                    edge,
                    is_floating: false,
                    position: event.position,
                };
            }
        }

        if is_active_pane {
            return MouseAction::StartSelection {
                pane_id: details.pane_id,
                position: event.position,
                modifiers: click_modifiers(event),
            };
        }

        if !ctx.floating_visible {
            if let Some(pinned_id) = ctx.pinned_selectable {
                // (a pinned pane takes the click that focuses it like any other pane)
                let click_through =
                    (ctx.mouse_click_through && !ctx.focus_follows_mouse).then_some(*event);
                return MouseAction::ShowFloatingPanesAndFocus {
                    pane_id: pinned_id,
                    click_through,
                };
            }
            if Self::clicked_pinned_unselectable_plugin(ctx) {
                return MouseAction::FocusPane {
                    pane_id: details.pane_id,
                    position: event.position,
                };
            }
            if ctx.pinned_unselectable.is_some() {
                return MouseAction::NoAction;
            }
        }

        if ctx.mouse_click_through && !ctx.focus_follows_mouse {
            MouseAction::FocusPaneAndClickThrough {
                pane_id: details.pane_id,
                position: event.position,
                event: *event,
            }
        } else {
            MouseAction::FocusPane {
                pane_id: details.pane_id,
                position: event.position,
            }
        }
    }

    fn pass_to_app_action(
        button: MouseButton,
        event: &MouseEvent,
        ctx: &MouseEventContext,
    ) -> MouseAction {
        if button.is_wheel() {
            let Some(pane_id) = ctx.pane_id_at_position else {
                return MouseAction::NoAction;
            };
            let is_plugin = matches!(pane_id, PaneId::Plugin(_));
            if is_plugin || Some(pane_id) == ctx.active_pane_id {
                return MouseAction::PassWheelToApp { pane_id, button };
            }
            return MouseAction::NoAction;
        }
        let Some(details) = &ctx.clicked_pane else {
            return MouseAction::NoAction;
        };
        if details.is_unselectable_plugin {
            return match button {
                MouseButton::Left => MouseAction::FocusPane {
                    pane_id: details.pane_id,
                    position: event.position,
                },
                MouseButton::Right => MouseAction::ForwardRightClickToPlugin {
                    pane_id: details.pane_id,
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            };
        }
        if Some(details.pane_id) != ctx.active_pane_id {
            return MouseAction::NoAction;
        }
        if matches!(details.pane_id, PaneId::Plugin(_)) {
            return match button {
                MouseButton::Left if !details.on_frame => MouseAction::StartSelection {
                    pane_id: details.pane_id,
                    position: event.position,
                    modifiers: click_modifiers(event),
                },
                MouseButton::Right if !details.on_frame => MouseAction::ForwardRightClickToPlugin {
                    pane_id: details.pane_id,
                    position: event.position,
                },
                _ => MouseAction::NoAction,
            };
        }
        MouseAction::SendToTerminal {
            pane_id: details.pane_id,
            event: *event,
        }
    }

    fn determine_right_button_action(event: &MouseEvent, ctx: &MouseEventContext) -> MouseAction {
        let menu = Self::determine_right_button_action_ignoring_paths(event, ctx);
        let pane_id = match ctx.clicked_pane.as_ref() {
            Some(details) if details.on_frame => return menu,
            Some(details) => details.pane_id,
            None => match ctx.pane_id_at_position {
                Some(pane_id) => pane_id,
                None => return menu,
            },
        };
        if !matches!(pane_id, PaneId::Terminal(_)) || event.event_type != MouseEventType::Press {
            return menu;
        }
        // copying the selection and pasting (see the `pane_right_click` option)
        let copy_and_paste = match ctx.pane_right_click {
            PaneRightClick::CopyPaste | PaneRightClick::CopyMenu => true,
            PaneRightClick::Menu => !ctx.context_menu_enabled,
            PaneRightClick::MenuOnly => false,
        };
        if copy_and_paste && ctx.pane_at_position_has_selection {
            return MouseAction::CopySelection { pane_id };
        }
        let menu_instead_of_paste =
            ctx.pane_right_click == PaneRightClick::CopyMenu && ctx.context_menu_enabled;
        let otherwise = if copy_and_paste && !menu_instead_of_paste {
            MouseAction::PasteClipboard { pane_id }
        } else {
            menu
        };
        if detected_paths::mode() == PathDetectionMode::Off {
            return otherwise;
        }
        MouseAction::DetectedPathMenuOr {
            pane_id,
            position: event.position,
            otherwise: Box::new(otherwise),
        }
    }

    fn determine_right_button_action_ignoring_paths(
        event: &MouseEvent,
        ctx: &MouseEventContext,
    ) -> MouseAction {
        // (a plugin that handles right clicks itself: see `set_plugin_right_clicks`)
        if let Some(details) = ctx.clicked_pane.as_ref() {
            if let PaneId::Plugin(id) = details.pane_id {
                if !details.on_frame
                    && event.event_type == MouseEventType::Press
                    && plugin_handles_right_clicks(id)
                {
                    return MouseAction::ForwardRightClickToPlugin {
                        pane_id: details.pane_id,
                        position: event.position,
                    };
                }
            }
        }
        if !ctx.context_menu_enabled {
            return match ctx.pane_id_at_position {
                Some(pane_id) if Some(pane_id) == ctx.active_pane_id => {
                    MouseAction::SendToTerminal {
                        pane_id,
                        event: *event,
                    }
                },
                _ => MouseAction::NoAction,
            };
        }
        let Some(details) = ctx.clicked_pane.as_ref() else {
            return MouseAction::NoAction;
        };
        if event.event_type != MouseEventType::Press {
            return MouseAction::NoAction;
        }
        if details.is_unselectable_plugin {
            return MouseAction::ForwardRightClickToPlugin {
                pane_id: details.pane_id,
                position: event.position,
            };
        }
        let kind = if details.on_frame {
            ContextMenuKind::PaneFrame
        } else {
            ContextMenuKind::Pane
        };
        MouseAction::OpenContextMenu {
            kind,
            pane_id: details.pane_id,
            is_floating: details.is_floating,
            position: event.position,
            on_stack_titles: details.on_stack_titles,
        }
    }

    fn unselectable_pane_at_position<'a>(
        tab: &'a mut Tab,
        point: &Position,
    ) -> Option<&'a mut Box<dyn Pane>> {
        Self::get_pane_at(tab, point, false)
            .ok()
            .flatten()
            .filter(|pane| !pane.selectable())
    }

    fn focus_pane_at(tab: &mut Tab, point: &Position, client_id: ClientId) -> Result<()> {
        let err_context =
            || format!("failed to focus pane at position {point:?} for client {client_id}");

        if tab.floating_panes.panes_are_visible() {
            if let Some(clicked_pane) = tab
                .floating_panes
                .get_pane_id_at(point, true)
                .with_context(err_context)?
            {
                tab.floating_panes.focus_pane(clicked_pane, client_id);
                tab.set_pane_active_at(clicked_pane);
                return Ok(());
            }
        }
        if tab.floating_panes.has_pinned_panes() {
            let search_selectable = false;
            if let Some(pane_id) = tab
                .floating_panes
                .get_pinned_pane_id_at(point, search_selectable)
                .with_context(err_context)?
            {
                tab.floating_panes.focus_pane(pane_id, client_id);
                tab.set_pane_active_at(pane_id);
                tab.show_floating_panes();
                return Ok(());
            }
        }
        if let Some(clicked_pane) = tab.get_pane_id_at(point, true).with_context(err_context)? {
            if !tab.focus_hidden_stack_list_member(clicked_pane, client_id) {
                tab.tiled_panes.focus_pane(clicked_pane, client_id);
            }
            tab.set_pane_active_at(clicked_pane);
            if tab.floating_panes.panes_are_visible() {
                tab.hide_floating_panes();
                tab.set_force_render();
            }
        }
        Ok(())
    }

    pub(crate) fn handle_scrollwheel_up(
        tab: &mut Tab,
        point: &Position,
        lines: usize,
        app_first: bool,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        Self::scroll_wheel_up(tab, point, lines, app_first, 1, client_id)
    }

    fn scroll_wheel_up(
        tab: &mut Tab,
        point: &Position,
        lines: usize,
        app_first: bool,
        reports: usize,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || {
            format!("failed to handle scrollwheel up at position {point:?} for client {client_id}")
        };

        if let Some(pane) = Self::get_pane_at(tab, point, false).with_context(err_context)? {
            let relative_position = pane.relative_position(point);
            let app_report = if app_first {
                pane.mouse_scroll_up(&relative_position)
            } else {
                None
            };
            if let Some(mouse_event) = app_report {
                for _ in 0..reports {
                    tab.write_to_terminal_at(mouse_event.clone().into_bytes(), point, client_id)
                        .with_context(err_context)?;
                }
            } else if app_first && pane.is_alternate_mode_active() {
                // separate writes so each sequence gets adjusted for cursor keys mode
                for _ in 0..lines {
                    tab.write_to_terminal_at("\u{1b}[A".as_bytes().to_owned(), point, client_id)
                        .with_context(err_context)?;
                }
            } else {
                pane.scroll_up(lines, client_id);
            }
        }
        Ok(MouseEffect::default())
    }

    pub(crate) fn handle_scrollwheel_down(
        tab: &mut Tab,
        point: &Position,
        lines: usize,
        app_first: bool,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        Self::scroll_wheel_down(tab, point, lines, app_first, 1, client_id)
    }

    fn scroll_wheel_down(
        tab: &mut Tab,
        point: &Position,
        lines: usize,
        app_first: bool,
        reports: usize,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || {
            format!(
                "failed to handle scrollwheel down at position {point:?} for client {client_id}"
            )
        };

        if let Some(pane) = Self::get_pane_at(tab, point, false).with_context(err_context)? {
            let relative_position = pane.relative_position(point);
            let app_report = if app_first {
                pane.mouse_scroll_down(&relative_position)
            } else {
                None
            };
            if let Some(mouse_event) = app_report {
                for _ in 0..reports {
                    tab.write_to_terminal_at(mouse_event.clone().into_bytes(), point, client_id)
                        .with_context(err_context)?;
                }
            } else if app_first && pane.is_alternate_mode_active() {
                // separate writes so each sequence gets adjusted for cursor keys mode
                for _ in 0..lines {
                    tab.write_to_terminal_at("\u{1b}[B".as_bytes().to_owned(), point, client_id)
                        .with_context(err_context)?;
                }
            } else {
                pane.scroll_down(lines, client_id);
                if !pane.is_scrolled() {
                    if let PaneId::Terminal(pid) = pane.pid() {
                        tab.process_pending_vte_events(pid)
                            .with_context(err_context)?;
                    }
                }
            }
        }
        Ok(MouseEffect::default())
    }

    fn handle_prompt_jump(
        tab: &mut Tab,
        pane_id: PaneId,
        to_previous_prompt: bool,
        app_first: bool,
        event: &MouseEvent,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context =
            || format!("failed to jump to prompt in pane {pane_id:?} for client {client_id}");

        let report_for_pane = tab
            .get_pane_with_id(pane_id)
            .filter(|_| app_first)
            .and_then(|pane| {
                let mut event_for_pane = *event;
                event_for_pane.position = pane.relative_position(&event.position);
                pane.mouse_event(&event_for_pane, client_id)
            });
        if let Some(report_for_pane) = report_for_pane {
            tab.write_to_terminal_at(report_for_pane.into_bytes(), &event.position, client_id)
                .with_context(err_context)?;
            return Ok(MouseEffect::default());
        }

        if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
            if to_previous_prompt {
                pane.scroll_to_previous_prompt(client_id);
            } else {
                pane.scroll_to_next_prompt(client_id);
            }
        }
        Ok(MouseEffect::state_changed())
    }

    pub(crate) fn handle_scrollwheel_left(
        tab: &mut Tab,
        point: &Position,
        cols: usize,
        app_first: bool,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || {
            format!(
                "failed to handle scrollwheel left at position {point:?} for client {client_id}"
            )
        };

        if let Some(pane) = Self::get_pane_at(tab, point, false).with_context(err_context)? {
            let relative_position = pane.relative_position(point);
            let app_report = if app_first {
                pane.mouse_scroll_left(&relative_position)
            } else {
                None
            };
            if let Some(mouse_event) = app_report {
                tab.write_to_terminal_at(mouse_event.into_bytes(), point, client_id)
                    .with_context(err_context)?;
            } else {
                pane.scroll_left(cols, client_id);
                if !pane.is_scrolled() {
                    if let PaneId::Terminal(pid) = pane.pid() {
                        tab.process_pending_vte_events(pid)
                            .with_context(err_context)?;
                    }
                }
            }
        }
        Ok(MouseEffect::default())
    }

    pub(crate) fn handle_scrollwheel_right(
        tab: &mut Tab,
        point: &Position,
        cols: usize,
        app_first: bool,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || {
            format!(
                "failed to handle scrollwheel right at position {point:?} for client {client_id}"
            )
        };

        if let Some(pane) = Self::get_pane_at(tab, point, false).with_context(err_context)? {
            let relative_position = pane.relative_position(point);
            let app_report = if app_first {
                pane.mouse_scroll_right(&relative_position)
            } else {
                None
            };
            if let Some(mouse_event) = app_report {
                tab.write_to_terminal_at(mouse_event.into_bytes(), point, client_id)
                    .with_context(err_context)?;
            } else {
                pane.scroll_right(cols, client_id);
                if !pane.is_scrolled() {
                    if let PaneId::Terminal(pid) = pane.pid() {
                        tab.process_pending_vte_events(pid)
                            .with_context(err_context)?;
                    }
                }
            }
        }
        Ok(MouseEffect::default())
    }
    fn handle_resize_scroll_up(
        tab: &mut Tab,
        pane_id: PaneId,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || format!("failed to handle resize scroll up for pane {pane_id:?}");

        let is_floating = tab.floating_panes.panes_contain(&pane_id);

        let strategy = ResizeStrategy {
            resize: Resize::Increase,
            direction: None,
            invert_on_boundaries: false,
        };

        if is_floating {
            Self::resize_floating_pane_with_strategies(tab, pane_id, &[strategy], (5, 2))
                .with_context(err_context)?;
            tab.swap_layouts.set_is_floating_damaged();
        } else {
            let active_pane_id = tab
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("Failed to find active pane"))?;

            tab.dissolve_stack_lists_for_classic_mutation();
            Self::resize_tiled_pane_with_stacked_resize(tab, active_pane_id, &strategy)
                .with_context(err_context)?;
            tab.tiled_panes.reapply_pane_frames();
            tab.swap_layouts.set_is_tiled_damaged();
        }

        tab.set_force_render();
        Ok(MouseEffect::pane_resized())
    }

    fn handle_resize_scroll_down(
        tab: &mut Tab,
        pane_id: PaneId,
        client_id: ClientId,
    ) -> Result<MouseEffect> {
        let err_context = || format!("failed to handle resize scroll down for pane {pane_id:?}");

        let is_floating = tab.floating_panes.panes_contain(&pane_id);

        let strategy = ResizeStrategy {
            resize: Resize::Decrease,
            direction: None,
            invert_on_boundaries: false,
        };

        if is_floating {
            Self::resize_floating_pane_with_strategies(tab, pane_id, &[strategy], (5, 2))
                .with_context(err_context)?;
            tab.swap_layouts.set_is_floating_damaged();
        } else {
            let active_pane_id = tab
                .get_active_pane_id(client_id)
                .ok_or_else(|| anyhow!("Failed to find active pane"))?;

            tab.dissolve_stack_lists_for_classic_mutation();
            Self::resize_tiled_pane_with_stacked_resize(tab, active_pane_id, &strategy)
                .with_context(err_context)?;
            tab.tiled_panes.reapply_pane_frames();
            tab.swap_layouts.set_is_tiled_damaged();
        }

        tab.set_force_render();
        Ok(MouseEffect::pane_resized())
    }

    pub(super) fn get_pane_at<'a>(
        tab: &'a mut Tab,
        point: &Position,
        search_selectable: bool,
    ) -> Result<Option<&'a mut Box<dyn Pane>>> {
        let err_context = || format!("failed to get pane at position {point:?}");

        if tab.floating_panes.panes_are_visible() {
            if let Some(pane_id) = tab
                .floating_panes
                .get_pane_id_at(point, search_selectable)
                .with_context(err_context)?
            {
                return Ok(tab.floating_panes.get_pane_mut(pane_id));
            }
        } else if tab.floating_panes.has_pinned_panes() {
            if let Some(pane_id) = tab
                .floating_panes
                .get_pinned_pane_id_at(point, search_selectable)
                .with_context(err_context)?
            {
                return Ok(tab.floating_panes.get_pane_mut(pane_id));
            }
        }
        if let Some(pane_id) = tab
            .get_pane_id_at(point, search_selectable)
            .with_context(err_context)?
        {
            Ok(tab.get_pane_with_id_mut(pane_id))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn set_mouse_selection_support(
        tab: &mut Tab,
        pane_id: PaneId,
        selection_support: bool,
    ) {
        if let Some(pane) = tab.get_pane_with_id_mut(pane_id) {
            pane.set_mouse_selection_support(selection_support);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse_event_context(mouse_scroll_resize: bool) -> MouseEventContext {
        MouseEventContext {
            pane_id_at_position: Some(PaneId::Terminal(1)),
            active_pane_id: Some(PaneId::Terminal(1)),
            floating_visible: false,
            pane_being_resized: false,
            selecting_with_mouse: false,
            pane_being_moved: false,
            drawing_pane: false,
            clicked_pane: None,
            advanced_mouse_actions: true,
            pinned_selectable: None,
            pinned_unselectable: None,
            focus_follows_mouse: false,
            mouse_click_through: false,
            mouse_scroll_resize,
            passthrough_pane_id: None,
            context_menu_enabled: true,
            mousebinds: zellij_utils::input::config_settings::default_config()
                .mousebinds
                .clone(),
            input_mode: InputMode::Normal,
            click_count: 1,
            press_owner: None,
            pane_at_position_has_selection: false,
            // (upstream's right clicks; the tests of the other choices set it)
            pane_right_click: PaneRightClick::MenuOnly,
        }
    }

    fn custom_mousebinds(text: &str) -> Arc<Mousebinds> {
        zellij_utils::input::config::Config::from_kdl(
            text,
            Some(zellij_utils::input::config::Config::from_default_assets().unwrap()),
        )
        .unwrap()
        .mousebinds
        .clone()
    }

    fn record(
        button: MouseButton,
        modifiers: &[KeyModifier],
        position: Position,
        time: Instant,
        count: u8,
    ) -> MouseClickRecord {
        MouseClickRecord {
            button,
            modifiers: modifiers.iter().copied().collect(),
            position,
            time,
            count,
        }
    }

    #[test]
    fn dragging_a_dock_border_toward_the_tabs_makes_the_dock_bigger() {
        let at = |line: i32, column: u16| Position::new(line, column);
        // a right dock's border dragged 15 columns left, then past its edge
        assert_eq!(
            MouseHandler::dragged_dock_size(DockSide::Right, at(5, 94), 46, at(5, 79)),
            61
        );
        assert_eq!(
            MouseHandler::dragged_dock_size(DockSide::Right, at(5, 94), 46, at(5, 139)),
            1
        );
        assert_eq!(
            MouseHandler::dragged_dock_size(DockSide::Left, at(5, 40), 40, at(5, 50)),
            50
        );
        assert_eq!(
            MouseHandler::dragged_dock_size(DockSide::Bottom, at(30, 10), 12, at(25, 10)),
            17
        );
    }

    #[test]
    fn a_quick_second_click_on_the_same_cell_counts_up_to_three_then_starts_again() {
        let now = Instant::now();
        let position = Position::new(2, 3);
        let none = BTreeSet::new();
        assert_eq!(
            next_click_count(None, MouseButton::Left, &none, position, now),
            1
        );
        for (previous_count, expected) in [(1, 2), (2, 3), (3, 1)] {
            let previous = record(MouseButton::Left, &[], position, now, previous_count);
            assert_eq!(
                next_click_count(Some(&previous), MouseButton::Left, &none, position, now),
                expected
            );
        }
    }

    #[test]
    fn a_different_button_modifier_cell_or_a_late_click_starts_counting_again() {
        let now = Instant::now();
        let position = Position::new(2, 3);
        let none = BTreeSet::new();
        let previous = record(MouseButton::Left, &[], position, now, 1);
        assert_eq!(
            next_click_count(Some(&previous), MouseButton::Right, &none, position, now),
            1
        );
        let ctrl: BTreeSet<KeyModifier> = [KeyModifier::Ctrl].into_iter().collect();
        assert_eq!(
            next_click_count(Some(&previous), MouseButton::Left, &ctrl, position, now),
            1
        );
        assert_eq!(
            next_click_count(
                Some(&previous),
                MouseButton::Left,
                &none,
                Position::new(2, 4),
                now
            ),
            1
        );
        let late = now + std::time::Duration::from_millis(CLICK_TIME_THRESHOLD_MS as u64 + 1);
        assert_eq!(
            next_click_count(Some(&previous), MouseButton::Left, &none, position, late),
            1
        );
        let in_time = now + std::time::Duration::from_millis(CLICK_TIME_THRESHOLD_MS as u64);
        assert_eq!(
            next_click_count(Some(&previous), MouseButton::Left, &none, position, in_time),
            2
        );
    }

    #[test]
    fn scroll_columns_on_the_vertical_wheel_scrolls_sideways() {
        let mut context = context_with(clicked(PaneId::Terminal(1)));
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"ScrollUp\" { ScrollColumns 5; }\n        bind \"ScrollDown\" { ScrollColumns 6; }\n    }\n}\n",
        );
        let position = Position::new(3, 4);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_up_event(position),
                &context
            )
            .unwrap(),
            MouseAction::ScrollLeft {
                pane_id: PaneId::Terminal(1),
                cols: 5,
                app_first: true,
            }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_down_event(position),
                &context
            )
            .unwrap(),
            MouseAction::ScrollRight {
                pane_id: PaneId::Terminal(1),
                cols: 6,
                app_first: true,
            }
        );
    }

    #[test]
    fn app_first_false_on_the_wheel_is_carried_to_the_scroll_action() {
        let mut details = clicked(PaneId::Terminal(1));
        details.terminal_wants_mouse = true;
        let mut context = context_with(details);
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"ScrollUp\" app_first=false { Scroll 2; }\n    }\n}\n",
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_up_event(Position::new(3, 4)),
                &context
            )
            .unwrap(),
            MouseAction::ScrollUp {
                pane_id: PaneId::Terminal(1),
                lines: 2,
                app_first: false,
                reports: 1,
            }
        );
    }

    #[test]
    fn move_pane_dragged_from_inside_a_visible_floating_pane_starts_moving_it() {
        let mut details = clicked(PaneId::Terminal(2));
        details.is_floating = true;
        let mut context = context_with(details);
        context.floating_visible = true;
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"Alt Left\" { MovePane; }\n    }\n}\n",
        );
        let position = Position::new(3, 4);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_left_press_with_alt_event(position),
                &context
            )
            .unwrap(),
            MouseAction::StartMovingFloatingPane { position }
        );
    }

    #[test]
    fn move_pane_inside_a_tiled_pane_does_nothing() {
        let mut context = context_with(clicked(PaneId::Terminal(1)));
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"Alt Left\" { MovePane; }\n    }\n}\n",
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_left_press_with_alt_event(Position::new(3, 4)),
                &context
            )
            .unwrap(),
            MouseAction::NoAction
        );
    }

    #[test]
    fn disabled_ctrl_scroll_does_not_fall_through_to_regular_scrolling() {
        let context = mouse_event_context(false);
        let position = Position::new(1, 1);
        let events = [
            MouseEvent::new_ctrl_scroll_up_event(position),
            MouseEvent::new_ctrl_scroll_down_event(position),
        ];

        for event in events {
            assert_eq!(
                MouseHandler::determine_mouse_action(&event, &context).unwrap(),
                MouseAction::NoAction
            );
        }
    }

    fn clicked(pane_id: PaneId) -> ClickedPaneDetails {
        ClickedPaneDetails {
            pane_id,
            on_frame: false,
            on_stack_titles: false,
            frame_intercepted: false,
            on_close_button: false,
            edge: None,
            is_floating: false,
            terminal_wants_mouse: false,
            is_unselectable_plugin: false,
        }
    }

    fn context_with(details: ClickedPaneDetails) -> MouseEventContext {
        let mut context = mouse_event_context(true);
        context.pane_id_at_position = Some(details.pane_id);
        context.clicked_pane = Some(details);
        context
    }

    // right clicks on terminal content first look for a detected path there
    fn without_path_menu(action: MouseAction) -> MouseAction {
        match action {
            MouseAction::DetectedPathMenuOr { otherwise, .. } => *otherwise,
            action => action,
        }
    }

    fn open_menu(kind: ContextMenuKind, pane_id: PaneId, position: Position) -> MouseAction {
        MouseAction::OpenContextMenu {
            kind,
            pane_id,
            is_floating: false,
            position,
            on_stack_titles: false,
        }
    }

    #[test]
    fn right_press_on_focused_pane_without_mouse_reporting_opens_menu() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(1)));
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            without_path_menu(MouseHandler::determine_mouse_action(&event, &context).unwrap()),
            open_menu(ContextMenuKind::Pane, PaneId::Terminal(1), position)
        );
    }

    #[test]
    fn right_button_events_go_to_a_focused_program_that_wants_the_mouse() {
        let position = Position::new(3, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.terminal_wants_mouse = true;
        let context = context_with(details);
        for event in [
            MouseEvent::new_right_press_event(position),
            MouseEvent::new_right_motion_event(position),
            MouseEvent::new_right_release_event(position),
        ] {
            assert_eq!(
                MouseHandler::determine_mouse_action(&event, &context).unwrap(),
                MouseAction::SendToTerminal {
                    pane_id: PaneId::Terminal(1),
                    event,
                }
            );
        }
    }

    #[test]
    fn right_motion_and_release_without_mouse_reporting_do_nothing() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(1)));
        for event in [
            MouseEvent::new_right_motion_event(position),
            MouseEvent::new_right_release_event(position),
        ] {
            assert_eq!(
                MouseHandler::determine_mouse_action(&event, &context).unwrap(),
                MouseAction::NoAction
            );
        }
    }

    #[test]
    fn right_press_on_unfocused_pane_opens_menu_without_focusing_it() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(2)));
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            without_path_menu(MouseHandler::determine_mouse_action(&event, &context).unwrap()),
            open_menu(ContextMenuKind::Pane, PaneId::Terminal(2), position)
        );
    }

    #[test]
    fn right_press_on_frame_of_mouse_program_opens_frame_menu() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.terminal_wants_mouse = true;
        details.on_frame = true;
        let context = context_with(details);
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            open_menu(ContextMenuKind::PaneFrame, PaneId::Terminal(1), position)
        );
    }

    #[test]
    fn right_press_on_pin_button_opens_frame_menu_instead_of_toggling_pin() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.on_frame = true;
        details.frame_intercepted = true;
        details.is_floating = true;
        let context = context_with(details);
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::OpenContextMenu {
                kind: ContextMenuKind::PaneFrame,
                pane_id: PaneId::Terminal(1),
                is_floating: true,
                position,
                on_stack_titles: false,
            }
        );
    }

    #[test]
    fn right_press_on_bar_is_forwarded_to_the_bar_plugin() {
        let position = Position::new(0, 10);
        let mut details = clicked(PaneId::Plugin(7));
        details.is_unselectable_plugin = true;
        let context = context_with(details);
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::ForwardRightClickToPlugin {
                pane_id: PaneId::Plugin(7),
                position,
            }
        );
    }

    #[test]
    fn right_press_outside_any_pane_does_nothing() {
        let mut context = mouse_event_context(true);
        context.pane_id_at_position = None;
        let event = MouseEvent::new_right_press_event(Position::new(3, 4));
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::NoAction
        );
    }

    #[test]
    fn alt_right_press_still_ungroups() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(1)));
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_right_press_with_alt_event(position),
                &context
            )
            .unwrap(),
            MouseAction::Ungroup
        );
    }

    #[test]
    fn plain_middle_press_on_focused_pane_is_still_sent_to_the_pane() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(1)));
        let event = MouseEvent::new_middle_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::SendToTerminal {
                pane_id: PaneId::Terminal(1),
                event,
            }
        );
    }

    fn menu_off(details: ClickedPaneDetails) -> MouseEventContext {
        let mut context = context_with(details);
        context.context_menu_enabled = false;
        context
    }

    fn right_press_with(
        pane_right_click: PaneRightClick,
        context_menu_enabled: bool,
        has_selection: bool,
    ) -> MouseAction {
        let mut context = context_with(clicked(PaneId::Terminal(1)));
        if !context_menu_enabled {
            context = menu_off(clicked(PaneId::Terminal(1)));
        }
        context.pane_right_click = pane_right_click;
        context.pane_at_position_has_selection = has_selection;
        let event = MouseEvent::new_right_press_event(Position::new(3, 4));
        without_path_menu(MouseHandler::determine_mouse_action(&event, &context).unwrap())
    }

    #[test]
    fn pane_right_click_choices_copy_paste_or_open_the_menu() {
        let pane_id = PaneId::Terminal(1);
        let copy = MouseAction::CopySelection { pane_id };
        let paste = MouseAction::PasteClipboard { pane_id };
        let menu = open_menu(ContextMenuKind::Pane, pane_id, Position::new(3, 4));
        // copy-paste: copies or pastes, whether the context menu is on or off
        assert_eq!(
            right_press_with(PaneRightClick::CopyPaste, true, true),
            copy
        );
        assert_eq!(
            right_press_with(PaneRightClick::CopyPaste, true, false),
            paste
        );
        assert_eq!(
            right_press_with(PaneRightClick::CopyPaste, false, false),
            paste
        );
        // copy-menu: copies, else the context menu (pastes when the menu is off)
        assert_eq!(right_press_with(PaneRightClick::CopyMenu, true, true), copy);
        assert_eq!(
            right_press_with(PaneRightClick::CopyMenu, true, false),
            menu
        );
        assert_eq!(
            right_press_with(PaneRightClick::CopyMenu, false, false),
            paste
        );
        // menu: the context menu, as copy-paste when the menu is off
        assert_eq!(right_press_with(PaneRightClick::Menu, true, true), menu);
        assert_eq!(right_press_with(PaneRightClick::Menu, false, true), copy);
        assert_eq!(right_press_with(PaneRightClick::Menu, false, false), paste);
        // menu-only: the context menu, and nothing of ours when it is off
        assert_eq!(right_press_with(PaneRightClick::MenuOnly, true, true), menu);
        assert!(matches!(
            right_press_with(PaneRightClick::MenuOnly, false, true),
            MouseAction::SendToTerminal { .. }
        ));
    }

    #[test]
    fn with_the_menu_off_a_right_press_on_the_focused_pane_goes_to_the_pane() {
        let position = Position::new(3, 4);
        let context = menu_off(clicked(PaneId::Terminal(1)));
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            without_path_menu(MouseHandler::determine_mouse_action(&event, &context).unwrap()),
            MouseAction::SendToTerminal {
                pane_id: PaneId::Terminal(1),
                event,
            }
        );
    }

    #[test]
    fn with_the_menu_off_a_right_press_on_the_focused_pane_frame_goes_to_the_pane() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.on_frame = true;
        let context = menu_off(details);
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::SendToTerminal {
                pane_id: PaneId::Terminal(1),
                event,
            }
        );
    }

    #[test]
    fn with_the_menu_off_a_right_press_on_an_unfocused_pane_is_dropped() {
        let position = Position::new(3, 4);
        let context = menu_off(clicked(PaneId::Terminal(2)));
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            without_path_menu(MouseHandler::determine_mouse_action(&event, &context).unwrap()),
            MouseAction::NoAction
        );
    }

    #[test]
    fn with_the_menu_off_a_right_press_on_a_bar_is_not_forwarded_to_the_bar() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Plugin(7));
        details.is_unselectable_plugin = true;
        let context = menu_off(details);
        let event = MouseEvent::new_right_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::NoAction
        );
    }

    #[test]
    fn with_the_menu_off_alt_right_press_still_ungroups_and_alt_middle_does_nothing() {
        let position = Position::new(3, 4);
        let context = menu_off(clicked(PaneId::Terminal(1)));
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_right_press_with_alt_event(position),
                &context
            )
            .unwrap(),
            MouseAction::Ungroup
        );
        let mut alt_middle = MouseEvent::new_middle_press_event(position);
        alt_middle.alt = true;
        assert_eq!(
            MouseHandler::determine_mouse_action(&alt_middle, &context).unwrap(),
            MouseAction::NoAction
        );
    }

    #[test]
    fn with_the_menu_on_alt_right_press_never_opens_the_menu() {
        let position = Position::new(3, 4);
        let context = context_with(clicked(PaneId::Terminal(2)));
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_right_press_with_alt_event(position),
                &context
            )
            .unwrap(),
            MouseAction::Ungroup
        );
    }

    #[test]
    fn left_press_on_pin_button_still_toggles_pin() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.on_frame = true;
        details.frame_intercepted = true;
        let context = context_with(details);
        let event = MouseEvent::new_left_press_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::FrameIntercepted {
                pane_id: PaneId::Terminal(1),
            }
        );
    }

    #[test]
    fn ctrl_click_on_a_focused_program_that_wants_the_mouse_starts_drawing_a_pane() {
        let position = Position::new(3, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.terminal_wants_mouse = true;
        let context = context_with(details);
        let event = MouseEvent::new_left_press_with_ctrl_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::StartDrawingPane {
                pane_id: PaneId::Terminal(1),
                position,
                plugin: None,
            }
        );
    }

    #[test]
    fn ctrl_click_goes_to_a_focused_program_that_wants_the_mouse_when_the_app_comes_first() {
        let position = Position::new(3, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.terminal_wants_mouse = true;
        let mut context = context_with(details);
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"Ctrl Left\" on=\"content\" app_first=true { DrawFloatingPane; }\n    }\n}\n",
        );
        let event = MouseEvent::new_left_press_with_ctrl_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::SendToTerminal {
                pane_id: PaneId::Terminal(1),
                event,
            }
        );
    }

    #[test]
    fn ctrl_click_on_a_frame_still_resizes() {
        let position = Position::new(0, 4);
        let mut details = clicked(PaneId::Terminal(1));
        details.on_frame = true;
        details.edge = Some(PaneEdge::Top);
        let context = context_with(details);
        let event = MouseEvent::new_left_press_with_ctrl_event(position);
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::StartResize {
                pane_id: PaneId::Terminal(1),
                edge: PaneEdge::Top,
                is_floating: false,
                position,
            }
        );
    }

    #[test]
    fn a_bound_plugin_is_carried_into_the_drawing() {
        let position = Position::new(3, 4);
        let mut context = context_with(clicked(PaneId::Terminal(2)));
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        bind \"Ctrl Alt Left\" { DrawFloatingPane \"filepicker\"; }\n    }\n}\n",
        );
        let mut event = MouseEvent::new_left_press_with_ctrl_event(position);
        event.alt = true;
        let MouseBehaviour::DrawFloatingPane(plugin) =
            MouseBehaviour::from_name_and_arguments("DrawFloatingPane", &["filepicker".to_owned()])
                .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::StartDrawingPane {
                pane_id: PaneId::Terminal(2),
                position,
                plugin,
            }
        );
    }

    #[test]
    fn ctrl_click_on_an_unselectable_plugin_is_not_drawn_on() {
        let position = Position::new(3, 4);
        let mut details = clicked(PaneId::Plugin(1));
        details.is_unselectable_plugin = true;
        let context = context_with(details);
        let event = MouseEvent::new_left_press_with_ctrl_event(position);
        assert!(!matches!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::StartDrawingPane { .. }
        ));
    }

    #[test]
    fn a_drawing_in_progress_takes_every_motion_and_the_release() {
        let mut context = context_with(clicked(PaneId::Terminal(1)));
        context.drawing_pane = true;
        context.selecting_with_mouse = true;
        let position = Position::new(8, 30);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_left_motion_event(position),
                &context
            )
            .unwrap(),
            MouseAction::ContinueDrawingPane { position }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_left_release_event(position),
                &context
            )
            .unwrap(),
            MouseAction::StopDrawingPane { position }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_up_event(position),
                &context
            )
            .unwrap(),
            MouseAction::NoAction
        );
    }

    #[test]
    fn a_drawing_covers_the_dragged_rectangle_in_any_direction() {
        let viewport = Viewport {
            x: 0,
            y: 1,
            cols: 80,
            rows: 20,
        };
        let drawing = PaneDrawing {
            start: Position::new(12, 40),
            end: Position::new(4, 10),
            plugin: None,
        };
        assert_eq!(
            drawing.pane_area(&viewport),
            Some(Viewport {
                x: 10,
                y: 4,
                cols: 31,
                rows: 9,
            })
        );
        let past_the_edges = PaneDrawing {
            start: Position::new(-3, 70),
            end: Position::new(40, 200),
            plugin: None,
        };
        assert_eq!(
            past_the_edges.pane_area(&viewport),
            Some(Viewport {
                x: 70,
                y: 1,
                cols: 10,
                rows: 20,
            })
        );
        let too_small = PaneDrawing {
            start: Position::new(4, 10),
            end: Position::new(7, 30),
            plugin: None,
        };
        assert_eq!(too_small.pane_area(&viewport), None);
        assert!(too_small.area(&viewport).is_some());
    }

    #[test]
    fn modified_clicks_on_a_focused_plugin_carry_their_modifiers() {
        let position = Position::new(3, 4);
        let mut context = context_with(clicked(PaneId::Plugin(1)));
        context.active_pane_id = Some(PaneId::Plugin(1));
        context.mousebinds = custom_mousebinds(
            "mousebinds {\n    shared {\n        unbind \"Ctrl Left\" on=\"content\"\n    }\n}\n",
        );
        let ctrl_click = MouseEvent::new_left_press_with_ctrl_event(position);
        let mut shift_click = MouseEvent::new_left_press_event(position);
        shift_click.shift = true;
        for (event, modifier) in [
            (ctrl_click, zellij_utils::data::KeyModifier::Ctrl),
            (shift_click, zellij_utils::data::KeyModifier::Shift),
        ] {
            assert_eq!(
                MouseHandler::determine_mouse_action(&event, &context).unwrap(),
                MouseAction::StartSelection {
                    pane_id: PaneId::Plugin(1),
                    position,
                    modifiers: std::iter::once(modifier).collect(),
                }
            );
        }
    }

    fn with_lines(mut event: MouseEvent, lines: u16) -> MouseEvent {
        event.wheel_lines = lines;
        event
    }

    #[test]
    fn a_classic_wheel_step_scrolls_three_lines_and_reports_once() {
        let context = mouse_event_context(true);
        let position = Position::new(1, 1);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_up_event(position),
                &context
            )
            .unwrap(),
            MouseAction::ScrollUp {
                pane_id: PaneId::Terminal(1),
                lines: 3,
                app_first: true,
                reports: 1,
            }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &MouseEvent::new_scroll_down_event(position),
                &context
            )
            .unwrap(),
            MouseAction::ScrollDown {
                pane_id: PaneId::Terminal(1),
                lines: 3,
                app_first: true,
                reports: 1,
            }
        );
    }

    #[test]
    fn a_counted_wheel_event_scrolls_and_reports_that_many_lines() {
        let context = mouse_event_context(true);
        let position = Position::new(1, 1);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &with_lines(MouseEvent::new_scroll_up_event(position), 5),
                &context
            )
            .unwrap(),
            MouseAction::ScrollUp {
                pane_id: PaneId::Terminal(1),
                lines: 5,
                app_first: true,
                reports: 5,
            }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &with_lines(MouseEvent::new_scroll_down_event(position), 2),
                &context
            )
            .unwrap(),
            MouseAction::ScrollDown {
                pane_id: PaneId::Terminal(1),
                lines: 2,
                app_first: true,
                reports: 2,
            }
        );
    }

    #[test]
    fn ctrl_and_alt_wheels_ignore_the_line_count() {
        let context = mouse_event_context(true);
        let position = Position::new(1, 1);
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &with_lines(MouseEvent::new_ctrl_scroll_up_event(position), 7),
                &context
            )
            .unwrap(),
            MouseAction::ResizeScrollUp {
                pane_id: PaneId::Terminal(1)
            }
        );
        assert_eq!(
            MouseHandler::determine_mouse_action(
                &with_lines(MouseEvent::new_alt_scroll_down_event(position), 7),
                &context
            )
            .unwrap(),
            MouseAction::ScrollToNextPrompt {
                pane_id: PaneId::Terminal(1),
                app_first: true,
            }
        );
    }

    #[test]
    fn right_click_on_selected_text_copies_it() {
        let mut context = mouse_event_context(false);
        context.pane_right_click = PaneRightClick::CopyPaste;
        context.pane_at_position_has_selection = true;
        let event = MouseEvent::new_right_press_event(Position::new(1, 1));
        assert_eq!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::CopySelection {
                pane_id: PaneId::Terminal(1)
            }
        );
    }

    #[test]
    fn right_click_without_selected_text_does_not_copy() {
        let mut context = mouse_event_context(false);
        context.pane_right_click = PaneRightClick::CopyPaste;
        let event = MouseEvent::new_right_press_event(Position::new(1, 1));
        assert_ne!(
            MouseHandler::determine_mouse_action(&event, &context).unwrap(),
            MouseAction::CopySelection {
                pane_id: PaneId::Terminal(1)
            }
        );
    }
}

/// What a right click on the text of a terminal pane does (the `pane_right_click` option).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneRightClick {
    /// copies the selected text, else shows the menu of the path under the pointer, else pastes
    CopyPaste,
    /// copies the selected text, else shows the menu of the path, else the context menu
    CopyMenu,
    /// the menu of the path, else the context menu (as CopyPaste when the context menu is off)
    Menu,
    /// the menu of the path, else the context menu (else the click goes to the pane)
    MenuOnly,
}

/// Mirrors the `pane_right_click` option. Set from the server thread.
static PANE_RIGHT_CLICK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn configure_pane_right_click(pane_right_click: Option<&str>) {
    let value = match pane_right_click {
        Some("copy-paste") => 1,
        Some("menu") => 2,
        Some("menu-only") => 3,
        // "copy-menu" is the default
        _ => 0,
    };
    PANE_RIGHT_CLICK.store(value, std::sync::atomic::Ordering::Relaxed);
}

fn pane_right_click() -> PaneRightClick {
    match PANE_RIGHT_CLICK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => PaneRightClick::CopyPaste,
        2 => PaneRightClick::Menu,
        3 => PaneRightClick::MenuOnly,
        _ => PaneRightClick::CopyMenu,
    }
}

fn click_modifiers(
    event: &MouseEvent,
) -> std::collections::BTreeSet<zellij_utils::data::KeyModifier> {
    use zellij_utils::data::KeyModifier;
    let mut modifiers = std::collections::BTreeSet::new();
    if event.shift {
        modifiers.insert(KeyModifier::Shift);
    }
    if event.ctrl {
        modifiers.insert(KeyModifier::Ctrl);
    }
    modifiers
}
