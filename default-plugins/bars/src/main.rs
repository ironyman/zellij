mod agent_panes;
mod attention;
mod click_actions;
mod compact_bar;
mod double_click;
mod keybinds;
mod link;
mod meters;
mod mode_hints;
mod output;
mod painting;
mod session_indicator;
mod status_bar;
mod tab_bar;
mod tab_drag;
mod tab_marker;
mod tab_menu;
mod tab_ribbon;
mod timers;

#[cfg(test)]
mod render_tests;

use std::collections::BTreeMap;
use zellij_tile::prelude::*;

use attention::AttentionBlink;
use compact_bar::CompactBar;
use keybinds::{take_keybinds, KeybindStore};
use link::Link;
use meters::{system_meters_setting, MeterPress, MeterRelease, MetersRanges, SystemMeters};
use mode_hints::ModeHints;
use status_bar::StatusBar;
use tab_bar::TabBar;
use tab_menu::{MenuRequest, TabMenu};
use timers::{TimerOwner, Timers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    TabBar,
    StatusBar,
    CompactBar,
    Link,
    ModeHints,
    TabMenu,
}

impl Role {
    fn from_configuration(configuration: &BTreeMap<String, String>) -> Role {
        match configuration.get("role").map(|r| r.as_str()) {
            Some("status-bar") => Role::StatusBar,
            Some("compact-bar") => Role::CompactBar,
            Some("link") => Role::Link,
            Some("mode-hints") => Role::ModeHints,
            Some(tab_menu::ROLE) => Role::TabMenu,
            _ => Role::TabBar,
        }
    }
}

pub fn displayed_session_name(mode_info: &ModeInfo) -> Option<String> {
    if mode_info.mode == InputMode::RenameSession {
        return match mode_info.session_name.as_deref() {
            Some(name) if !name.is_empty() => Some(name.to_owned()),
            _ => Some("Enter name...".to_owned()),
        };
    }
    mode_info.session_name.clone()
}

pub fn session_name_hidden(mode_info: &ModeInfo) -> bool {
    mode_info.style.hide_session_name && mode_info.mode != InputMode::RenameSession
}

#[derive(Debug, Clone, Default)]
pub struct ClientSeed {
    pub mode_info: ModeInfo,
    pub tabs: Vec<TabInfo>,
}

impl ClientSeed {
    fn apply(&mut self, event: &Event) {
        match event {
            Event::ModeUpdate(mode_info) => {
                self.mode_info = mode_info.clone();
            },
            Event::TabUpdate(tabs) => {
                if tabs.iter().any(|t| t.active) {
                    self.tabs = tabs.clone();
                }
            },
            _ => {},
        }
    }
}

#[derive(Default)]
struct State {
    slots: BTreeMap<SlotId, Role>,
    pending: BTreeMap<ClientId, ClientSeed>,
    tab_bar: TabBar,
    status_bar: StatusBar,
    compact_bar: CompactBar,
    link: Link,
    mode_hints: ModeHints,
    keybinds: KeybindStore,
    timers: Timers,
    tab_menu: TabMenu,
    system_meters: SystemMeters,
    attention_blink: AttentionBlink,
    // whether each bar is in the top half of the screen (the menus it opens go below it) or the
    // bottom one (above it), once known
    bar_at_top: BTreeMap<SlotId, bool>,
    // a left button press on the meters of a bar, until it is released: a click, or a meter
    // dragged onto another to move it there
    meter_press: Option<MeterPress>,
}

register_shared_plugin!(State);

impl State {
    fn role_has_slots(&self, role: Role) -> bool {
        match role {
            Role::TabBar => self.tab_bar.has_slots(),
            Role::StatusBar => self.status_bar.has_slots(),
            Role::CompactBar => self.compact_bar.has_slots(),
            Role::Link => self.link.has_slots(),
            Role::ModeHints => self.mode_hints.has_slots(),
            Role::TabMenu => self.tab_menu.has_slots(),
        }
    }

    fn sync_status_bar_collapsed(&mut self) {
        if self.status_bar.has_slots() {
            let meters_are_shown = self
                .system_meters
                .are_shown_at(SystemMetersPosition::Bottom);
            self.status_bar.sync_collapsed(meters_are_shown);
        }
    }

    /// Notes where the bars are (see `bar_at_top`).
    fn locate_bars(&mut self, manifest: &PaneManifest) {
        for panes in manifest.panes.values() {
            let bottom = panes
                .iter()
                .map(|pane| pane.pane_y + pane.pane_rows)
                .max()
                .unwrap_or(0);
            for pane in panes.iter().filter(|pane| pane.is_plugin) {
                if matches!(
                    self.slots.get(&pane.id),
                    Some(Role::TabBar | Role::StatusBar | Role::CompactBar)
                ) {
                    self.bar_at_top.insert(pane.id, pane.pane_y * 2 < bottom);
                }
            }
        }
    }

    /// Opens the menu that a right click in the bar `slot_id` (of `role`) asked for.
    fn open_menu(&mut self, mut request: MenuRequest, slot_id: SlotId, role: Role) {
        request.at_top = self
            .bar_at_top
            .get(&slot_id)
            .copied()
            .unwrap_or(role == Role::TabBar);
        self.tab_menu.open(request, &self.system_meters);
    }

    fn start_blink_timer(&mut self, should_start: bool) {
        if should_start {
            self.timers
                .start(TimerOwner::AttentionBlink, attention::BLINK_SECONDS);
        }
    }

    fn any_bar_has_slots(&self) -> bool {
        self.tab_bar.has_slots() || self.status_bar.has_slots() || self.compact_bar.has_slots()
    }

    fn snapshot_for(&self, role: Role) -> BTreeMap<ClientId, ClientSeed> {
        if role != Role::TabBar && self.tab_bar.has_slots() {
            self.tab_bar.snapshot()
        } else if role != Role::StatusBar && self.status_bar.has_slots() {
            self.status_bar.snapshot()
        } else if role != Role::CompactBar && self.compact_bar.has_slots() {
            self.compact_bar.snapshot()
        } else {
            self.pending.clone()
        }
    }

    fn store_keybinds(&mut self, event: &mut Event, client_id: Option<ClientId>) {
        let Some(keybinds) = take_keybinds(event) else {
            return;
        };
        match client_id {
            Some(client_id) => self.keybinds.set(client_id, keybinds),
            None => {
                let mut client_ids: Vec<ClientId> = self.keybinds.client_ids().collect();
                client_ids.extend(self.pending.keys().copied());
                client_ids.extend(self.tab_bar.client_ids());
                client_ids.extend(self.status_bar.client_ids());
                client_ids.extend(self.compact_bar.client_ids());
                client_ids.sort_unstable();
                client_ids.dedup();
                for client_id in client_ids {
                    self.keybinds.set(client_id, keybinds.clone());
                }
            },
        }
    }

    fn start_requested_timers(&mut self) {
        for seconds in self.tab_bar.take_timer_requests() {
            self.timers.start(TimerOwner::TabBar, seconds);
        }
        for seconds in self.status_bar.take_timer_requests() {
            self.timers.start(TimerOwner::StatusBar, seconds);
        }
    }

    fn dispatch_timer(&mut self, event: &Event, context: EventContext) -> RenderResponse {
        match self.timers.fired() {
            Some(TimerOwner::TabBar) => {
                let render = self.tab_bar.update(event, context);
                if self.tab_bar.has_slots() {
                    render
                } else {
                    RenderResponse::Nothing
                }
            },
            Some(TimerOwner::StatusBar) if self.status_bar.has_slots() => {
                self.status_bar.update(event, context)
            },
            Some(TimerOwner::AttentionBlink) => {
                if self.attention_blink.tick() {
                    self.start_blink_timer(true);
                    RenderResponse::All
                } else {
                    RenderResponse::Nothing
                }
            },
            _ => RenderResponse::Nothing,
        }
    }

    /// Where the system meters are in a bar's slot, as last rendered for a client.
    fn meters_ranges(
        &self,
        role: Role,
        slot_id: SlotId,
        client_id: ClientId,
    ) -> Option<&MetersRanges> {
        match role {
            Role::TabBar => self.tab_bar.meters_ranges(slot_id, client_id),
            Role::StatusBar => self.status_bar.meters_ranges(slot_id, client_id),
            Role::CompactBar => self.compact_bar.meters_ranges(slot_id, client_id),
            _ => None,
        }
    }

    /// Takes a left button press on the meters of a bar, and the button held and released after
    /// it (see `MeterPress`), so that a meter can be dragged along them. Returns what to render if
    /// it took the event.
    fn meters_mouse(
        &mut self,
        mouse: &Mouse,
        role: Role,
        context: &EventContext,
    ) -> Option<RenderResponse> {
        let (slot_id, client_id) = (context.slot_id?, context.client_id?);
        let ranges = self.meters_ranges(role, slot_id, client_id)?.clone();
        let is_ours = |press: &MeterPress| press.slot_id == slot_id && press.client_id == client_id;
        match mouse {
            Mouse::LeftClick(_, col) => {
                // (a Ctrl click opens another pane, see `MetersRanges::click_with`)
                let ctrl = mouse_modifiers().contains(&KeyModifier::Ctrl);
                self.meter_press =
                    MeterPress::at(&ranges, *col, slot_id, client_id, &self.system_meters)
                        .map(|mut press| {
                            press.new_pane = ctrl;
                            press
                        });
                self.meter_press.as_ref().map(|_| RenderResponse::Nothing)
            },
            Mouse::Hold(_, col) => {
                let press = self.meter_press.as_mut().filter(|press| is_ours(press))?;
                if let Some(order) = press.hold(&ranges, *col, &self.system_meters) {
                    // (every bar shows the meters in the order they are dragged into)
                    self.system_meters.preview(order);
                    return Some(RenderResponse::All);
                }
                Some(RenderResponse::Nothing)
            },
            Mouse::Release(_, col) => {
                let press = self.meter_press.take().filter(|press| is_ours(press))?;
                let release = press.release(&ranges, *col, &self.system_meters);
                let saved = matches!(release, MeterRelease::Reorder(_));
                match release {
                    MeterRelease::Click(col) => {
                        ranges.click_with(col, press.new_pane);
                    },
                    MeterRelease::Reorder(order) => {
                        // (saved in the configuration file; the meters keep the order they
                        // were dragged into until the stats come in it)
                        let save_configuration_file = true;
                        reconfigure(system_meters_setting(&order), save_configuration_file);
                    },
                    MeterRelease::Nothing => {},
                }
                self.system_meters
                    .end_preview(saved, &press.original_order());
                Some(RenderResponse::All)
            },
            _ => None,
        }
    }

    fn update_bars(&mut self, event: &Event, context: EventContext) -> RenderResponse {
        match event {
            Event::Timer(_) => self.dispatch_timer(event, context),
            Event::Mouse(_) | Event::Key(_) => {
                let role = context
                    .slot_id
                    .and_then(|slot_id| self.slots.get(&slot_id).copied());
                let is_bar = matches!(
                    role,
                    Some(Role::TabBar | Role::StatusBar | Role::CompactBar)
                );
                if is_bar && matches!(event, Event::Mouse(Mouse::LeftClick(..))) {
                    self.tab_menu.close_all();
                }
                if let (Event::Mouse(mouse), Some(role)) = (event, role) {
                    if is_bar {
                        if let Some(render) = self.meters_mouse(mouse, role, &context) {
                            return render;
                        }
                    }
                }
                let render = match role {
                    Some(Role::TabBar) => self.tab_bar.update(event, context),
                    Some(Role::StatusBar) => self.status_bar.update(event, context),
                    Some(Role::CompactBar) => {
                        self.compact_bar.update(event, context, &mut self.keybinds)
                    },
                    Some(Role::TabMenu) => {
                        self.tab_menu.update(event, context, &self.system_meters)
                    },
                    _ => RenderResponse::Nothing,
                };
                let menu_request = match role {
                    Some(Role::TabBar) => self.tab_bar.take_menu_request(),
                    Some(Role::StatusBar) => self.status_bar.take_menu_request(),
                    Some(Role::CompactBar) => self.compact_bar.take_menu_request(),
                    _ => None,
                };
                if let (Some(request), Some(role), Some(slot_id)) =
                    (menu_request, role, context.slot_id)
                {
                    self.open_menu(request, slot_id, role);
                }
                render
            },
            _ => {
                let mut render = RenderResponse::Nothing;
                if !self.any_bar_has_slots() {
                    if let Some(client_id) = context.client_id {
                        if matches!(
                            event,
                            Event::ModeUpdate(_) | Event::TabUpdate(_) | Event::InitialKeybinds(_)
                        ) {
                            self.pending.entry(client_id).or_default().apply(event);
                        }
                    }
                }
                if self.tab_bar.has_slots() {
                    render = render.merge(self.tab_bar.update(event, context));
                }
                if self.status_bar.has_slots() {
                    render = render.merge(self.status_bar.update(event, context));
                    if matches!(event, Event::ModeUpdate(_)) {
                        self.sync_status_bar_collapsed();
                    }
                }
                if self.compact_bar.has_slots() {
                    render =
                        render.merge(self.compact_bar.update(event, context, &mut self.keybinds));
                }
                if self.link.has_slots() {
                    self.link.update(event);
                }
                render = render.merge(self.mode_hints.update(event, context));
                if self.tab_menu.has_slots() {
                    render =
                        render.merge(self.tab_menu.update(event, context, &self.system_meters));
                }
                render
            },
        }
    }

    fn snapshot_of(&self, role: Role) -> BTreeMap<ClientId, ClientSeed> {
        match role {
            Role::TabBar => self.tab_bar.snapshot(),
            Role::StatusBar => self.status_bar.snapshot(),
            Role::CompactBar => self.compact_bar.snapshot(),
            Role::Link | Role::ModeHints | Role::TabMenu => BTreeMap::new(),
        }
    }
}

impl ZellijSharedPlugin for State {
    fn slot_added(&mut self, slot: Slot) {
        let role = Role::from_configuration(&slot.configuration);
        if role == Role::TabMenu {
            // a floating pane to pick from, not a bar
            self.slots.insert(slot.id, role);
            self.tab_menu.slot_added(&slot, &self.system_meters);
            return;
        }
        if slot.kind == SlotKind::Pane && role != Role::ModeHints {
            set_selectable(false);
        }
        if role != Role::ModeHints {
            // (to tell where the bars are, see `bar_at_top`, and what the AI agents in the panes
            // are doing, for the menu of the AI usage meters)
            subscribe(&[EventType::PaneUpdate, EventType::CwdChanged]);
        }
        if role != Role::Link && role != Role::ModeHints && !self.role_has_slots(role) {
            let seeds = self.snapshot_for(role);
            match role {
                Role::TabBar => self.tab_bar.seed(&seeds),
                Role::StatusBar => self.status_bar.seed(&seeds),
                Role::CompactBar => self.compact_bar.seed(&seeds),
                Role::Link | Role::ModeHints | Role::TabMenu => {},
            }
        }
        self.slots.insert(slot.id, role);
        match role {
            Role::TabBar => self.tab_bar.slot_added(&slot),
            Role::StatusBar => self.status_bar.slot_added(&slot),
            Role::CompactBar => self.compact_bar.slot_added(&slot),
            Role::Link => self.link.slot_added(&slot),
            Role::ModeHints => self.mode_hints.slot_added(&slot),
            Role::TabMenu => {},
        }
        if self.any_bar_has_slots() {
            self.pending.clear();
        }
        if role == Role::StatusBar {
            self.sync_status_bar_collapsed();
        }
    }

    fn slot_removed(&mut self, slot_id: SlotId) {
        self.bar_at_top.remove(&slot_id);
        let Some(role) = self.slots.remove(&slot_id) else {
            return;
        };
        match role {
            Role::TabBar => self.tab_bar.slot_removed(slot_id),
            Role::StatusBar => self.status_bar.slot_removed(slot_id),
            Role::CompactBar => self.compact_bar.slot_removed(slot_id),
            Role::Link => self.link.slot_removed(slot_id),
            Role::ModeHints => self.mode_hints.slot_removed(slot_id),
            Role::TabMenu => {
                self.tab_menu.slot_removed(slot_id);
                return;
            },
        }
        if role != Role::Link && role != Role::ModeHints && !self.role_has_slots(role) {
            if !self.any_bar_has_slots() {
                self.pending = self.snapshot_of(role);
            }
            match role {
                Role::TabBar => self.tab_bar.reset(),
                Role::StatusBar => self.status_bar.reset(),
                Role::CompactBar => self.compact_bar.reset(),
                Role::Link | Role::ModeHints | Role::TabMenu => {},
            }
        }
    }

    fn client_connected(&mut self, client_id: ClientId) {
        if self.tab_bar.has_slots() {
            self.tab_bar.client_connected(client_id);
        }
        if self.status_bar.has_slots() {
            self.status_bar.client_connected(client_id);
        }
        if self.compact_bar.has_slots() {
            self.compact_bar.client_connected(client_id);
        }
    }

    fn client_disconnected(&mut self, client_id: ClientId) {
        self.pending.remove(&client_id);
        self.keybinds.remove(client_id);
        self.tab_bar.client_disconnected(client_id);
        self.status_bar.client_disconnected(client_id);
        self.compact_bar.client_disconnected(client_id);
        self.mode_hints.client_disconnected(client_id);
        self.tab_menu.client_disconnected(client_id);
        self.sync_status_bar_collapsed();
    }

    fn update(&mut self, mut event: Event, context: EventContext) -> RenderResponse {
        if let Event::SystemStats(stats) = event {
            let changed = self.system_meters.update(stats);
            // the bar stays up to show the meters
            self.sync_status_bar_collapsed();
            // (the AI menu shows the usage, and the settings the menus change come back with the
            // stats)
            let menus = self.tab_menu.refresh_menus(&self.system_meters);
            return if changed { RenderResponse::All } else { menus };
        }
        let agents = self.tab_menu.track_agents(&event, &self.system_meters);
        let start_blink = match &event {
            Event::TabUpdate(tabs) => self.attention_blink.tabs_updated(tabs),
            Event::ModeUpdate(mode_info) => self.attention_blink.mode_updated(mode_info),
            _ => false,
        };
        self.start_blink_timer(start_blink);
        if let Event::PaneUpdate(manifest) = &event {
            self.locate_bars(manifest);
        }
        self.compact_bar.ensure_toggle_keybinds(context.client_id);
        self.store_keybinds(&mut event, context.client_id);
        let render = self.update_bars(&event, context).merge(agents);
        self.start_requested_timers();
        render
    }

    fn pipe(&mut self, pipe_message: PipeMessage, context: EventContext) -> RenderResponse {
        if pipe_message.name == tab_menu::AI_TASK_MENU_ITEMS_MESSAGE && pipe_message.is_private {
            let payload = pipe_message.payload.as_deref().unwrap_or_default();
            return self.tab_menu.set_ai_tasks(payload, &self.system_meters);
        }
        self.compact_bar.ensure_toggle_keybinds(context.client_id);
        if pipe_message.name == session_indicator::PANEL_SIZE_PIPE {
            let mut render = RenderResponse::Nothing;
            if self.tab_bar.has_slots() {
                render = render.merge(self.tab_bar.pipe(&pipe_message));
            }
            if self.compact_bar.has_slots() {
                render = render.merge(self.compact_bar.session_indicator_pipe(&pipe_message));
            }
            return render;
        }
        if self.compact_bar.has_slots() {
            self.compact_bar
                .pipe(pipe_message, context, &mut self.keybinds)
        } else {
            RenderResponse::Nothing
        }
    }

    fn render(&mut self, rows: usize, cols: usize, slot_id: SlotId, client_id: ClientId) {
        match self.slots.get(&slot_id) {
            Some(Role::TabBar) => self.tab_bar.render(
                rows,
                cols,
                slot_id,
                client_id,
                &mut self.keybinds,
                &self.system_meters,
            ),
            Some(Role::StatusBar) => self.status_bar.render(
                rows,
                cols,
                slot_id,
                client_id,
                &mut self.keybinds,
                &self.system_meters,
            ),
            Some(Role::CompactBar) => self.compact_bar.render(
                rows,
                cols,
                slot_id,
                client_id,
                &mut self.keybinds,
                &self.system_meters,
            ),
            Some(Role::TabMenu) => self
                .tab_menu
                .render(rows, cols, slot_id, &self.system_meters),
            Some(Role::ModeHints) => {
                self.mode_hints
                    .render(rows, cols, slot_id, client_id, &mut self.keybinds)
            },
            _ => {},
        }
    }
}
