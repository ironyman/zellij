mod first_line;
mod hover;
mod one_line_ui;
mod second_line;
mod session_hints;
mod tip;

use crate::painting::{Ink, PaintStyle, Painted, PaintedLine};
use std::collections::BTreeMap;
use std::fmt::{Display, Error, Formatter};
use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;

use first_line::first_line;
use one_line_ui::one_line_ui;
use second_line::{
    ascended_to_host_session_hint, descended_into_nested_session_hint, floating_panes_are_visible,
    fullscreen_panes_to_hide, keybinds, locked_floating_panes_are_visible,
    locked_fullscreen_panes_to_hide, system_clipboard_error, text_copied_hint,
};

use crate::click_actions::{region_at, ActionRunner, ClickRegion};
use crate::keybinds::KeybindStore;
use crate::meters::{MetersRanges, SystemMeters};
use crate::tab_menu::MenuRequest;
use crate::ClientSeed;
use hover::with_hovered;

const RUNNER_OWNER: &str = "status-bar";

static ARROW_SEPARATOR: &str = "";
static MORE_MSG: &str = " ... ";

#[cfg(not(test))]
fn initial_tip_name() -> String {
    tip::utils::get_cached_tip_name()
}

#[cfg(test)]
fn initial_tip_name() -> String {
    String::from("quicknav")
}

#[cfg(test)]
pub(crate) fn tip_names() -> Vec<&'static str> {
    tip::data::TIPS.keys().copied().collect()
}

pub(crate) fn unstyled_len(strings: &PaintedLine) -> usize {
    crate::painting::plain_width(strings)
}
const TO_NORMAL: Action = Action::SwitchToMode {
    input_mode: InputMode::Normal,
};

#[derive(Default)]
struct SlotConfig {
    tip_name: String,
    classic_ui: bool,
}

#[derive(Default)]
struct ClientState {
    tabs: Vec<TabInfo>,
    mode_info: ModeInfo,
    text_copy_destination: Option<CopyDestination>,
    display_system_clipboard_failure: bool,
    base_mode_is_locked: bool,
    hovered: Option<Vec<Action>>,
    hover_at: Option<(SlotId, usize)>,
    history: Option<SessionHistoryInfo>,
    global: Option<GlobalAttention>,
    focused_pane: Option<PaneInfo>,
    panes: Option<PaneManifest>,
    done_since_ms: Option<u64>,
}

impl ClientState {
    fn session_hints(&self) -> session_hints::SessionHints {
        let back_keys = session_hints::back_keys_text(&self.mode_info);
        session_hints::compute_session_hints(
            self.history.as_ref(),
            self.global.as_ref(),
            self.focused_pane.as_ref(),
            back_keys.as_deref(),
            self.done_since_ms,
            session_hints::now_ms(),
        )
    }
    fn refresh_done(&mut self, now_ms: u64) -> bool {
        let due = session_hints::done_is_due(
            self.history.as_ref(),
            self.global.as_ref(),
            self.focused_pane.as_ref(),
            now_ms,
        );
        match (due, self.done_since_ms) {
            (true, None) => {
                self.done_since_ms = Some(now_ms);
                true
            },
            (false, Some(_)) => {
                self.done_since_ms = None;
                false
            },
            _ => false,
        }
    }
    /// The search term and modifiers of the pane searched in: the focused pane of the active
    /// tab that has a search term (a floating one first, as it is the focused one when the
    /// floating panes are shown), else the focused pane
    fn search_state(&self) -> Option<(String, Option<String>)> {
        let active_tab = self.tabs.iter().find(|t| t.active).map(|t| t.position)?;
        let panes = self.panes.as_ref()?.panes.get(&active_tab)?;
        let with_term = |p: &&PaneInfo| {
            p.is_focused
                && !p.is_plugin
                && p.search_term.as_deref().map_or(false, |t| !t.is_empty())
        };
        let pane = panes
            .iter()
            .filter(with_term)
            .max_by_key(|p| p.is_floating)
            .or(self.focused_pane.as_ref())?;
        Some((pane.search_term.clone()?, pane.search_modifiers.clone()))
    }

    fn refresh_focused_pane(&mut self) {
        let active_tab = self.tabs.iter().find(|t| t.active).map(|t| t.position);
        self.focused_pane = match (active_tab, self.panes.as_ref()) {
            (Some(position), Some(panes)) => panes
                .panes
                .get(&position)
                .and_then(|panes| {
                    panes
                        .iter()
                        .find(|p| p.is_focused && !p.is_plugin && !p.is_floating)
                        .or_else(|| panes.iter().find(|p| p.is_focused && !p.is_plugin))
                })
                .cloned(),
            _ => None,
        };
    }
}

#[derive(Default)]
struct SlotClientState {
    clicks: Vec<ClickRegion>,
    cols: usize,
    meters_ranges: MetersRanges,
}

// with the "hidden" bottom bar style, the bar is hidden in the modes that do not list keys of
// their own: locked and the base mode (in which it would show the keys that switch to the other
// modes)
fn bar_is_hidden_for(mode_info: &ModeInfo) -> bool {
    mode_info.bottom_bar_style == Some(BottomBarStyle::Hidden)
        && (mode_info.mode == InputMode::Locked
            || mode_info.mode == mode_info.base_mode.unwrap_or(InputMode::Normal))
}

/// What the "hidden" bottom bar style asks of the bar's slots: (collapsed, overlaid). Collapsed
/// (its rows given to the panes above it) while every client has the style and the meters are
/// not shown in it, and drawn over the bottom row of the panes while any client is in a mode that
/// lists its keys.
fn collapse_for<'a>(
    mode_infos: impl Iterator<Item = &'a ModeInfo> + Clone,
    meters_are_shown: bool,
) -> (bool, bool) {
    let mut all = mode_infos.clone().peekable();
    let any_client = all.peek().is_some();
    let should_collapse = !meters_are_shown
        && any_client
        && mode_infos
            .clone()
            .all(|mode_info| mode_info.bottom_bar_style == Some(BottomBarStyle::Hidden));
    let should_overlay = should_collapse
        && !mode_infos
            .clone()
            .all(|mode_info| bar_is_hidden_for(mode_info));
    (should_collapse, should_overlay)
}

#[derive(Default)]
pub struct StatusBar {
    slots: BTreeMap<SlotId, SlotConfig>,
    clients: BTreeMap<ClientId, ClientState>,
    slot_clients: BTreeMap<(SlotId, ClientId), SlotClientState>,
    runner: ActionRunner,
    timer_requests: Vec<f64>,
    desktop_offer: DesktopOffer,
    // what we asked the server for each slot (the "hidden" bottom bar style): (collapsed, overlaid)
    collapsed_slots: BTreeMap<SlotId, (bool, bool)>,
    // a right click on the system meters asks for their menu (opened by `TabMenu`)
    menu_request: Option<MenuRequest>,
}

const DESKTOP_OFFER_TEXT: &str =
    "Get desktop notifications for this: run `zellij terminal` (it opens on this computer)";

#[derive(Default)]
struct DesktopOffer {
    state: Option<desktop_integration::IntegrationState>,
    requested: bool,
    decided: bool,
    until_ms: Option<u64>,
}

impl DesktopOffer {
    fn active(&self, now_ms: u64) -> bool {
        self.until_ms.map(|until| now_ms < until).unwrap_or(false)
    }
}

fn pane_is_out_of_view(client: &ClientState, pane_id: &PaneId) -> bool {
    let PaneId::Terminal(id) = pane_id else {
        return false;
    };
    let active_tab = client.tabs.iter().find(|t| t.active).map(|t| t.position);
    let Some(panes) = client.panes.as_ref() else {
        return false;
    };
    let in_active_tab = active_tab
        .and_then(|position| panes.panes.get(&position))
        .map(|panes| {
            panes
                .iter()
                .any(|p| !p.is_plugin && p.id == *id && !p.is_suppressed)
        })
        .unwrap_or(false);
    !in_active_tab
}

fn reminder_context(client: &ClientState) -> desktop_integration::ReminderContext {
    let snapshot = read_config();
    let enabled = |key: SettingKey| {
        snapshot
            .setting(key)
            .and_then(|setting| setting.current_value.clone())
            .map(|value| value != "false")
            .unwrap_or(true)
    };
    let web_client = client.mode_info.is_web_client.unwrap_or(false);
    desktop_integration::ReminderContext {
        show_startup_tips: enabled(SettingKey::ShowStartupTips),
        show_release_notes: enabled(SettingKey::ShowReleaseNotes),
        inside_desktop_terminal: client.mode_info.remote_client.is_none() && !web_client,
        web_client,
    }
}

#[derive(Default)]
pub struct LinePart {
    part: String,
    len: usize,
    clicks: Vec<ClickRegion>,
}

impl LinePart {
    pub fn append(&mut self, to_append: &LinePart) {
        let offset = self.len;
        self.clicks
            .extend(to_append.clicks.iter().map(|click| click.shifted(offset)));
        self.part.push_str(&to_append.part);
        self.len += to_append.len;
    }
    pub fn prepend_padding(&mut self, padding: &str, padding_len: usize) {
        self.part = format!("{}{}", padding, self.part);
        self.len += padding_len;
        for click in self.clicks.iter_mut() {
            *click = click.shifted(padding_len);
        }
    }
}

impl Display for LinePart {
    fn fmt(&self, f: &mut Formatter) -> Result<(), Error> {
        write!(f, "{}", self.part)
    }
}

#[derive(Clone, Copy)]
pub struct ColoredElements {
    pub superkey_prefix: PaintStyle,
    pub superkey_suffix_separator: PaintStyle,
}

fn color_elements(dimmed: bool) -> ColoredElements {
    ColoredElements {
        superkey_prefix: if dimmed {
            PaintStyle::new().fg(Ink::Base).italic()
        } else {
            PaintStyle::new().fg(Ink::Base).bold()
        },
        superkey_suffix_separator: PaintStyle::new().fg(Ink::Separator),
    }
}

impl StatusBar {
    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }

    pub fn take_timer_requests(&mut self) -> Vec<f64> {
        std::mem::take(&mut self.timer_requests)
    }

    #[cfg(test)]
    pub(crate) fn set_tip_name(&mut self, tip_name: &str) {
        for slot in self.slots.values_mut() {
            slot.tip_name = tip_name.to_owned();
        }
    }

    pub fn slot_added(&mut self, slot: &Slot) {
        let tip_name = initial_tip_name();
        let classic_ui = slot
            .configuration
            .get("classic")
            .map(|c| c == "true")
            .unwrap_or(false);
        self.slots.insert(
            slot.id,
            SlotConfig {
                tip_name,
                classic_ui,
            },
        );
        subscribe(&[
            EventType::ModeUpdate,
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::CopyToClipboard,
            EventType::InputReceived,
            EventType::SystemClipboardFailure,
            EventType::InitialKeybinds,
            EventType::Mouse,
            EventType::ActionComplete,
            EventType::GlobalAttentionUpdate,
            EventType::SessionHistoryUpdate,
            EventType::Timer,
            EventType::CommandFinished,
            EventType::DesktopIntegration,
            EventType::SystemStats,
        ]);
        if !self.desktop_offer.requested {
            self.desktop_offer.requested = true;
            request_desktop_integration(&desktop_integration::Request::GetState);
        }
    }

    fn desktop_offer_event(&mut self, event: &Event) -> bool {
        match event {
            Event::DesktopIntegration(payload) => {
                if let desktop_integration::Response::Done(state) =
                    desktop_integration::Response::from_json(payload)
                {
                    self.desktop_offer.state = Some(state);
                }
                false
            },
            Event::CommandFinished(pane_id, outcome) => {
                if self.desktop_offer.decided {
                    return false;
                }
                let Some(state) = self.desktop_offer.state.as_ref() else {
                    return false;
                };
                if outcome.result == CommandResult::Unknown {
                    return false;
                }
                let Some(client) = self.clients.values().next() else {
                    return false;
                };
                if !pane_is_out_of_view(client, pane_id) {
                    return false;
                }
                self.desktop_offer.decided = true;
                if !state.reminders_allowed(&reminder_context(client)) {
                    return false;
                }
                self.desktop_offer.until_ms =
                    Some(session_hints::now_ms() + session_hints::SWITCH_HINT_MS);
                self.timer_requests
                    .push(session_hints::SWITCH_HINT_MS as f64 / 1000.0 + 0.2);
                request_desktop_integration(&desktop_integration::Request::SetFlag(
                    desktop_integration::Flag::DesktopAppIntroduced,
                ));
                true
            },
            Event::Timer(_) => self.desktop_offer.until_ms.is_some(),
            _ => false,
        }
    }

    pub fn slot_removed(&mut self, slot_id: SlotId) {
        self.slots.remove(&slot_id);
        self.collapsed_slots.remove(&slot_id);
        self.slot_clients.retain(|(s, _), _| *s != slot_id);
    }

    /// With the "hidden" bottom bar style the bar is collapsed (see `collapse_for`). It is shown
    /// to every client, so it is hidden only while it should be hidden for all of them.
    pub fn sync_collapsed(&mut self, meters_are_shown: bool) {
        let desired = collapse_for(
            self.clients.values().map(|client| &client.mode_info),
            meters_are_shown,
        );
        for slot_id in self.slots.keys() {
            let current = self
                .collapsed_slots
                .get(slot_id)
                .copied()
                .unwrap_or((false, false));
            if current == desired {
                continue;
            }
            let result = set_collapsed_slot(*slot_id, desired.0)
                .and_then(|_| set_overlaid_slot(*slot_id, desired.1));
            match result {
                Ok(()) => {
                    self.collapsed_slots.insert(*slot_id, desired);
                },
                Err(e) => eprintln!("Failed to collapse the status bar: {}", e),
            }
        }
    }

    pub fn take_menu_request(&mut self) -> Option<MenuRequest> {
        self.menu_request.take()
    }

    /// Where the system meters are in a slot, as last rendered for a client (see `MeterPress`).
    pub fn meters_ranges(&self, slot_id: SlotId, client_id: ClientId) -> Option<&MetersRanges> {
        self.slot_clients
            .get(&(slot_id, client_id))
            .map(|slot_client| &slot_client.meters_ranges)
    }

    pub fn client_connected(&mut self, client_id: ClientId) {
        self.clients.entry(client_id).or_default();
    }

    pub fn client_disconnected(&mut self, client_id: ClientId) {
        self.clients.remove(&client_id);
        self.slot_clients.retain(|(_, c), _| *c != client_id);
    }

    pub fn client_ids(&self) -> impl Iterator<Item = ClientId> + '_ {
        self.clients.keys().copied()
    }

    pub fn reset(&mut self) {
        self.clients.clear();
        self.slot_clients.clear();
    }

    pub fn snapshot(&self) -> BTreeMap<ClientId, ClientSeed> {
        self.clients
            .iter()
            .map(|(client_id, client)| {
                (
                    *client_id,
                    ClientSeed {
                        mode_info: client.mode_info.clone(),
                        tabs: client.tabs.clone(),
                    },
                )
            })
            .collect()
    }

    pub fn seed(&mut self, seeds: &BTreeMap<ClientId, ClientSeed>) {
        for (client_id, seed) in seeds {
            let client = self.clients.entry(*client_id).or_default();
            client.mode_info = seed.mode_info.clone();
            client.base_mode_is_locked = client.mode_info.base_mode == Some(InputMode::Locked);
            client.tabs = seed.tabs.clone();
        }
    }

    pub fn update(&mut self, event: &Event, context: EventContext) -> RenderResponse {
        if self.desktop_offer_event(event) {
            return RenderResponse::Slots(self.slots.keys().copied().collect());
        }
        let target_clients: Vec<ClientId> = match context.client_id {
            Some(client_id) => vec![client_id],
            None => self.clients.keys().copied().collect(),
        };
        let mut should_render = false;
        for client_id in target_clients {
            if self.update_client(event, client_id, context.slot_id) {
                should_render = true;
            }
        }
        if !should_render {
            RenderResponse::Nothing
        } else if let Some(client_id) = context.client_id {
            RenderResponse::Client(client_id)
        } else {
            RenderResponse::Slots(self.slots.keys().copied().collect())
        }
    }

    fn update_client(
        &mut self,
        event: &Event,
        client_id: ClientId,
        slot_id: Option<SlotId>,
    ) -> bool {
        let client = self.clients.entry(client_id).or_default();
        let empty_slot_client = SlotClientState::default();
        let slot_client = slot_id
            .and_then(|slot_id| self.slot_clients.get(&(slot_id, client_id)))
            .unwrap_or(&empty_slot_client);
        let mut should_render = false;
        match event {
            Event::InitialKeybinds(_) => {
                should_render = true;
            },
            Event::ModeUpdate(mode_info) => {
                if &client.mode_info != mode_info {
                    should_render = true;
                }
                client.mode_info = mode_info.clone();
                client.base_mode_is_locked = client.mode_info.base_mode == Some(InputMode::Locked);
            },
            Event::TabUpdate(tabs) => {
                if &client.tabs != tabs {
                    should_render = true;
                }
                client.tabs = tabs.clone();
                client.refresh_focused_pane();
            },
            Event::PaneUpdate(panes) => {
                let search_before = client.search_state();
                client.panes = Some(panes.clone());
                let before = client.focused_pane.clone();
                client.refresh_focused_pane();
                if before != client.focused_pane || search_before != client.search_state() {
                    should_render = true;
                }
            },
            Event::GlobalAttentionUpdate(global) => {
                let before = client.session_hints();
                client.global = Some(global.clone());
                should_render = client.session_hints() != before;
            },
            Event::SessionHistoryUpdate(history) => {
                if client.history.as_ref() != Some(history) {
                    should_render = true;
                    if history.arrived_from.is_some() {
                        self.timer_requests
                            .push(session_hints::SWITCH_HINT_MS as f64 / 1000.0 + 0.2);
                    }
                }
                client.history = Some(history.clone());
            },
            Event::Timer(_) => {
                should_render = client.history.is_some();
            },
            Event::CopyToClipboard(copy_destination) => {
                let copy_destination = *copy_destination;
                match client.text_copy_destination {
                    Some(text_copy_destination) => {
                        if text_copy_destination != copy_destination {
                            should_render = true;
                        }
                    },
                    None => {
                        should_render = true;
                    },
                }
                client.text_copy_destination = Some(copy_destination);
            },
            Event::SystemClipboardFailure => {
                should_render = true;
                client.display_system_clipboard_failure = true;
            },
            Event::InputReceived => {
                if client.text_copy_destination.is_some()
                    || client.display_system_clipboard_failure == true
                {
                    should_render = true;
                }
                client.text_copy_destination = None;
                client.display_system_clipboard_failure = false;
            },
            Event::ActionComplete(..) => {
                self.runner.action_completed(RUNNER_OWNER, client_id, event);
            },
            Event::Mouse(mouse_event) => match mouse_event {
                Mouse::RightClick(line, col) => {
                    match MenuRequest::for_meters(&slot_client.meters_ranges, *col, client_id) {
                        Some(request) => self.menu_request = Some(request),
                        None => {
                            open_context_menu(ContextMenuTarget::Bar, (*line).max(0) as usize, *col)
                        },
                    }
                },
                Mouse::LeftClick(_, col) => {
                    if slot_client.meters_ranges.click(*col) {
                        // the palette takes it from there
                    } else if let Some(region) = region_at(&slot_client.clicks, *col) {
                        self.runner
                            .run(RUNNER_OWNER, client_id, region.actions.clone());
                    }
                },
                Mouse::Hover(_, col) => {
                    if let Some(slot_id) = slot_id {
                        let col = *col;
                        let on_screen = col < slot_client.cols;
                        let owns_hover = client
                            .hover_at
                            .map(|(hover_slot, _)| hover_slot == slot_id)
                            .unwrap_or(true);
                        if on_screen || owns_hover {
                            client.hover_at = if on_screen {
                                Some((slot_id, col))
                            } else {
                                None
                            };
                            let hovered = region_at(&slot_client.clicks, col)
                                .filter(|_| on_screen)
                                .map(|region| region.actions.clone());
                            if client.hovered != hovered {
                                client.hovered = hovered;
                                should_render = true;
                            }
                        }
                    }
                },
                _ => {},
            },
            _ => {},
        };
        if client.refresh_done(session_hints::now_ms()) {
            should_render = true;
            self.timer_requests
                .push(session_hints::DONE_HINT_MS as f64 / 1000.0 + 0.2);
        }
        should_render
    }

    pub fn render(
        &mut self,
        rows: usize,
        cols: usize,
        slot_id: SlotId,
        client_id: ClientId,
        keybinds: &mut KeybindStore,
        meters: &SystemMeters,
    ) {
        let lent = self.swap_keybinds(client_id, keybinds);
        self.render_client(rows, cols, slot_id, client_id, meters);
        if lent {
            self.swap_keybinds(client_id, keybinds);
        }
    }

    fn swap_keybinds(&mut self, client_id: ClientId, keybinds: &mut KeybindStore) -> bool {
        match self.clients.get_mut(&client_id) {
            Some(client) => keybinds.swap(client_id, &mut client.mode_info.keybinds),
            None => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn column_map(&self, slot_id: SlotId, client_id: ClientId) -> String {
        let Some(slot_client) = self.slot_clients.get(&(slot_id, client_id)) else {
            return String::new();
        };
        let regions: Vec<String> = slot_client
            .clicks
            .iter()
            .map(|region| format!("{}..{} {:?}", region.start, region.end, region.actions))
            .collect();
        format!("click regions\n{}\n", regions.join("\n"))
    }

    fn render_client(
        &mut self,
        rows: usize,
        cols: usize,
        slot_id: SlotId,
        client_id: ClientId,
        meters: &SystemMeters,
    ) {
        let offer_active = self.desktop_offer.active(session_hints::now_ms());
        let Some(client) = self.clients.get(&client_id) else {
            return;
        };
        let Some(slot) = self.slots.get(&slot_id) else {
            return;
        };
        let supports_arrow_fonts = !client.mode_info.capabilities.arrow_fonts;
        let separator = if supports_arrow_fonts {
            ARROW_SEPARATOR
        } else {
            ""
        };

        // the meters replace whatever is on the right side of the first line, as many as fit
        let meter_click_targets = meters.click_targets(cols);
        let meters = meters.render(
            SystemMetersPosition::Bottom,
            &client.mode_info.style.colors,
            cols,
        );
        let meters_len = meters.as_ref().map(|(_, len)| *len).unwrap_or(0);
        let hidden_style = client.mode_info.bottom_bar_style == Some(BottomBarStyle::Hidden);
        let meters_ranges = MetersRanges::new(
            meters
                .as_ref()
                .map(|_| (cols.saturating_sub(meters_len), cols)),
            meter_click_targets,
        );
        if bar_is_hidden_for(&client.mode_info) {
            // shown only because of the meters (or for another client), so only the meters
            let meters = meters.map(|(meters, _)| meters).unwrap_or_default();
            let mut output = format!(
                "{}{}",
                crate::painting::transparent_spacer(cols.saturating_sub(meters_len)),
                meters
            );
            for _ in 1..rows {
                output.push_str(&format!(
                    "\n\r{}",
                    crate::painting::transparent_spacer(cols)
                ));
            }
            let slot_client = self.slot_clients.entry((slot_id, client_id)).or_default();
            slot_client.clicks.clear();
            slot_client.cols = cols;
            slot_client.meters_ranges = meters_ranges;
            crate::output::emit(&output);
            return;
        }
        let cols_without_meters = cols.saturating_sub(meters_len);
        let with_meters = |line: &LinePart| -> String {
            match &meters {
                Some((meters, _)) => format!(
                    "{}{}{}",
                    line.part,
                    crate::painting::transparent_spacer(
                        cols_without_meters.saturating_sub(line.len)
                    ),
                    meters
                ),
                None => line.part.clone(),
            }
        };

        if rows == 1 && !slot.classic_ui {
            let active_tab = client.tabs.iter().find(|t| t.active);
            let mut hints = client.session_hints();
            if offer_active {
                hints.transient = Some(DESKTOP_OFFER_TEXT.to_owned());
            }
            let search = client.search_state();
            let render_line = |hovered: Option<Vec<Action>>| {
                one_line_ui::with_search(search.clone(), || {
                    with_hovered(hovered.clone(), || {
                        session_hints::with_session_hints(hints.clone(), || {
                            one_line_ui(
                                &client.mode_info,
                                active_tab,
                                cols_without_meters,
                                separator,
                                client.base_mode_is_locked,
                                client.text_copy_destination,
                                client.display_system_clipboard_failure,
                                meters.is_some() || hidden_style,
                            )
                        })
                    })
                })
            };
            let hover_col = client
                .hover_at
                .filter(|(hover_slot, _)| *hover_slot == slot_id)
                .map(|(_, col)| col);
            let mut hovered = hover_col.and(client.hovered.clone());
            let mut line = render_line(hovered.clone());
            if let Some(col) = hover_col {
                let under_mouse = region_at(&line.clicks, col).map(|region| region.actions.clone());
                if under_mouse != hovered {
                    hovered = under_mouse;
                    line = render_line(hovered.clone());
                }
            }
            if hover_col.is_some() {
                if let Some(client) = self.clients.get_mut(&client_id) {
                    client.hovered = hovered;
                }
            }
            let slot_client = self.slot_clients.entry((slot_id, client_id)).or_default();
            slot_client.clicks = std::mem::take(&mut line.clicks);
            slot_client.cols = cols;
            slot_client.meters_ranges = meters_ranges;
            let fill = crate::painting::clear_line();
            crate::output::emit(&format!("{}{}", with_meters(&line), fill));
            return;
        }
        let slot_client = self.slot_clients.entry((slot_id, client_id)).or_default();
        slot_client.clicks.clear();
        slot_client.cols = cols;
        slot_client.meters_ranges = meters_ranges;

        let active_tab = client.tabs.iter().find(|t| t.active);
        let first_line = first_line(
            &client.mode_info,
            active_tab,
            cols_without_meters,
            separator,
        );
        let first_line = with_meters(&first_line);
        let second_line = second_line(client, &slot.tip_name, cols);
        let show_nested_session_hint = client.mode_info.session_dimmed.unwrap_or(false)
            || client.mode_info.session_ascended.unwrap_or(false);

        let first_line_fill = crate::painting::clear_line();
        if rows > 1 {
            crate::output::emit(&format!("{}{}\n", first_line, first_line_fill));
        } else if show_nested_session_hint || client.mode_info.mode != InputMode::Normal {
            crate::output::emit(&format!("\u{1b}[m{}\u{1b}[0K", second_line));
        } else {
            crate::output::emit(&format!("{}{}", first_line, first_line_fill));
        }

        if rows > 1 {
            crate::output::emit(&format!("\u{1b}[m{}\u{1b}[0K", second_line));
        }
    }
}

fn second_line(client: &ClientState, tip_name: &str, cols: usize) -> LinePart {
    let active_tab = client.tabs.iter().find(|t| t.active);

    if client.mode_info.session_dimmed.unwrap_or(false) {
        return descended_into_nested_session_hint(&client.mode_info, cols);
    }
    if client.mode_info.session_ascended.unwrap_or(false) {
        return ascended_to_host_session_hint(&client.mode_info, cols);
    }
    if let Some(copy_destination) = client.text_copy_destination {
        text_copied_hint(copy_destination)
    } else if client.display_system_clipboard_failure {
        system_clipboard_error()
    } else if let Some(active_tab) = active_tab {
        if active_tab.is_fullscreen_active {
            match client.mode_info.mode {
                InputMode::Normal => fullscreen_panes_to_hide(active_tab.panes_to_hide),
                InputMode::Locked => locked_fullscreen_panes_to_hide(active_tab.panes_to_hide),
                _ => keybinds(&client.mode_info, tip_name, cols),
            }
        } else if active_tab.are_floating_panes_visible {
            match client.mode_info.mode {
                InputMode::Normal => floating_panes_are_visible(&client.mode_info),
                InputMode::Locked => locked_floating_panes_are_visible(),
                _ => keybinds(&client.mode_info, tip_name, cols),
            }
        } else {
            keybinds(&client.mode_info, tip_name, cols)
        }
    } else {
        LinePart::default()
    }
}

pub fn get_common_modifiers(mut keyvec: Vec<&KeyWithModifier>) -> Vec<KeyModifier> {
    if keyvec.is_empty() {
        return vec![];
    }
    let mut common_modifiers = keyvec.pop().unwrap().key_modifiers.clone();
    for key in keyvec {
        common_modifiers = common_modifiers
            .intersection(&key.key_modifiers)
            .cloned()
            .collect();
    }
    common_modifiers.into_iter().collect()
}

pub fn bars_hint(mode_info: &ModeInfo) -> (&'static str, &'static str) {
    if mode_info.hidden_bars.is_empty() {
        ("Hide bars", "Bars")
    } else {
        ("Show bars", "Bars")
    }
}

pub fn action_key(
    keymap: &[(KeyWithModifier, Vec<Action>)],
    action: &[Action],
) -> Vec<KeyWithModifier> {
    keymap
        .iter()
        .filter_map(|(key, acvec)| {
            let matching = acvec
                .iter()
                .zip(action)
                .filter(|(a, b)| a.shallow_eq(b))
                .count();

            if matching == acvec.len() && matching == action.len() {
                Some(key.clone())
            } else {
                None
            }
        })
        .collect::<Vec<KeyWithModifier>>()
}

/// The keys that send the message `name` to a plugin (eg. "show_keybindings" to the command
/// palette).
pub fn pipe_message_key(
    keymap: &[(KeyWithModifier, Vec<Action>)],
    message_name: &str,
) -> Vec<KeyWithModifier> {
    keymap
        .iter()
        .filter(|(_key, acvec)| {
            acvec.iter().any(|action| {
                matches!(action, Action::KeybindPipe { name: Some(name), .. } if name == message_name)
            })
        })
        .map(|(key, _acvec)| key.clone())
        .collect()
}

pub fn action_key_group(
    keymap: &[(KeyWithModifier, Vec<Action>)],
    actions: &[&[Action]],
) -> Vec<KeyWithModifier> {
    let mut ret = vec![];
    for action in actions {
        ret.extend(action_key(keymap, action));
    }
    ret
}

pub fn style_key_with_modifier(keyvec: &[KeyWithModifier]) -> Vec<Painted<'static>> {
    if keyvec.is_empty() {
        return vec![];
    }

    let text_color = Ink::Base;
    let green_color = Ink::Emphasis(2);
    let orange_color = Ink::Emphasis(0);
    let mut ret = vec![];

    let common_modifiers = get_common_modifiers(keyvec.iter().collect());

    let no_common_modifier = common_modifiers.is_empty();
    let modifier_str = common_modifiers
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join("-");
    if !modifier_str.is_empty() {
        ret.push(
            PaintStyle::new()
                .fg(orange_color)
                .bold()
                .paint(modifier_str),
        );
    }

    let group_start_str = if no_common_modifier { "<" } else { " + <" };
    ret.push(PaintStyle::new().fg(text_color).paint(group_start_str));

    let key = keyvec
        .iter()
        .map(|key| {
            if no_common_modifier {
                format!("{}", key)
            } else {
                let key_modifier_for_key = key
                    .key_modifiers
                    .iter()
                    .filter(|m| !common_modifiers.contains(m))
                    .map(|m| m.to_string())
                    .collect::<Vec<_>>()
                    .join(" ");
                if key_modifier_for_key.is_empty() {
                    format!("{}", key.bare_key)
                } else {
                    format!("{} {}", key_modifier_for_key, key.bare_key)
                }
            }
        })
        .collect::<Vec<String>>();

    let key_string = key.join("");
    let key_separator = match &key_string[..] {
        "HJKL" => "",
        "hjkl" => "",
        "←↓↑→" => "",
        "←→" => "",
        "↓↑" => "",
        "[]" => "",
        _ => "|",
    };

    for (idx, key) in key.iter().enumerate() {
        if idx > 0 && !key_separator.is_empty() {
            ret.push(PaintStyle::new().fg(text_color).paint(key_separator));
        }
        ret.push(PaintStyle::new().fg(green_color).bold().paint(key.clone()));
    }

    ret.push(PaintStyle::new().fg(text_color).paint(">"));

    ret
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::painting::plain_text;
    use crate::painting::PaintedLine;

    fn big_keymap() -> Vec<(KeyWithModifier, Vec<Action>)> {
        vec![
            (KeyWithModifier::new(BareKey::Char('a')), vec![Action::Quit]),
            (
                KeyWithModifier::new(BareKey::Char('b')).with_ctrl_modifier(),
                vec![Action::ScrollUp],
            ),
            (
                KeyWithModifier::new(BareKey::Char('d')).with_ctrl_modifier(),
                vec![Action::ScrollDown],
            ),
            (
                KeyWithModifier::new(BareKey::Char('c')).with_alt_modifier(),
                vec![
                    Action::ScrollDown,
                    Action::SwitchToMode {
                        input_mode: InputMode::Normal,
                    },
                ],
            ),
            (
                KeyWithModifier::new(BareKey::Char('1')),
                vec![
                    TO_NORMAL,
                    Action::SwitchToMode {
                        input_mode: InputMode::Locked,
                    },
                ],
            ),
        ]
    }

    #[test]
    fn common_modifier_with_ctrl_keys() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('a')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('b')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier(),
        ];
        let ret = get_common_modifiers(keyvec.iter().collect());
        assert_eq!(ret, vec![KeyModifier::Ctrl]);
    }

    #[test]
    fn common_modifier_with_alt_keys_chars() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('1')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('t')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier(),
        ];
        let ret = get_common_modifiers(keyvec.iter().collect());
        assert_eq!(ret, vec![KeyModifier::Alt]);
    }

    #[test]
    fn common_modifier_with_mixed_alt_ctrl_keys() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('1')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('t')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier(),
        ];
        let ret = get_common_modifiers(keyvec.iter().collect());
        assert_eq!(ret, vec![]);
    }

    #[test]
    fn common_modifier_with_any_keys() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('1')),
            KeyWithModifier::new(BareKey::Char('t')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('z')).with_alt_modifier(),
        ];
        let ret = get_common_modifiers(keyvec.iter().collect());
        assert_eq!(ret, vec![]);
    }

    #[test]
    fn action_key_simple_pattern_match_exact() {
        let keymap = &[(KeyWithModifier::new(BareKey::Char('f')), vec![Action::Quit])];
        let ret = action_key(keymap, &[Action::Quit]);
        assert_eq!(ret, vec![KeyWithModifier::new(BareKey::Char('f'))]);
    }

    #[test]
    fn action_key_simple_pattern_match_pattern_too_long() {
        let keymap = &[(KeyWithModifier::new(BareKey::Char('f')), vec![Action::Quit])];
        let ret = action_key(keymap, &[Action::Quit, Action::ScrollUp]);
        assert_eq!(ret, Vec::new());
    }

    #[test]
    fn action_key_simple_pattern_match_pattern_empty() {
        let keymap = &[(KeyWithModifier::new(BareKey::Char('f')), vec![Action::Quit])];
        let ret = action_key(keymap, &[]);
        assert_eq!(ret, Vec::new());
    }

    #[test]
    fn action_key_long_pattern_match_exact() {
        let keymap = big_keymap();
        let ret = action_key(&keymap, &[Action::ScrollDown, TO_NORMAL]);
        assert_eq!(
            ret,
            vec![KeyWithModifier::new(BareKey::Char('c')).with_alt_modifier()]
        );
    }

    #[test]
    fn action_key_long_pattern_match_too_short() {
        let keymap = big_keymap();
        let ret = action_key(&keymap, &[TO_NORMAL]);
        assert_eq!(ret, Vec::new());
    }

    #[test]
    fn action_key_group_single_pattern() {
        let keymap = big_keymap();
        let ret = action_key_group(&keymap, &[&[Action::Quit]]);
        assert_eq!(ret, vec![KeyWithModifier::new(BareKey::Char('a'))]);
    }

    #[test]
    fn action_key_group_two_patterns() {
        let keymap = big_keymap();
        let ret = action_key_group(&keymap, &[&[Action::ScrollDown], &[Action::ScrollUp]]);
        assert_eq!(
            ret,
            vec![
                KeyWithModifier::new(BareKey::Char('d')).with_ctrl_modifier(),
                KeyWithModifier::new(BareKey::Char('b')).with_ctrl_modifier()
            ]
        );
    }

    #[test]
    fn style_key_with_modifier_only_chars() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('a')),
            KeyWithModifier::new(BareKey::Char('b')),
            KeyWithModifier::new(BareKey::Char('c')),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<a|b|c>".to_string())
    }

    #[test]
    fn style_key_with_modifier_special_group_hjkl() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('h')),
            KeyWithModifier::new(BareKey::Char('j')),
            KeyWithModifier::new(BareKey::Char('k')),
            KeyWithModifier::new(BareKey::Char('l')),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<hjkl>".to_string())
    }

    #[test]
    fn style_key_with_modifier_special_group_all_arrows() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Left),
            KeyWithModifier::new(BareKey::Down),
            KeyWithModifier::new(BareKey::Up),
            KeyWithModifier::new(BareKey::Right),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<←↓↑→>".to_string())
    }

    #[test]
    fn style_key_with_modifier_special_group_left_right_arrows() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Left),
            KeyWithModifier::new(BareKey::Right),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<←→>".to_string())
    }

    #[test]
    fn style_key_with_modifier_special_group_down_up_arrows() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Down),
            KeyWithModifier::new(BareKey::Up),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<↓↑>".to_string())
    }

    #[test]
    fn style_key_with_modifier_common_ctrl_modifier_chars() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('a')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('b')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('c')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('d')).with_ctrl_modifier(),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "Ctrl + <a|b|c|d>".to_string())
    }

    #[test]
    fn style_key_with_modifier_common_alt_modifier_chars() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('a')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('b')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('c')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('d')).with_alt_modifier(),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "Alt + <a|b|c|d>".to_string())
    }

    #[test]
    fn style_key_with_modifier_common_alt_modifier_with_special_group_all_arrows() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Left).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Down).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Up).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Right).with_alt_modifier(),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "Alt + <←↓↑→>".to_string())
    }

    #[test]
    fn style_key_with_modifier_ctrl_alt_char_mixed() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Char('a')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char('b')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char('c')),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "<Alt a|Ctrl b|c>".to_string())
    }

    #[test]
    fn style_key_with_modifier_unprintables() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Backspace),
            KeyWithModifier::new(BareKey::Enter),
            KeyWithModifier::new(BareKey::Char(' ')),
            KeyWithModifier::new(BareKey::Tab),
            KeyWithModifier::new(BareKey::PageDown),
            KeyWithModifier::new(BareKey::Delete),
            KeyWithModifier::new(BareKey::Home),
            KeyWithModifier::new(BareKey::End),
            KeyWithModifier::new(BareKey::Insert),
            KeyWithModifier::new(BareKey::Tab),
            KeyWithModifier::new(BareKey::Esc),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(
            ret,
            "<BACKSPACE|ENTER|SPACE|TAB|PgDn|DEL|HOME|END|INS|TAB|ESC>".to_string()
        )
    }

    #[test]
    fn style_key_with_modifier_unprintables_with_common_ctrl_modifier() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Enter).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Char(' ')).with_ctrl_modifier(),
            KeyWithModifier::new(BareKey::Tab).with_ctrl_modifier(),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "Ctrl + <ENTER|SPACE|TAB>".to_string())
    }

    #[test]
    fn style_key_with_modifier_unprintables_with_common_alt_modifier() {
        let keyvec = vec![
            KeyWithModifier::new(BareKey::Enter).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Char(' ')).with_alt_modifier(),
            KeyWithModifier::new(BareKey::Tab).with_alt_modifier(),
        ];

        let ret = style_key_with_modifier(&keyvec);
        let ret = plain_text(&PaintedLine(&ret));

        assert_eq!(ret, "Alt + <ENTER|SPACE|TAB>".to_string())
    }
}

#[cfg(test)]
mod hover_tests {
    use super::*;

    fn ctrl(c: char) -> KeyWithModifier {
        KeyWithModifier::new(BareKey::Char(c)).with_ctrl_modifier()
    }

    fn to_mode(input_mode: InputMode) -> Vec<Action> {
        vec![Action::SwitchToMode { input_mode }]
    }

    fn mode_info(mode: InputMode) -> ModeInfo {
        ModeInfo {
            mode,
            base_mode: Some(InputMode::Normal),
            keybinds: vec![
                (
                    InputMode::Normal,
                    vec![
                        (ctrl('g'), to_mode(InputMode::Locked)),
                        (ctrl('p'), to_mode(InputMode::Pane)),
                        (ctrl('q'), vec![Action::Quit]),
                    ],
                ),
                (
                    InputMode::Pane,
                    vec![(ctrl('p'), to_mode(InputMode::Normal))],
                ),
                (
                    InputMode::Locked,
                    vec![(ctrl('g'), to_mode(InputMode::Normal))],
                ),
            ],
            ..Default::default()
        }
    }

    fn status_bar(mode: InputMode) -> StatusBar {
        let mut bar = StatusBar::default();
        bar.slots.insert(0, SlotConfig::default());
        bar.clients.insert(
            1,
            ClientState {
                mode_info: mode_info(mode),
                ..Default::default()
            },
        );
        bar
    }

    fn region_start(bar: &StatusBar, actions: &[Action]) -> usize {
        bar.slot_clients[&(0, 1)]
            .clicks
            .iter()
            .find(|region| region.actions.as_slice() == actions)
            .map(|region| region.start)
            .unwrap_or_else(|| panic!("{:?} is not clickable", actions))
    }

    #[test]
    fn a_resting_mouse_keeps_its_hover_when_the_bar_changes_under_it() {
        let mut bar = status_bar(InputMode::Normal);
        bar.render_client(1, 200, 0, 1, &SystemMeters::default());
        let lock_col = region_start(&bar, &to_mode(InputMode::Locked));
        assert!(bar.update_client(&Event::Mouse(Mouse::Hover(0, lock_col)), 1, Some(0)));
        assert_eq!(bar.clients[&1].hovered, Some(to_mode(InputMode::Locked)));

        bar.update_client(&Event::Mouse(Mouse::LeftClick(0, lock_col)), 1, Some(0));
        bar.update_client(&Event::ModeUpdate(mode_info(InputMode::Locked)), 1, Some(0));
        bar.render_client(1, 200, 0, 1, &SystemMeters::default());
        assert_eq!(region_start(&bar, &to_mode(InputMode::Normal)), lock_col);
        assert_eq!(bar.clients[&1].hovered, Some(to_mode(InputMode::Normal)));
    }

    #[test]
    fn leaving_another_slot_does_not_clear_the_hover() {
        let mut bar = status_bar(InputMode::Normal);
        bar.slots.insert(7, SlotConfig::default());
        bar.render_client(1, 200, 0, 1, &SystemMeters::default());
        bar.render_client(1, 200, 7, 1, &SystemMeters::default());
        let pane_col = region_start(&bar, &to_mode(InputMode::Pane));
        bar.update_client(&Event::Mouse(Mouse::Hover(0, pane_col)), 1, Some(0));
        assert!(!bar.update_client(&Event::Mouse(Mouse::Hover(0, 65535)), 1, Some(7)));
        assert_eq!(bar.clients[&1].hovered, Some(to_mode(InputMode::Pane)));
        assert!(bar.update_client(&Event::Mouse(Mouse::Hover(0, 65535)), 1, Some(0)));
        assert_eq!(bar.clients[&1].hovered, None);
        assert_eq!(bar.clients[&1].hover_at, None);
    }

    fn hidden_style_in(mode: InputMode) -> ModeInfo {
        ModeInfo {
            mode,
            base_mode: Some(InputMode::Normal),
            bottom_bar_style: Some(BottomBarStyle::Hidden),
            ..Default::default()
        }
    }

    #[test]
    fn the_hidden_style_collapses_the_bar_and_overlays_it_in_the_other_modes() {
        let normal = hidden_style_in(InputMode::Normal);
        let locked = hidden_style_in(InputMode::Locked);
        let pane = hidden_style_in(InputMode::Pane);
        // collapsed in the base mode and when locked
        assert_eq!(collapse_for([&normal].into_iter(), false), (true, false));
        assert_eq!(collapse_for([&locked].into_iter(), false), (true, false));
        // drawn over the panes in a mode that lists its keys (by any client)
        assert_eq!(collapse_for([&pane].into_iter(), false), (true, true));
        assert_eq!(
            collapse_for([&normal, &pane].into_iter(), false),
            (true, true)
        );
        // the meters need the bar's row
        assert_eq!(collapse_for([&normal].into_iter(), true), (false, false));
        assert_eq!(collapse_for([&pane].into_iter(), true), (false, false));
    }

    #[test]
    fn the_bar_collapses_only_while_every_client_has_the_hidden_style() {
        let hidden = hidden_style_in(InputMode::Normal);
        let shown = ModeInfo {
            bottom_bar_style: Some(BottomBarStyle::Default),
            ..Default::default()
        };
        let unknown = ModeInfo::default();
        assert_eq!(
            collapse_for([&hidden, &shown].into_iter(), false),
            (false, false)
        );
        assert_eq!(collapse_for([&unknown].into_iter(), false), (false, false));
        // no clients: nothing to hide it from
        assert_eq!(collapse_for(std::iter::empty(), false), (false, false));
    }
}
