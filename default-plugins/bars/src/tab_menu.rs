//! The menu that right clicking a tab in the tab bar opens below it: a floating pane of this
//! plugin (a slot with the `tab-menu` role) with what can be done to that tab.

use std::collections::BTreeMap;
use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;

const CONFIG_ROLE: &str = "role";
pub const ROLE: &str = "tab-menu";
const CONFIG_TAB_ID: &str = "tab_id";
const CONFIG_CLIENT_ID: &str = "client_id";
// makes every menu a new slot rather than the one opened before (the server sends the launch
// message to an existing slot with the same configuration)
const CONFIG_LAUNCH: &str = "launch";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuItem {
    Rename,
    MoveLeft,
    MoveRight,
    ToggleSync,
    NewTab,
    Close,
    CloseOthers,
}

impl TabMenuItem {
    /// What the menu of `tab` offers, out of `tab_count` tabs.
    pub fn for_tab(tab: &TabInfo, tab_count: usize) -> Vec<TabMenuItem> {
        let mut items = vec![TabMenuItem::Rename];
        if tab.position > 0 {
            items.push(TabMenuItem::MoveLeft);
        }
        if tab.position + 1 < tab_count {
            items.push(TabMenuItem::MoveRight);
        }
        items.extend([
            TabMenuItem::ToggleSync,
            TabMenuItem::NewTab,
            TabMenuItem::Close,
        ]);
        if tab_count > 1 {
            items.push(TabMenuItem::CloseOthers);
        }
        items
    }
    pub fn label(&self, tab: &TabInfo) -> &'static str {
        match self {
            TabMenuItem::Rename => "Rename",
            TabMenuItem::MoveLeft => "Move left",
            TabMenuItem::MoveRight => "Move right",
            TabMenuItem::ToggleSync if tab.is_sync_panes_active => "Stop syncing panes",
            TabMenuItem::ToggleSync => "Sync panes",
            TabMenuItem::NewTab => "New tab",
            TabMenuItem::Close => "Close",
            TabMenuItem::CloseOthers => "Close other tabs",
        }
    }
    /// Does it to `tab`, for the client the menu is open for (`tabs` are all of its tabs).
    fn run(&self, tab: &TabInfo, tabs: &[TabInfo]) {
        let focus_tab = || switch_tab_to(tab.position as u32 + 1);
        match self {
            TabMenuItem::Rename => {
                focus_tab();
                switch_to_input_mode(&InputMode::RenameTab);
                // what the default "r" in tab mode does: start from an empty name
                run_action(Action::TabNameInput { input: vec![0] }, BTreeMap::new());
            },
            // the tab to move or sync has to be the active one (the actions that take a tab id
            // are not available to plugins)
            TabMenuItem::MoveLeft | TabMenuItem::MoveRight => {
                focus_tab();
                let direction = if *self == TabMenuItem::MoveLeft {
                    Direction::Left
                } else {
                    Direction::Right
                };
                run_action(Action::MoveTab { direction }, BTreeMap::new());
            },
            TabMenuItem::ToggleSync => {
                focus_tab();
                toggle_active_tab_sync();
            },
            TabMenuItem::NewTab => {
                new_tab::<&str>(None, None);
            },
            TabMenuItem::Close => close_tab_with_id(tab.tab_id as u64),
            TabMenuItem::CloseOthers => {
                for other in tabs.iter().filter(|t| t.tab_id != tab.tab_id) {
                    close_tab_with_id(other.tab_id as u64);
                }
            },
        }
    }
}

/// Asks for the menu of `tab`, from a right click on it in the tab bar.
#[derive(Debug, Clone)]
pub struct TabMenuRequest {
    pub tab: TabInfo,
    pub tabs: Vec<TabInfo>,
    pub client_id: ClientId,
    /// The column of the tab bar the tab starts at (the menu opens below it).
    pub column: usize,
}

#[derive(Debug)]
struct MenuSlot {
    tab_id: usize,
    client_id: Option<ClientId>,
    selected: usize,
    // it closes when it loses focus, once it had it
    was_focused: bool,
    // ...and when the client switches to another tab
    active_tab_id: Option<usize>,
    // ...and when the floating panes are hidden, once they were shown: a click outside it, on a
    // tiled pane, hides them (the menu stays the focused floating pane then)
    saw_floating_panes: bool,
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
        let Some(tab_id) = config.get(CONFIG_TAB_ID).and_then(|id| id.parse().ok()) else {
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
                tab_id,
                client_id,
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
    pub fn open(&mut self, request: TabMenuRequest) {
        self.close_all();
        let items = TabMenuItem::for_tab(&request.tab, request.tabs.len());
        let title = format!("Tab {}", request.tab.position + 1);
        let width = items
            .iter()
            .map(|item| item.label(&request.tab).chars().count())
            .max()
            .unwrap_or(0)
            // the frame and a space on either side
            + 4;
        // wide enough for the frame to fit the close button beside the title: the corners, the
        // title with a space on either side, a separator and " [x] "
        let width = width.max(title.chars().count() + 10);
        let height = items.len() + 2;
        // within the screen, when the tab is near its right edge
        let display_columns = request.tab.display_area_columns;
        let x = if display_columns > 0 {
            request.column.min(display_columns.saturating_sub(width))
        } else {
            request.column
        };
        self.tabs.insert(request.client_id, request.tabs.clone());
        self.launches += 1;
        let mut config = BTreeMap::new();
        config.insert(CONFIG_ROLE.to_owned(), ROLE.to_owned());
        config.insert(CONFIG_TAB_ID.to_owned(), request.tab.tab_id.to_string());
        config.insert(CONFIG_CLIENT_ID.to_owned(), request.client_id.to_string());
        config.insert(CONFIG_LAUNCH.to_owned(), self.launches.to_string());
        // right below the tab bar (floating panes are placed relative to the area under it)
        let coordinates = FloatingPaneCoordinates::new(
            Some(x.to_string()),
            Some("0".to_owned()),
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

    /// The tab a menu is for, and all the tabs of its client.
    fn tab_of(&self, slot: &MenuSlot) -> Option<(&TabInfo, &[TabInfo])> {
        let tabs = slot
            .client_id
            .and_then(|client_id| self.tabs.get(&client_id))
            .or_else(|| self.tabs.values().next())?;
        let tab = tabs.iter().find(|t| t.tab_id == slot.tab_id)?;
        Some((tab, tabs))
    }

    fn items_of(&self, slot: &MenuSlot) -> Vec<TabMenuItem> {
        self.tab_of(slot)
            .map(|(tab, tabs)| TabMenuItem::for_tab(tab, tabs.len()))
            .unwrap_or_default()
    }

    fn choose(&mut self, slot_id: SlotId, index: usize) {
        if let Some(slot) = self.slots.get(&slot_id) {
            let item = self.items_of(slot).get(index).copied();
            if let (Some(item), Some((tab, tabs))) = (item, self.tab_of(slot)) {
                item.run(tab, tabs);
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
                    let tab_is_gone = !tabs.iter().any(|t| t.tab_id == slot.tab_id);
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
                    Mouse::LeftClick(line, _) if *line >= 0 => {
                        self.choose(slot_id, *line as usize);
                        RenderResponse::Nothing
                    },
                    Mouse::Hover(line, _) if *line >= 0 => self.select(slot_id, *line as usize),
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

    pub fn render(&self, _rows: usize, cols: usize, slot_id: SlotId) {
        let Some(slot) = self.slots.get(&slot_id) else {
            return;
        };
        let Some((tab, tabs)) = self.tab_of(slot) else {
            return;
        };
        for (index, item) in TabMenuItem::for_tab(tab, tabs.len()).iter().enumerate() {
            let label = format!(
                " {:<width$}",
                item.label(tab),
                width = cols.saturating_sub(1)
            );
            let mut text = Text::from(label);
            if matches!(item, TabMenuItem::Close | TabMenuItem::CloseOthers) {
                text = text.error_color_all();
            }
            if index == slot.selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, index, Some(cols), None);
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
        use TabMenuItem::*;
        assert_eq!(
            TabMenuItem::for_tab(&tab(0), 1),
            vec![Rename, ToggleSync, NewTab, Close]
        );
        assert_eq!(
            TabMenuItem::for_tab(&tab(0), 3),
            vec![Rename, MoveRight, ToggleSync, NewTab, Close, CloseOthers]
        );
        assert_eq!(
            TabMenuItem::for_tab(&tab(2), 3),
            vec![Rename, MoveLeft, ToggleSync, NewTab, Close, CloseOthers]
        );
        let mut synced = tab(1);
        synced.is_sync_panes_active = true;
        assert_eq!(ToggleSync.label(&synced), "Stop syncing panes");
    }
}
