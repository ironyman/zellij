//! The menus that right clicking opens: that of a tab in the tab bar (below it), of the new tab
//! button, and of the system meters (next to the bar they are in). Each is a
//! floating pane of this plugin (a slot with the `tab-menu` role). The menu of the AI usage
//! meters also lists the AI tasks open in this session (which the command palette keeps track
//! of), and can be pinned to stay open with the pin checkbox of its frame (the others cannot).

use std::collections::BTreeMap;
use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;

use crate::meters::{
    message_palette, message_palette_with_payload, MeterMenu, MetersRanges, SystemMeters,
    AI_TASKS_MESSAGE, BRIDGE_STATUS_MESSAGE, LAZYGIT_MESSAGE, NVIM_MESSAGE, START_BRIDGE_MESSAGE,
    STOP_BRIDGE_MESSAGE, TASK_MANAGER_MESSAGE, YAZI_MESSAGE,
};

const CONFIG_ROLE: &str = "role";
pub const ROLE: &str = "tab-menu";
const CONFIG_TAB_ID: &str = "tab_id";
// set instead of the tab id for the other menus (see `MenuOf::name`)
const CONFIG_MENU: &str = "menu";
// for the menu of the new tab button: whether the client is locked, and the key that (un)locks
const CONFIG_LOCKED: &str = "locked";
const CONFIG_LOCK_KEY: &str = "lock_key";
const CONFIG_CLIENT_ID: &str = "client_id";
// what the server reads to hide the pin checkbox from the frame of the menus that cannot be pinned
const CONFIG_PINNABLE: &str = "pinnable";
// what the server reads to make a menu sticky: shown in every tab, following the client as it
// switches tabs (once pinned, the menu stays open as it does)
const CONFIG_STICKY: &str = "sticky";
// makes every menu a new slot rather than the one opened before (the server sends the launch
// message to an existing slot with the same configuration)
const CONFIG_LAUNCH: &str = "launch";
// where the menu was asked to open (see `MenuRequest`) and its size, to place it again when its
// size changes
const CONFIG_COLUMN: &str = "column";
const CONFIG_END: &str = "end";
const CONFIG_AT_TOP: &str = "at_top";
const CONFIG_WIDTH: &str = "width";
const CONFIG_HEIGHT: &str = "height";
// a floating pane placed further down than there is room for goes to the bottom of the screen
const BOTTOM_ROW: &str = "65535";
// the messages to the command palette that ask for the AI tasks open in this session (with the id
// of this plugin, or without one to stop) and that send them (see `TabMenu::set_ai_tasks`)
const AI_TASK_MENU_MESSAGE: &str = "ai_task_menu";
pub const AI_TASK_MENU_ITEMS_MESSAGE: &str = "ai_task_menu_items";
// the longest an AI task's label is shown
const MAX_AI_TASK_LABEL: usize = 40;

/// An AI task open in this session, as the command palette sent it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AiTask {
    pane: u32,
    badge: String,
    label: String,
}

impl AiTask {
    /// Reads what the palette sent: a line each, with the pane, the badge and the label separated
    /// by tabs.
    fn parse_all(payload: &str) -> Vec<AiTask> {
        payload
            .lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, '\t');
                let pane = parts.next()?.parse().ok()?;
                let badge = parts.next()?.to_owned();
                let label = parts.next()?;
                let label = if label.chars().count() > MAX_AI_TASK_LABEL {
                    let shown: String = label.chars().take(MAX_AI_TASK_LABEL - 1).collect();
                    format!("{}…", shown)
                } else {
                    label.to_owned()
                };
                Some(AiTask { pane, badge, label })
            })
            .collect()
    }
}

/// A line of a menu: one that only shows something, or an item.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    Info(String),
    Item(MenuItem),
}

/// What a menu is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuOf {
    // the id of the tab
    Tab(usize),
    NewTabButton,
    Meter(MeterMenu),
}

impl MenuOf {
    const NOT_TABS: [MenuOf; 7] = [
        MenuOf::NewTabButton,
        MenuOf::Meter(MeterMenu::ALL[0]),
        MenuOf::Meter(MeterMenu::ALL[1]),
        MenuOf::Meter(MeterMenu::ALL[2]),
        MenuOf::Meter(MeterMenu::ALL[3]),
        MenuOf::Meter(MeterMenu::ALL[4]),
        MenuOf::Meter(MeterMenu::ALL[5]),
    ];
    /// What the `menu` configuration says, for the menus that are not of a tab.
    fn name(self) -> &'static str {
        match self {
            MenuOf::Tab(_) => "tab",
            MenuOf::NewTabButton => "new_tab",
            MenuOf::Meter(MeterMenu::AiUsage) => "ai_usage",
            MenuOf::Meter(MeterMenu::Git) => "git",
            MenuOf::Meter(MeterMenu::Cpu) => "cpu",
            MenuOf::Meter(MeterMenu::Ram) => "ram",
            MenuOf::Meter(MeterMenu::Disk) => "disk",
            MenuOf::Meter(MeterMenu::Net) => "net",
        }
    }
    fn from_config(config: &BTreeMap<String, String>) -> Option<MenuOf> {
        if let Some(tab_id) = config.get(CONFIG_TAB_ID).and_then(|id| id.parse().ok()) {
            return Some(MenuOf::Tab(tab_id));
        }
        let name = config.get(CONFIG_MENU)?;
        MenuOf::NOT_TABS.into_iter().find(|of| of.name() == name)
    }
    /// Whether it can be pinned to stay open (with the pin checkbox of its frame).
    fn is_pinnable(self) -> bool {
        self == MenuOf::Meter(MeterMenu::AiUsage)
    }
    /// What its title says - for a tab's menu, of `tab`.
    fn title(self, tab: Option<&TabInfo>) -> String {
        match self {
            MenuOf::Tab(_) => format!("Tab {}", tab.map_or(0, |tab| tab.position) + 1),
            MenuOf::NewTabButton => "Session".to_owned(),
            MenuOf::Meter(MeterMenu::AiUsage) => "AI".to_owned(),
            MenuOf::Meter(MeterMenu::Git) => "Git".to_owned(),
            MenuOf::Meter(MeterMenu::Cpu) => "CPU".to_owned(),
            MenuOf::Meter(MeterMenu::Ram) => "Memory".to_owned(),
            MenuOf::Meter(MeterMenu::Disk) => "Disk".to_owned(),
            MenuOf::Meter(MeterMenu::Net) => "Network".to_owned(),
        }
    }
    /// What the menu offers - for a tab's menu, `tab` out of `tabs`, and for that of the Claude
    /// usage meters, going to each of the `ai_task_count` AI tasks open in this session. A meter's
    /// menu starts with what clicking the meter does.
    fn items(self, tab: Option<(&TabInfo, &[TabInfo])>, ai_task_count: usize) -> Vec<MenuItem> {
        match self {
            MenuOf::Tab(_) => tab
                .map(|(tab, tabs)| MenuItem::for_tab(tab, tabs.len()))
                .unwrap_or_default(),
            MenuOf::NewTabButton => MenuItem::NEW_TAB_BUTTON.to_vec(),
            MenuOf::Meter(MeterMenu::AiUsage) => {
                let mut items = vec![MenuItem::ShowAiTasks, MenuItem::ShowClaudeUsage];
                items.extend((0..ai_task_count).map(MenuItem::GoToAiTask));
                items
            },
            MenuOf::Meter(MeterMenu::Git) => {
                vec![MenuItem::OpenLazygit, MenuItem::ShowGitProjects]
            },
            MenuOf::Meter(MeterMenu::Disk) => vec![MenuItem::OpenYazi, MenuItem::OpenNvim],
            MenuOf::Meter(MeterMenu::Net) => vec![
                MenuItem::ShowBridgeStatus,
                MenuItem::StartBridge,
                MenuItem::StopBridge,
            ],
            MenuOf::Meter(MeterMenu::Cpu | MeterMenu::Ram) => vec![MenuItem::OpenTaskManager],
        }
    }
    /// The lines of the menu: its items, and the lines that only show something among them.
    fn lines(
        self,
        tab: Option<(&TabInfo, &[TabInfo])>,
        meters: &SystemMeters,
        ai_task_count: usize,
    ) -> Vec<Line> {
        let mut lines = vec![];
        if self == MenuOf::Meter(MeterMenu::AiUsage) {
            let weekly = match meters.claude_weekly_percent() {
                Some(percent) => format!("{}%", percent.floor()),
                None => "-".to_owned(),
            };
            lines.push(Line::Info(format!("Weekly usage: {}", weekly)));
        }
        for item in self.items(tab, ai_task_count) {
            if item == MenuItem::GoToAiTask(0) {
                lines.push(Line::Info("AI tasks in this session".to_owned()));
            }
            lines.push(Line::Item(item));
        }
        if self == MenuOf::Meter(MeterMenu::AiUsage) && ai_task_count == 0 {
            lines.push(Line::Info("No AI tasks open in this session".to_owned()));
        }
        lines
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
    ShowAiTasks,
    ShowClaudeUsage,
    // the AI task open in this session at this index (see `TabMenu::ai_tasks`)
    GoToAiTask(usize),
    OpenLazygit,
    ShowGitProjects,
    OpenYazi,
    OpenNvim,
    OpenTaskManager,
    ShowBridgeStatus,
    StartBridge,
    StopBridge,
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
    /// What it says - in the menu of `tab`, if it is a tab's, of a client that is `locked` or not
    /// (an AI task says what the task is, see `item_text`).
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
            MenuItem::ShowAiTasks => "Show AI tasks",
            MenuItem::ShowClaudeUsage => "Show Claude usage",
            MenuItem::GoToAiTask(_) => "AI task",
            MenuItem::OpenLazygit => "Open lazygit",
            MenuItem::ShowGitProjects => "Show git projects",
            MenuItem::OpenYazi => "Open yazi",
            MenuItem::OpenNvim => "Open nvim",
            MenuItem::OpenTaskManager => "Open task manager",
            MenuItem::ShowBridgeStatus => "Bridge status",
            MenuItem::StartBridge => "Start bridge",
            MenuItem::StopBridge => "Stop bridge",
        }
    }
    /// Whether it closes something (it is shown in red).
    fn is_destructive(&self) -> bool {
        matches!(
            self,
            MenuItem::Close | MenuItem::CloseOthers | MenuItem::Quit
        )
    }
    /// The message to the command palette that does it, for the items the palette does.
    fn palette_message(&self) -> Option<&'static str> {
        match self {
            MenuItem::ShowPalette => Some("open"),
            MenuItem::ShowPanes => Some("show_panes"),
            MenuItem::ShowSessions => Some("show_sessions"),
            MenuItem::ToggleBottomBar => Some("toggle_bottom_bar"),
            MenuItem::ToggleCompactTabs => Some("toggle_compact_tabs"),
            MenuItem::ShowAiTasks => Some(AI_TASKS_MESSAGE),
            MenuItem::ShowClaudeUsage => Some("show_claude_usage"),
            MenuItem::OpenLazygit => Some(LAZYGIT_MESSAGE),
            MenuItem::OpenYazi => Some(YAZI_MESSAGE),
            MenuItem::OpenNvim => Some(NVIM_MESSAGE),
            MenuItem::OpenTaskManager => Some(TASK_MANAGER_MESSAGE),
            MenuItem::ShowBridgeStatus => Some(BRIDGE_STATUS_MESSAGE),
            MenuItem::StartBridge => Some(START_BRIDGE_MESSAGE),
            MenuItem::StopBridge => Some(STOP_BRIDGE_MESSAGE),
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
    // tiled pane, hides them (the menu stays the focused floating pane then) - unless it is
    // pinned, when it stays open until closed (as the server says the pane is: the pin checkbox
    // of its frame pins it)
    saw_floating_panes: bool,
    pinned: bool,
    // where it was asked to open (see `MenuRequest`), and its size
    column: usize,
    end: Option<usize>,
    at_top: bool,
    size: (usize, usize),
}

/// An item as the menu shows it: its label, and what is shown at its right end, if anything (the
/// key that does the same, or how an AI task is going).
fn item_text<'a>(
    item: MenuItem,
    tab: Option<&TabInfo>,
    locked: bool,
    lock_key: Option<&'a str>,
    ai_tasks: &'a [AiTask],
) -> (String, Option<&'a str>) {
    match item {
        MenuItem::GoToAiTask(index) => match ai_tasks.get(index) {
            Some(task) => (
                task.label.clone(),
                Some(task.badge.as_str()).filter(|badge| !badge.is_empty()),
            ),
            None => (String::new(), None),
        },
        MenuItem::ToggleLock => (item.label(tab, locked).to_owned(), lock_key),
        _ => (item.label(tab, locked).to_owned(), None),
    }
}

/// `text`, cut short with "…" to at most `width` columns.
fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(width.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

/// How big a menu titled `title` with `lines` is, where `text` is how it shows an item.
fn menu_size<'a>(
    lines: &[Line],
    title: &str,
    text: impl Fn(MenuItem) -> (String, Option<&'a str>),
) -> (usize, usize) {
    let width = lines
        .iter()
        .map(|line| match line {
            Line::Info(info) => info.chars().count(),
            Line::Item(item) => {
                let (label, key) = text(*item);
                // (the key goes at the right end, at least two columns away)
                label.chars().count() + key.map_or(0, |key| key.chars().count() + 2)
            },
        })
        .max()
        .unwrap_or(0)
        // the frame and a space on either side
        + 4;
    // wide enough for the frame to fit the close button beside the title: the corners, the
    // title with a space on either side, a separator and " [x] "
    let width = width.max(title.chars().count() + 10);
    (width, lines.len() + 2)
}

/// Where a menu of `size` goes, asked to open at `column` and not to go past `end`, below a bar
/// at the top of the screen or above one at the bottom - and whether it is `pinned`, if that is
/// to change (it is left as it is when the menu is resized).
fn menu_coordinates(
    column: usize,
    end: Option<usize>,
    at_top: bool,
    (width, height): (usize, usize),
    pinned: Option<bool>,
) -> FloatingPaneCoordinates {
    let x = match end {
        Some(end) => column.min(end.saturating_sub(width)),
        None => column,
    };
    // right below a bar at the top (floating panes are placed relative to the area under it), or
    // right above one at the bottom
    let y = if at_top { "0" } else { BOTTOM_ROW };
    FloatingPaneCoordinates::new(
        Some(x.to_string()),
        Some(y.to_owned()),
        Some(width.to_string()),
        Some(height.to_string()),
        pinned,
        Some(false),
    )
    .unwrap_or_default()
}

#[derive(Debug, Default)]
pub struct TabMenu {
    slots: BTreeMap<SlotId, MenuSlot>,
    tabs: BTreeMap<ClientId, Vec<TabInfo>>,
    launches: u64,
    // the AI tasks open in this session, the most recently active first, as last sent by the
    // command palette (which sends them while a menu of the AI usage meters is open)
    ai_tasks: Vec<AiTask>,
}

impl TabMenu {
    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }

    pub fn slot_added(&mut self, slot: &Slot, meters: &SystemMeters) {
        let config = &slot.configuration;
        let Some(of) = MenuOf::from_config(config) else {
            return;
        };
        let client_id = config.get(CONFIG_CLIENT_ID).and_then(|id| id.parse().ok());
        let active_tab_id = client_id
            .and_then(|client_id| self.tabs.get(&client_id))
            .and_then(|tabs| tabs.iter().find(|t| t.active))
            .map(|t| t.tab_id);
        let number = |key: &str| config.get(key).and_then(|n| n.parse().ok());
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
                pinned: false,
                column: number(CONFIG_COLUMN).unwrap_or(0),
                end: number(CONFIG_END),
                at_top: config.get(CONFIG_AT_TOP).map(|t| t.as_str()) != Some("false"),
                size: (
                    number(CONFIG_WIDTH).unwrap_or(0),
                    number(CONFIG_HEIGHT).unwrap_or(0),
                ),
            },
        );
        // (eg. the AI tasks came while it opened)
        self.fit(slot.id, meters);
        subscribe(&[
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::Mouse,
            EventType::Key,
        ]);
    }

    pub fn slot_removed(&mut self, slot_id: SlotId) {
        let was_listing_ai_tasks = self.lists_ai_tasks();
        self.slots.remove(&slot_id);
        if was_listing_ai_tasks && !self.lists_ai_tasks() {
            // (the palette stops sending them)
            message_palette_with_payload(AI_TASK_MENU_MESSAGE, None);
        }
    }

    /// Whether a menu of the AI usage meters (which lists the AI tasks) is open.
    fn lists_ai_tasks(&self) -> bool {
        self.slots
            .values()
            .any(|slot| slot.of == MenuOf::Meter(MeterMenu::AiUsage))
    }

    /// Takes the AI tasks open in this session that the command palette sent (see
    /// `AI_TASK_MENU_MESSAGE`), and fits the menus that list them to them.
    pub fn set_ai_tasks(&mut self, payload: &str, meters: &SystemMeters) -> RenderResponse {
        let ai_tasks = AiTask::parse_all(payload);
        if ai_tasks == self.ai_tasks {
            return RenderResponse::Nothing;
        }
        self.ai_tasks = ai_tasks;
        let slot_ids: Vec<SlotId> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.of == MenuOf::Meter(MeterMenu::AiUsage))
            .map(|(slot_id, _)| *slot_id)
            .collect();
        for slot_id in &slot_ids {
            self.fit(*slot_id, meters);
        }
        RenderResponse::Slots(slot_ids)
    }

    /// Resizes a menu to what it shows, if that changed (and keeps its selection on an item).
    fn fit(&mut self, slot_id: SlotId, meters: &SystemMeters) {
        let Some(slot) = self.slots.get(&slot_id) else {
            return;
        };
        let tab = self.tab_of(slot);
        let lines = self.lines_of(slot, meters);
        let size = menu_size(&lines, &slot.of.title(tab.map(|(tab, _)| tab)), |item| {
            self.item_text(slot, item)
        });
        let item_count = lines
            .iter()
            .filter(|line| matches!(line, Line::Item(_)))
            .count();
        if size != slot.size {
            let coordinates = menu_coordinates(slot.column, slot.end, slot.at_top, size, None);
            change_floating_panes_coordinates(vec![(PaneId::Plugin(slot_id), coordinates)]);
        }
        if let Some(slot) = self.slots.get_mut(&slot_id) {
            slot.size = size;
            slot.selected = slot.selected.min(item_count.saturating_sub(1));
        }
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
        let (of, tab, locked, lock_key) = match &request.of {
            RequestOf::Tab { tab, tabs } => (
                MenuOf::Tab(tab.tab_id),
                Some((tab, tabs.as_slice())),
                false,
                None,
            ),
            RequestOf::NewTabButton { locked, lock_key } => {
                (MenuOf::NewTabButton, None, *locked, lock_key.as_deref())
            },
            RequestOf::Meter(menu) => (MenuOf::Meter(*menu), None, false, None),
        };
        // a pinned menu stays open: it is shown again rather than opened twice
        if let Some((slot_id, _)) = self.slots.iter().find(|(_, slot)| slot.of == of) {
            let should_float_if_hidden = true;
            let should_be_in_place_if_hidden = false;
            focus_pane_with_id(
                PaneId::Plugin(*slot_id),
                should_float_if_hidden,
                should_be_in_place_if_hidden,
            );
            return;
        }
        if of == MenuOf::Meter(MeterMenu::AiUsage) {
            // (the palette sends them now, and whenever they change while the menu is open)
            let plugin_id = get_plugin_ids().plugin_id;
            message_palette_with_payload(AI_TASK_MENU_MESSAGE, Some(plugin_id.to_string()));
        }
        let title = of.title(tab.map(|(tab, _)| tab));
        let ai_tasks = self.ai_tasks.as_slice();
        let lines = of.lines(tab, meters, ai_tasks.len());
        let size = menu_size(&lines, &title, |item| {
            item_text(
                item,
                tab.map(|(tab, _)| tab),
                locked,
                lock_key,
                ai_tasks,
            )
        });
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
        if !of.is_pinnable() {
            config.insert(CONFIG_PINNABLE.to_owned(), "false".to_owned());
        }
        if of == MenuOf::Meter(MeterMenu::AiUsage) {
            config.insert(CONFIG_STICKY.to_owned(), "true".to_owned());
        }
        config.insert(CONFIG_CLIENT_ID.to_owned(), client_id.to_string());
        config.insert(CONFIG_LAUNCH.to_owned(), self.launches.to_string());
        config.insert(CONFIG_COLUMN.to_owned(), request.column.to_string());
        if let Some(end) = request.end {
            config.insert(CONFIG_END.to_owned(), end.to_string());
        }
        config.insert(CONFIG_AT_TOP.to_owned(), request.at_top.to_string());
        config.insert(CONFIG_WIDTH.to_owned(), size.0.to_string());
        config.insert(CONFIG_HEIGHT.to_owned(), size.1.to_string());
        // (it opens unpinned: the pin checkbox of its frame pins it, see `MenuSlot::pinned`)
        let coordinates =
            menu_coordinates(request.column, request.end, request.at_top, size, Some(false));
        let message = MessageToPlugin::new("open_tab_menu")
            .with_plugin_url("zellij:OWN_URL")
            .with_plugin_config(config)
            .with_floating_pane_coordinates(coordinates)
            .new_plugin_instance_should_float(true)
            .new_plugin_instance_should_be_focused()
            .new_plugin_instance_should_have_pane_title(title);
        pipe_message_to_plugin(message);
    }

    /// Closes the menus, but for those that are pinned.
    pub fn close_all(&mut self) {
        let slot_ids: Vec<SlotId> = self
            .slots
            .iter()
            .filter(|(_, slot)| !slot.pinned)
            .map(|(slot_id, _)| *slot_id)
            .collect();
        for slot_id in slot_ids {
            self.close(slot_id);
        }
    }

    fn close(&mut self, slot_id: SlotId) {
        if self.slots.contains_key(&slot_id) {
            self.slot_removed(slot_id);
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
        slot.of.items(self.tab_of(slot), self.ai_tasks.len())
    }

    fn lines_of(&self, slot: &MenuSlot, meters: &SystemMeters) -> Vec<Line> {
        slot.of
            .lines(self.tab_of(slot), meters, self.ai_tasks.len())
    }

    fn item_text<'a>(&'a self, slot: &'a MenuSlot, item: MenuItem) -> (String, Option<&'a str>) {
        item_text(
            item,
            self.tab_of(slot).map(|(tab, _)| tab),
            slot.locked,
            slot.lock_key.as_deref(),
            &self.ai_tasks,
        )
    }

    /// The index of the item on `line` of a menu, if there is one.
    fn item_index(&self, slot_id: SlotId, line: isize, meters: &SystemMeters) -> Option<usize> {
        let slot = self.slots.get(&slot_id)?;
        let lines = self.lines_of(slot, meters);
        let line = usize::try_from(line).ok()?;
        if !matches!(lines.get(line), Some(Line::Item(_))) {
            return None;
        }
        Some(
            lines[..line]
                .iter()
                .filter(|line| matches!(line, Line::Item(_)))
                .count(),
        )
    }

    /// Does the item at `index` of a menu, which then closes - unless it is pinned.
    fn choose(&mut self, slot_id: SlotId, index: usize) -> RenderResponse {
        let Some(slot) = self.slots.get(&slot_id) else {
            return RenderResponse::Nothing;
        };
        let item = self.items_of(slot).get(index).copied();
        match item {
            Some(MenuItem::GoToAiTask(index)) => {
                if let Some(task) = self.ai_tasks.get(index) {
                    let should_float_if_hidden = false;
                    let should_be_in_place_if_hidden = false;
                    focus_pane_with_id(
                        PaneId::Terminal(task.pane),
                        should_float_if_hidden,
                        should_be_in_place_if_hidden,
                    );
                }
            },
            Some(item) => item.run(self.tab_of(slot), slot.locked),
            None => {},
        }
        if !slot.pinned {
            self.close(slot_id);
        }
        RenderResponse::Nothing
    }

    pub fn update(
        &mut self,
        event: &Event,
        context: EventContext,
        meters: &SystemMeters,
    ) -> RenderResponse {
        match event {
            Event::TabUpdate(tabs) => {
                let Some(client_id) = context.client_id else {
                    return RenderResponse::Nothing;
                };
                self.tabs.insert(client_id, tabs.clone());
                let active_tab = tabs.iter().find(|t| t.active);
                let active_tab_id = active_tab.map(|t| t.tab_id);
                let floating_panes_shown =
                    active_tab.map_or(false, |t| t.are_floating_panes_visible);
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
                    if tab_is_gone || (!slot.pinned && (switched_tab || floating_panes_hidden)) {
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
                    if let Some(pane) = pane {
                        slot.pinned = pane.is_pinned;
                    }
                    match pane {
                        Some(pane) if pane.is_focused => slot.was_focused = true,
                        Some(_) if slot.was_focused && !slot.pinned => to_close.push(*slot_id),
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
                    BareKey::Enter | BareKey::Char(' ') => self.choose(slot_id, selected),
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
                    Mouse::LeftClick(line, _) => match self.item_index(slot_id, *line, meters) {
                        Some(index) => self.choose(slot_id, index),
                        None => RenderResponse::Nothing,
                    },
                    Mouse::Hover(line, _) => match self.item_index(slot_id, *line, meters) {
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
        if matches!(slot.of, MenuOf::Tab(_)) && self.tab_of(slot).is_none() {
            return;
        }
        // (as in the command palette: a line too long for the menu is cut short with "…", and
        // what goes at the right end is only shown if it fits)
        let room = cols.saturating_sub(2);
        let pad = |text: &str| format!(" {:<room$} ", truncate(text, room));
        let mut index = 0;
        for (y, line) in self.lines_of(slot, meters).iter().enumerate() {
            let item = match line {
                Line::Info(info) => {
                    print_text_with_coordinates(
                        Text::from(pad(info)).dim_all(),
                        0,
                        y,
                        Some(cols),
                        None,
                    );
                    continue;
                },
                Line::Item(item) => *item,
            };
            let (label, key) = self.item_text(slot, item);
            let label_len = label.chars().count();
            let key = key.filter(|key| label_len + key.chars().count() + 2 <= room);
            let mut text = match key {
                // the key (or how the AI task is going) at the right end, dimmed
                Some(key) => {
                    let key_len = key.chars().count();
                    let label_width = room - key_len;
                    let line = format!(" {:<width$}{} ", label, key, width = label_width);
                    let key_start = line.chars().count() - key_len - 1;
                    Text::from(line).dim_range(key_start..key_start + key_len)
                },
                None => Text::from(pad(&label)),
            };
            if item.is_destructive() {
                text = text.error_color_all();
            }
            if index == slot.selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            index += 1;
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
        assert_eq!(
            ToggleSync.label(Some(&synced), false),
            "Stop syncing panes"
        );
        assert_eq!(ToggleLock.label(None, true), "Unlock");
    }

    #[test]
    fn the_ai_tasks_are_read_from_what_the_palette_sent() {
        let long = "x".repeat(MAX_AI_TASK_LABEL + 5);
        let payload = format!(
            "3	running Bash	Fix the build
7		{}
not a task",
            long
        );
        let tasks = AiTask::parse_all(&payload);
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks[0],
            AiTask {
                pane: 3,
                badge: "running Bash".to_owned(),
                label: "Fix the build".to_owned(),
            }
        );
        assert_eq!(tasks[1].pane, 7);
        assert_eq!(tasks[1].label.chars().count(), MAX_AI_TASK_LABEL);
        let (label, badge) = item_text(MenuItem::GoToAiTask(1), None, false, None, &tasks);
        assert_eq!((label, badge), (tasks[1].label.clone(), None));
    }

    #[test]
    fn the_ai_usage_menu_starts_with_what_clicking_does_and_lists_the_ai_tasks() {
        use MenuItem::*;
        let menu = MenuOf::Meter(MeterMenu::AiUsage);
        let meters = SystemMeters::default();
        assert_eq!(
            menu.items(None, 2),
            vec![ShowAiTasks, ShowClaudeUsage, GoToAiTask(0), GoToAiTask(1)]
        );
        let lines = menu.lines(None, &meters, 2);
        // the usage, two items, a heading and the tasks
        assert_eq!(lines.len(), 6);
        assert!(matches!(lines[0], Line::Info(_)));
        assert!(matches!(lines[3], Line::Info(_)));
        assert_eq!(lines[4], Line::Item(GoToAiTask(0)));
        // with no tasks, a line says so
        assert!(matches!(
            menu.lines(None, &meters, 0).last(),
            Some(Line::Info(_))
        ));
        assert_eq!(
            MenuOf::Meter(MeterMenu::Git).items(None, 2),
            vec![OpenLazygit, ShowGitProjects]
        );
        // the CPU and memory meters' menus only do what clicking them does, for now
        assert_eq!(
            MenuOf::Meter(MeterMenu::Disk).items(None, 2),
            vec![OpenYazi, OpenNvim]
        );
        assert_eq!(
            MenuOf::Meter(MeterMenu::Net).items(None, 2),
            vec![ShowBridgeStatus, StartBridge, StopBridge]
        );
        for meter in [MeterMenu::Cpu, MeterMenu::Ram] {
            assert_eq!(MenuOf::Meter(meter).items(None, 2), vec![OpenTaskManager]);
        }
        for meter in MeterMenu::ALL {
            let first = MenuOf::Meter(meter).items(None, 0)[0];
            assert_eq!(first.palette_message(), Some(meter.click_message()));
        }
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
