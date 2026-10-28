//! The menus that right clicking opens: that of a tab in the tab bar (below it), of the new tab
//! button, and of the Claude usage and git meters (next to the bar they are in). Each is a
//! floating pane of this plugin (a slot with the `tab-menu` role).

use std::collections::BTreeMap;
use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;

use crate::meters::{message_palette, MeterMenu, MetersRanges, SystemMeters};

const CONFIG_ROLE: &str = "role";
pub const ROLE: &str = "tab-menu";
const CONFIG_TAB_ID: &str = "tab_id";
// set instead of the tab id for the other menus (see `MenuOf::name`)
const CONFIG_MENU: &str = "menu";
// for the menu of the new tab button: whether the client is locked, and the key that (un)locks
const CONFIG_LOCKED: &str = "locked";
const CONFIG_LOCK_KEY: &str = "lock_key";
const CONFIG_CLIENT_ID: &str = "client_id";
// makes every menu a new slot rather than the one opened before (the server sends the launch
// message to an existing slot with the same configuration)
const CONFIG_LAUNCH: &str = "launch";
// a floating pane placed further down than there is room for goes to the bottom of the screen
const BOTTOM_ROW: &str = "65535";

/// What a menu is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuOf {
    // the id of the tab
    Tab(usize),
    NewTabButton,
    Meter(MeterMenu),
}

impl MenuOf {
    const NOT_TABS: [MenuOf; 3] = [
        MenuOf::NewTabButton,
        MenuOf::Meter(MeterMenu::ClaudeUsage),
        MenuOf::Meter(MeterMenu::Git),
    ];
    /// What the `menu` configuration says, for the menus that are not of a tab.
    fn name(self) -> &'static str {
        match self {
            MenuOf::Tab(_) => "tab",
            MenuOf::NewTabButton => "new_tab",
            MenuOf::Meter(MeterMenu::ClaudeUsage) => "claude_usage",
            MenuOf::Meter(MeterMenu::Git) => "git",
        }
    }
    fn from_config(config: &BTreeMap<String, String>) -> Option<MenuOf> {
        if let Some(tab_id) = config.get(CONFIG_TAB_ID).and_then(|id| id.parse().ok()) {
            return Some(MenuOf::Tab(tab_id));
        }
        let name = config.get(CONFIG_MENU)?;
        MenuOf::NOT_TABS.into_iter().find(|of| of.name() == name)
    }
    /// What the menu offers - for a tab's menu, `tab` out of `tabs`.
    fn items(self, tab: Option<(&TabInfo, &[TabInfo])>) -> Vec<MenuItem> {
        match self {
            MenuOf::Tab(_) => tab
                .map(|(tab, tabs)| MenuItem::for_tab(tab, tabs.len()))
                .unwrap_or_default(),
            MenuOf::NewTabButton => MenuItem::NEW_TAB_BUTTON.to_vec(),
            MenuOf::Meter(MeterMenu::ClaudeUsage) => vec![MenuItem::ShowClaudeUsage],
            MenuOf::Meter(MeterMenu::Git) => vec![MenuItem::ShowGitProjects],
        }
    }
    /// How many lines above the items only show something (the items start below them).
    fn info_line_count(self) -> usize {
        match self {
            MenuOf::Meter(MeterMenu::ClaudeUsage) => 1,
            _ => 0,
        }
    }
    fn info_lines(self, meters: &SystemMeters) -> Vec<String> {
        match self {
            MenuOf::Meter(MeterMenu::ClaudeUsage) => {
                let weekly = match meters.claude_weekly_percent() {
                    Some(percent) => format!("{:.0}%", percent),
                    None => "-".to_owned(),
                };
                vec![format!("Weekly usage: {}", weekly)]
            },
            _ => vec![],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    // a tab's
    Rename,
    MoveLeft,
    MoveRight,
    ToggleSync,
    NewTab,
    Close,
    CloseOthers,
    // the new tab button's
    ToggleLock,
    ShowPalette,
    ShowPanes,
    ShowSessions,
    ToggleBottomBar,
    ToggleCompactTabs,
    Detach,
    Quit,
    // the meters'
    ShowClaudeUsage,
    ShowGitProjects,
}

impl MenuItem {
    const NEW_TAB_BUTTON: [MenuItem; 8] = [
        MenuItem::ToggleLock,
        MenuItem::ShowPalette,
        MenuItem::ShowPanes,
        MenuItem::ShowSessions,
        MenuItem::ToggleBottomBar,
        MenuItem::ToggleCompactTabs,
        MenuItem::Detach,
        MenuItem::Quit,
    ];
    /// What the menu of `tab` offers, out of `tab_count` tabs.
    pub fn for_tab(tab: &TabInfo, tab_count: usize) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::Rename];
        if tab.position > 0 {
            items.push(MenuItem::MoveLeft);
        }
        if tab.position + 1 < tab_count {
            items.push(MenuItem::MoveRight);
        }
        items.extend([MenuItem::ToggleSync, MenuItem::NewTab, MenuItem::Close]);
        if tab_count > 1 {
            items.push(MenuItem::CloseOthers);
        }
        items
    }
    /// What it says - in the menu of `tab`, if it is a tab's, of a client that is `locked` or not.
    pub fn label(&self, tab: Option<&TabInfo>, locked: bool) -> &'static str {
        match self {
            MenuItem::Rename => "Rename",
            MenuItem::MoveLeft => "Move left",
            MenuItem::MoveRight => "Move right",
            MenuItem::ToggleSync if tab.map_or(false, |t| t.is_sync_panes_active) => {
                "Stop syncing panes"
            },
            MenuItem::ToggleSync => "Sync panes",
            MenuItem::NewTab => "New tab",
            MenuItem::Close => "Close",
            MenuItem::CloseOthers => "Close other tabs",
            MenuItem::ToggleLock if locked => "Unlock",
            MenuItem::ToggleLock => "Lock",
            MenuItem::ShowPalette => "Command palette",
            MenuItem::ShowPanes => "Show panes",
            MenuItem::ShowSessions => "Show sessions",
            MenuItem::ToggleBottomBar => "Toggle bottom bar",
            MenuItem::ToggleCompactTabs => "Toggle compact tabs",
            MenuItem::Detach => "Detach session",
            MenuItem::Quit => "Exit session",
            MenuItem::ShowClaudeUsage => "Show Claude usage",
            MenuItem::ShowGitProjects => "Show git projects",
        }
    }
    /// Whether it closes something (it is shown in red).
    fn is_destructive(&self) -> bool {
        matches!(self, MenuItem::Close | MenuItem::CloseOthers | MenuItem::Quit)
    }
    /// The message to the command palette that does it, for the items the palette does.
    fn palette_message(&self) -> Option<&'static str> {
        match self {
            MenuItem::ShowPalette => Some("open"),
            MenuItem::ShowPanes => Some("show_panes"),
            MenuItem::ShowSessions => Some("show_sessions"),
            MenuItem::ToggleBottomBar => Some("toggle_bottom_bar"),
            MenuItem::ToggleCompactTabs => Some("toggle_compact_tabs"),
            MenuItem::ShowClaudeUsage => Some("show_claude_usage"),
            MenuItem::ShowGitProjects => Some("show_git_projects"),
            _ => None,
        }
    }
    /// Does it - to `tab`, for an item of a tab's menu, for the client the menu is open for
    /// (`tabs` are all of its tabs, and it is `locked` or not).
    fn run(&self, tab: Option<(&TabInfo, &[TabInfo])>, locked: bool) {
        if let Some(message) = self.palette_message() {
            message_palette(message);
            return;
        }
        match self {
            MenuItem::ToggleLock => {
                let mode = if locked {
                    InputMode::Normal
                } else {
                    InputMode::Locked
                };
                switch_to_input_mode(&mode);
                return;
            },
            MenuItem::Detach => {
                detach();
                return;
            },
            MenuItem::Quit => {
                quit_zellij();
                return;
            },
            _ => {},
        }
        let Some((tab, tabs)) = tab else {
            return;
        };
        let focus_tab = || switch_tab_to(tab.position as u32 + 1);
        match self {
            MenuItem::Rename => {
                focus_tab();
                switch_to_input_mode(&InputMode::RenameTab);
                // what the default "r" in tab mode does: start from an empty name
                run_action(Action::TabNameInput { input: vec![0] }, BTreeMap::new());
            },
            // the tab to move or sync has to be the active one (the actions that take a tab id
            // are not available to plugins)
            MenuItem::MoveLeft | MenuItem::MoveRight => {
                focus_tab();
                let direction = if *self == MenuItem::MoveLeft {
                    Direction::Left
                } else {
                    Direction::Right
                };
                run_action(Action::MoveTab { direction }, BTreeMap::new());
            },
            MenuItem::ToggleSync => {
                focus_tab();
                toggle_active_tab_sync();
            },
            MenuItem::NewTab => {
                new_tab::<&str>(None, None);
            },
            MenuItem::Close => close_tab_with_id(tab.tab_id as u64),
            MenuItem::CloseOthers => {
                for other in tabs.iter().filter(|t| t.tab_id != tab.tab_id) {
                    close_tab_with_id(other.tab_id as u64);
                }
            },
            _ => {},
        }
    }
}

#[derive(Debug, Clone)]
enum RequestOf {
    Tab {
        tab: TabInfo,
        tabs: Vec<TabInfo>,
    },
    NewTabButton {
        locked: bool,
        lock_key: Option<String>,
    },
    Meter(MeterMenu),
}

/// Asks for a menu, from a right click in a bar.
#[derive(Debug, Clone)]
pub struct MenuRequest {
    of: RequestOf,
    pub client_id: ClientId,
    // the column the menu opens at, and the one it does not go past (it moves left instead), if
    // known
    column: usize,
    end: Option<usize>,
    /// Whether the bar is at the top of the screen (the menu opens below it) or at the bottom
    /// (above it).
    pub at_top: bool,
}

impl MenuRequest {
    /// The menu of `tab` (out of `tabs`), that starts at `column` of the tab bar.
    pub fn tab(tab: TabInfo, tabs: Vec<TabInfo>, client_id: ClientId, column: usize) -> Self {
        // within the screen, when the tab is near its right edge
        let end = Some(tab.display_area_columns).filter(|columns| *columns > 0);
        MenuRequest {
            of: RequestOf::Tab { tab, tabs },
            client_id,
            column,
            end,
            at_top: true,
        }
    }
    /// The menu of the new tab button, at `column` of a bar `end` columns wide.
    pub fn new_tab_button(client_id: ClientId, column: usize, end: usize, locked: bool) -> Self {
        MenuRequest {
            of: RequestOf::NewTabButton {
                locked,
                lock_key: None,
            },
            client_id,
            column,
            end: Some(end),
            at_top: true,
        }
    }
    /// For a right click at `col` on a bar: the menu of the meters there, if they have one.
    pub fn for_meters(
        meters_ranges: &MetersRanges,
        col: usize,
        client_id: ClientId,
    ) -> Option<Self> {
        let (menu, column, meters_end) = meters_ranges.menu_at(col)?;
        Some(MenuRequest {
            of: RequestOf::Meter(menu),
            client_id,
            column,
            end: Some(meters_end),
            at_top: true,
        })
    }
    /// For the menu of the new tab button, which shows the key that (un)locks: whether the client
    /// is locked.
    pub fn wants_lock_key(&self) -> Option<bool> {
        match &self.of {
            RequestOf::NewTabButton { locked, .. } => Some(*locked),
            _ => None,
        }
    }
    pub fn set_lock_key(&mut self, key: String) {
        if let RequestOf::NewTabButton { lock_key, .. } = &mut self.of {
            *lock_key = Some(key);
        }
    }
}

#[derive(Debug)]
struct MenuSlot {
    of: MenuOf,
    client_id: Option<ClientId>,
    // (for the menu of the new tab button)
    locked: bool,
    lock_key: Option<String>,
    selected: usize,
    // it closes when it loses focus, once it had it
    was_focused: bool,
    // ...and when the client switches to another tab
    active_tab_id: Option<usize>,
    // ...and when the floating panes are hidden, once they were shown: a click outside it, on a
    // tiled pane, hides them (the menu stays the focused floating pane then)
    saw_floating_panes: bool,
}

/// An item as the menu shows it: its label, and the key that does the same, if shown.
fn item_text<'a>(
    item: MenuItem,
    tab: Option<&TabInfo>,
    locked: bool,
    lock_key: Option<&'a str>,
) -> (&'static str, Option<&'a str>) {
    let key = match item {
        MenuItem::ToggleLock => lock_key,
        _ => None,
    };
    (item.label(tab, locked), key)
}

#[derive(Debug, Default)]
pub struct TabMenu {
    slots: BTreeMap<SlotId, MenuSlot>,
    tabs: BTreeMap<ClientId, Vec<TabInfo>>,
    launches: u64,
}

impl TabMenu {
    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }

    pub fn slot_added(&mut self, slot: &Slot) {
        let config = &slot.configuration;
        let Some(of) = MenuOf::from_config(config) else {
            return;
        };
        let client_id = config.get(CONFIG_CLIENT_ID).and_then(|id| id.parse().ok());
        let active_tab_id = client_id
            .and_then(|client_id| self.tabs.get(&client_id))
            .and_then(|tabs| tabs.iter().find(|t| t.active))
            .map(|t| t.tab_id);
        self.slots.insert(
            slot.id,
            MenuSlot {
                of,
                client_id,
                locked: config.get(CONFIG_LOCKED).map(|l| l.as_str()) == Some("true"),
                lock_key: config.get(CONFIG_LOCK_KEY).cloned(),
                selected: 0,
                was_focused: false,
                active_tab_id,
                saw_floating_panes: false,
            },
        );
        subscribe(&[
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::Mouse,
            EventType::Key,
        ]);
    }

    pub fn slot_removed(&mut self, slot_id: SlotId) {
        self.slots.remove(&slot_id);
    }

    pub fn client_disconnected(&mut self, client_id: ClientId) {
        self.tabs.remove(&client_id);
    }

    /// Opens the menu that `request` asks for, in place of any that is open.
    pub fn open(&mut self, request: MenuRequest, meters: &SystemMeters) {
        self.close_all();
        let client_id = request.client_id;
        if let RequestOf::Tab { tabs, .. } = &request.of {
            self.tabs.insert(client_id, tabs.clone());
        }
        let (of, title, tab, locked, lock_key) = match &request.of {
            RequestOf::Tab { tab, tabs } => (
                MenuOf::Tab(tab.tab_id),
                format!("Tab {}", tab.position + 1),
                Some((tab, tabs.as_slice())),
                false,
                None,
            ),
            RequestOf::NewTabButton { locked, lock_key } => (
                MenuOf::NewTabButton,
                "Session".to_owned(),
                None,
                *locked,
                lock_key.as_deref(),
            ),
            RequestOf::Meter(menu) => {
                let title = match menu {
                    MeterMenu::ClaudeUsage => "Claude usage",
                    MeterMenu::Git => "Git",
                };
                (MenuOf::Meter(*menu), title.to_owned(), None, false, None)
            },
        };
        let items = of.items(tab);
        let info_lines = of.info_lines(meters);
        let width = items
            .iter()
            .map(|item| {
                let (label, key) = item_text(*item, tab.map(|(tab, _)| tab), locked, lock_key);
                // (the key goes at the right end, at least two columns away)
                label.chars().count() + key.map_or(0, |key| key.chars().count() + 2)
            })
            .chain(info_lines.iter().map(|line| line.chars().count()))
            .max()
            .unwrap_or(0)
            // the frame and a space on either side
            + 4;
        // wide enough for the frame to fit the close button beside the title: the corners, the
        // title with a space on either side, a separator and " [x] "
        let width = width.max(title.chars().count() + 10);
        let height = info_lines.len() + items.len() + 2;
        let x = match request.end {
            Some(end) => request.column.min(end.saturating_sub(width)),
            None => request.column,
        };
        // right below a bar at the top (floating panes are placed relative to the area under
        // it), or right above one at the bottom
        let y = if request.at_top { "0" } else { BOTTOM_ROW };
        self.launches += 1;
        let mut config = BTreeMap::new();
        config.insert(CONFIG_ROLE.to_owned(), ROLE.to_owned());
        match of {
            MenuOf::Tab(tab_id) => {
                config.insert(CONFIG_TAB_ID.to_owned(), tab_id.to_string());
            },
            _ => {
                config.insert(CONFIG_MENU.to_owned(), of.name().to_owned());
            },
        }
        if of == MenuOf::NewTabButton {
            config.insert(CONFIG_LOCKED.to_owned(), locked.to_string());
            if let Some(lock_key) = lock_key {
                config.insert(CONFIG_LOCK_KEY.to_owned(), lock_key.to_owned());
            }
        }
        config.insert(CONFIG_CLIENT_ID.to_owned(), client_id.to_string());
        config.insert(CONFIG_LAUNCH.to_owned(), self.launches.to_string());
        let coordinates = FloatingPaneCoordinates::new(
            Some(x.to_string()),
            Some(y.to_owned()),
            Some(width.to_string()),
            Some(height.to_string()),
            Some(true),
            Some(false),
        )
        .unwrap_or_default();
        let message = MessageToPlugin::new("open_tab_menu")
            .with_plugin_url("zellij:OWN_URL")
            .with_plugin_config(config)
            .with_floating_pane_coordinates(coordinates)
            .new_plugin_instance_should_float(true)
            .new_plugin_instance_should_be_focused()
            .new_plugin_instance_should_have_pane_title(title);
        pipe_message_to_plugin(message);
    }

    pub fn close_all(&mut self) {
        for slot_id in std::mem::take(&mut self.slots).into_keys() {
            let _ = close_slot(slot_id);
        }
    }

    fn close(&mut self, slot_id: SlotId) {
        if self.slots.remove(&slot_id).is_some() {
            let _ = close_slot(slot_id);
        }
    }

    /// The tab a menu is for, if it is for one, and all the tabs of its client.
    fn tab_of(&self, slot: &MenuSlot) -> Option<(&TabInfo, &[TabInfo])> {
        let MenuOf::Tab(tab_id) = slot.of else {
            return None;
        };
        let tabs = slot
            .client_id
            .and_then(|client_id| self.tabs.get(&client_id))
            .or_else(|| self.tabs.values().next())?;
        let tab = tabs.iter().find(|t| t.tab_id == tab_id)?;
        Some((tab, tabs))
    }

    fn items_of(&self, slot: &MenuSlot) -> Vec<MenuItem> {
        slot.of.items(self.tab_of(slot))
    }

    /// The item on `line` of a menu, after the lines that only show something.
    fn item_index(&self, slot_id: SlotId, line: isize) -> Option<usize> {
        let info_line_count = self.slots.get(&slot_id)?.of.info_line_count();
        usize::try_from(line).ok()?.checked_sub(info_line_count)
    }

    fn choose(&mut self, slot_id: SlotId, index: usize) {
        if let Some(slot) = self.slots.get(&slot_id) {
            if let Some(item) = self.items_of(slot).get(index) {
                item.run(self.tab_of(slot), slot.locked);
            }
        }
        self.close(slot_id);
    }

    pub fn update(&mut self, event: &Event, context: EventContext) -> RenderResponse {
        match event {
            Event::TabUpdate(tabs) => {
                let Some(client_id) = context.client_id else {
                    return RenderResponse::Nothing;
                };
                self.tabs.insert(client_id, tabs.clone());
                let active_tab = tabs.iter().find(|t| t.active);
                let active_tab_id = active_tab.map(|t| t.tab_id);
                let floating_panes_shown = active_tab.map_or(false, |t| t.are_floating_panes_visible);
                let mut to_close = vec![];
                for (slot_id, slot) in self.slots.iter_mut() {
                    if slot.client_id.map_or(false, |c| c != client_id) {
                        continue;
                    }
                    let tab_is_gone = match slot.of {
                        MenuOf::Tab(tab_id) => !tabs.iter().any(|t| t.tab_id == tab_id),
                        _ => false,
                    };
                    let switched_tab =
                        slot.active_tab_id.is_some() && slot.active_tab_id != active_tab_id;
                    let floating_panes_hidden = slot.saw_floating_panes && !floating_panes_shown;
                    slot.saw_floating_panes |= floating_panes_shown;
                    if tab_is_gone || switched_tab || floating_panes_hidden {
                        to_close.push(*slot_id);
                    } else if slot.active_tab_id.is_none() {
                        slot.active_tab_id = active_tab_id;
                    }
                }
                for slot_id in to_close {
                    self.close(slot_id);
                }
                RenderResponse::Slots(self.slots.keys().copied().collect())
            },
            Event::PaneUpdate(manifest) => {
                let mut to_close = vec![];
                for (slot_id, slot) in self.slots.iter_mut() {
                    let pane = manifest
                        .panes
                        .values()
                        .flatten()
                        .find(|pane| pane.is_plugin && pane.id == *slot_id);
                    match pane {
                        Some(pane) if pane.is_focused => slot.was_focused = true,
                        Some(_) if slot.was_focused => to_close.push(*slot_id),
                        _ => {},
                    }
                }
                for slot_id in to_close {
                    self.close(slot_id);
                }
                RenderResponse::Nothing
            },
            Event::Key(key) => {
                let Some(slot_id) = context.slot_id else {
                    return RenderResponse::Nothing;
                };
                let Some(slot) = self.slots.get(&slot_id) else {
                    return RenderResponse::Nothing;
                };
                let count = self.items_of(slot).len();
                let selected = slot.selected;
                match key.bare_key {
                    BareKey::Up | BareKey::Char('k') if count > 0 => {
                        self.select(slot_id, (selected + count - 1) % count)
                    },
                    BareKey::Down | BareKey::Char('j') if count > 0 => {
                        self.select(slot_id, (selected + 1) % count)
                    },
                    BareKey::Enter | BareKey::Char(' ') => {
                        self.choose(slot_id, selected);
                        RenderResponse::Nothing
                    },
                    BareKey::Esc | BareKey::Char('q') => {
                        self.close(slot_id);
                        RenderResponse::Nothing
                    },
                    BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => {
                        self.close(slot_id);
                        RenderResponse::Nothing
                    },
                    _ => RenderResponse::Nothing,
                }
            },
            Event::Mouse(mouse) => {
                let Some(slot_id) = context.slot_id else {
                    return RenderResponse::Nothing;
                };
                match mouse {
                    Mouse::LeftClick(line, _) => match self.item_index(slot_id, *line) {
                        Some(index) => {
                            self.choose(slot_id, index);
                            RenderResponse::Nothing
                        },
                        None => RenderResponse::Nothing,
                    },
                    Mouse::Hover(line, _) => match self.item_index(slot_id, *line) {
                        Some(index) => self.select(slot_id, index),
                        None => RenderResponse::Nothing,
                    },
                    _ => RenderResponse::Nothing,
                }
            },
            _ => RenderResponse::Nothing,
        }
    }

    fn select(&mut self, slot_id: SlotId, index: usize) -> RenderResponse {
        let count = match self.slots.get(&slot_id) {
            Some(slot) => self.items_of(slot).len(),
            None => return RenderResponse::Nothing,
        };
        match self.slots.get_mut(&slot_id) {
            Some(slot) if index < count && slot.selected != index => {
                slot.selected = index;
                RenderResponse::Slots(vec![slot_id])
            },
            _ => RenderResponse::Nothing,
        }
    }

    pub fn render(&self, _rows: usize, cols: usize, slot_id: SlotId, meters: &SystemMeters) {
        let Some(slot) = self.slots.get(&slot_id) else {
            return;
        };
        let tab = self.tab_of(slot);
        if matches!(slot.of, MenuOf::Tab(_)) && tab.is_none() {
            return;
        }
        let info_lines = slot.of.info_lines(meters);
        let pad = |text: &str| format!(" {:<width$}", text, width = cols.saturating_sub(1));
        for (line, info) in info_lines.iter().enumerate() {
            print_text_with_coordinates(Text::from(pad(info)).dim_all(), 0, line, Some(cols), None);
        }
        for (index, item) in self.items_of(slot).iter().enumerate() {
            let (label, key) = item_text(
                *item,
                tab.map(|(tab, _)| tab),
                slot.locked,
                slot.lock_key.as_deref(),
            );
            let mut text = match key {
                // the key at the right end, dimmed
                Some(key) => {
                    let label_width = cols.saturating_sub(key.chars().count() + 2);
                    let line = format!(" {:<width$}{} ", label, key, width = label_width);
                    let key_start = line.len() - key.len() - 1;
                    Text::from(line).dim_range(key_start..key_start + key.len())
                },
                None => Text::from(pad(label)),
            };
            if item.is_destructive() {
                text = text.error_color_all();
            }
            if index == slot.selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, info_lines.len() + index, Some(cols), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(position: usize) -> TabInfo {
        TabInfo {
            position,
            tab_id: position + 10,
            ..Default::default()
        }
    }

    #[test]
    fn the_menu_only_offers_what_can_be_done_to_the_tab() {
        use MenuItem::*;
        assert_eq!(
            MenuItem::for_tab(&tab(0), 1),
            vec![Rename, ToggleSync, NewTab, Close]
        );
        assert_eq!(
            MenuItem::for_tab(&tab(0), 3),
            vec![Rename, MoveRight, ToggleSync, NewTab, Close, CloseOthers]
        );
        assert_eq!(
            MenuItem::for_tab(&tab(2), 3),
            vec![Rename, MoveLeft, ToggleSync, NewTab, Close, CloseOthers]
        );
        let mut synced = tab(1);
        synced.is_sync_panes_active = true;
        assert_eq!(ToggleSync.label(Some(&synced), false), "Stop syncing panes");
        assert_eq!(ToggleLock.label(None, true), "Unlock");
    }

    #[test]
    fn each_menu_is_found_again_from_its_configuration() {
        for of in MenuOf::NOT_TABS.into_iter().chain([MenuOf::Tab(3)]) {
            let mut config = BTreeMap::new();
            match of {
                MenuOf::Tab(tab_id) => config.insert(CONFIG_TAB_ID.to_owned(), tab_id.to_string()),
                _ => config.insert(CONFIG_MENU.to_owned(), of.name().to_owned()),
            };
            assert_eq!(MenuOf::from_config(&config), Some(of));
        }
        assert_eq!(MenuOf::from_config(&BTreeMap::new()), None);
    }
}
