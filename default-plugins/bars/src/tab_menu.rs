//! The menus that right clicking the system meters opens (next to the bar they are in; a tab,
//! the new tab button and the rest of a bar open the context menu instead). Each is a floating
//! pane of this plugin (a slot with the `tab-menu` role). The menu of the AI usage meters also
//! chooses the AI agent whose usage they show. Every meter menu ends with a checkbox for each
//! meter, which shows or hides it (the `system_meters` option, saved in the configuration file).
//!
//! The menu of the AI usage meters can also open another: the AI agent panes of this session with
//! how each is going (see `agent_panes`), which can be pinned to stay open with the pin checkbox
//! of its frame (the others cannot).

use std::collections::BTreeMap;
use zellij_tile::prelude::*;

use crate::agent_panes::{self, AgentPanes, Row};

use crate::meters::{
    message_palette, message_palette_with_payload, system_meters_setting, MeterMenu, MetersRanges,
    SystemMeters, AGENTS_MESSAGE, AGENT_STATUS_MESSAGE, AI_TASKS_MESSAGE, BRIDGE_STATUS_MESSAGE,
    CPU_MESSAGE, FILES_MESSAGE, GIT_CHANGES_MESSAGE, GIT_REPOS_MESSAGE, LAZYGIT_MESSAGE,
    MEMORY_MESSAGE, NVIM_MESSAGE, START_BRIDGE_MESSAGE, STOP_BRIDGE_MESSAGE, TASK_MANAGER_MESSAGE,
    YAZI_MESSAGE,
};

const CONFIG_ROLE: &str = "role";
pub const ROLE: &str = "tab-menu";
const CONFIG_MENU: &str = "menu";
// which menu it is (see `MenuOf::name`)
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
// the message the command palette sends the AI tasks open in this session with (see
// `TabMenu::set_ai_tasks`)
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

/// What a menu is for: the meters it opened from (right clicking them), or the AI agent panes
/// of this session and how each is going (the "Agent panes" item of the AI menu opens it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOf {
    Meter(MeterMenu),
    AgentPanes,
}

impl MenuOf {
    /// What the `menu` configuration says.
    fn name(self) -> &'static str {
        match self {
            MenuOf::Meter(MeterMenu::AiUsage) => "ai_usage",
            MenuOf::Meter(MeterMenu::Git) => "git",
            MenuOf::Meter(MeterMenu::Cpu) => "cpu",
            MenuOf::Meter(MeterMenu::Ram) => "ram",
            MenuOf::Meter(MeterMenu::Disk) => "disk",
            MenuOf::Meter(MeterMenu::Net) => "net",
            MenuOf::AgentPanes => "agent_panes",
        }
    }
    fn from_config(config: &BTreeMap<String, String>) -> Option<MenuOf> {
        let name = config.get(CONFIG_MENU)?;
        MeterMenu::ALL
            .into_iter()
            .map(MenuOf::Meter)
            .chain([MenuOf::AgentPanes])
            .find(|of| of.name() == name)
    }
    /// Whether it can be pinned to stay open (with the pin checkbox of its frame) - and then
    /// follows the client to every tab.
    fn is_pinnable(self) -> bool {
        self == MenuOf::AgentPanes
    }
    /// What its title says.
    fn title(self) -> String {
        match self {
            MenuOf::Meter(MeterMenu::AiUsage) => "AI".to_owned(),
            MenuOf::Meter(MeterMenu::Git) => "Git".to_owned(),
            MenuOf::Meter(MeterMenu::Cpu) => "CPU".to_owned(),
            MenuOf::Meter(MeterMenu::Ram) => "Memory".to_owned(),
            MenuOf::Meter(MeterMenu::Disk) => "Disk".to_owned(),
            MenuOf::Meter(MeterMenu::Net) => "Network".to_owned(),
            MenuOf::AgentPanes => "AI agents".to_owned(),
        }
    }
    /// What the menu offers. It starts with what clicking the meter does. (The menu of the AI
    /// usage meters offers more, see `lines`.)
    fn items(self) -> Vec<MenuItem> {
        match self {
            MenuOf::Meter(MeterMenu::AiUsage) => vec![
                MenuItem::ShowAgentStatus,
                MenuItem::ShowAgentPanes,
                MenuItem::ShowAgents,
                MenuItem::ShowAiTasks,
                MenuItem::ShowClaudeUsage,
            ],
            MenuOf::Meter(MeterMenu::Git) => vec![
                MenuItem::ShowGitChanges,
                MenuItem::ShowGitRepos,
                MenuItem::OpenLazygit,
                MenuItem::ShowGitProjects,
            ],
            MenuOf::Meter(MeterMenu::Disk) => {
                vec![MenuItem::OpenFiles, MenuItem::OpenYazi, MenuItem::OpenNvim]
            },
            MenuOf::Meter(MeterMenu::Net) => vec![
                MenuItem::ShowBridgeStatus,
                MenuItem::StartBridge,
                MenuItem::StopBridge,
            ],
            MenuOf::Meter(MeterMenu::Cpu) => vec![
                MenuItem::ShowCpu,
                MenuItem::ShowMemory,
                MenuItem::OpenTaskManager,
            ],
            MenuOf::Meter(MeterMenu::Ram) => vec![
                MenuItem::ShowMemory,
                MenuItem::ShowCpu,
                MenuItem::OpenTaskManager,
            ],
            MenuOf::AgentPanes => vec![MenuItem::GroupByFolder, MenuItem::FullPath],
        }
    }
    /// The lines of the menu: its items, and the lines that only show something among them. The
    /// menu of the AI usage meters has the agents whose usage they can show too, and the AI agent
    /// panes are listed in a menu of their own.
    fn lines(self, data: &MenuData) -> Vec<Line> {
        let mut lines = match self {
            MenuOf::Meter(MeterMenu::AiUsage) => self.ai_lines(data),
            MenuOf::AgentPanes => return self.agent_lines(data),
            MenuOf::Meter(_) => self.items().into_iter().map(Line::Item).collect(),
        };
        // every menu ends with which meters are shown
        lines.push(Line::Info("Meters".to_owned()));
        lines.extend(
            SystemMeter::ALL
                .into_iter()
                .map(|meter| Line::Item(MenuItem::ToggleMeter(meter))),
        );
        lines
    }
    /// The lines of the menu of the AI usage meters, before the meters it shows (see `lines`).
    fn ai_lines(self, data: &MenuData) -> Vec<Line> {
        let meters = data.meters;
        let mut lines = vec![];
        // eg. "Claude usage: 5h 12% · week 37%" (a limit the agent's plan doesn't have is left out)
        let percent = |percent: Option<f32>| match percent {
            Some(percent) => format!("{}%", percent.floor()),
            None => "-".to_owned(),
        };
        let mut usage = vec![];
        if let Some(session) = meters.claude_session_percent() {
            usage.push(format!("5h {}", percent(Some(session))));
        }
        usage.push(format!("week {}", percent(meters.claude_weekly_percent())));
        lines.push(Line::Info(format!(
            "{} usage: {}",
            meters.ai_usage_agent().label(),
            usage.join(" · ")
        )));
        lines.extend(self.items().into_iter().map(Line::Item));
        lines.push(Line::Info("Usage of".to_owned()));
        for agent in AiAgent::ALL.into_iter().filter(|agent| agent.has_usage()) {
            lines.push(Line::Item(MenuItem::UsageOf(agent)));
        }
        lines
    }
    /// The lines of the menu of the AI agent panes: how they are listed, and each with how it is
    /// going.
    fn agent_lines(self, data: &MenuData) -> Vec<Line> {
        let meters = data.meters;
        let mut lines: Vec<Line> = self.items().into_iter().map(Line::Item).collect();
        let rows = data.agents.rows(
            meters.agent_panes_group_by_path(),
            meters.agent_panes_path(),
        );
        for row in rows {
            lines.push(match row {
                Row::Folder(folder) => Line::Info(folder),
                Row::Pane(index) => Line::Item(MenuItem::GoToAgentPane(index)),
            });
        }
        if data.agents.len() == 0 {
            lines.push(Line::Info(
                "No AI agents running in this session".to_owned(),
            ));
        }
        lines
    }
}

/// What the lines of a menu are made of besides the menu itself (see `MenuOf::lines`).
struct MenuData<'a> {
    meters: &'a SystemMeters,
    ai_tasks: &'a [AiTask],
    agents: &'a AgentPanes,
    now_ms: u64,
}

/// The items among `lines`.
fn items_in(lines: &[Line]) -> Vec<MenuItem> {
    lines
        .iter()
        .filter_map(|line| match line {
            Line::Item(item) => Some(*item),
            Line::Info(_) => None,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    ShowAgentStatus,
    // opens the menu of the AI agent panes (see `MenuOf::AgentPanes`)
    ShowAgentPanes,
    ShowAgents,
    ShowAiTasks,
    ShowClaudeUsage,
    // the AI task open in this session at this index (see `TabMenu::ai_tasks`)
    GoToAiTask(usize),
    // shows this agent's usage in the `ai` meters (the `ai_usage_agent` option)
    UsageOf(AiAgent),
    // toggle the `agent_panes_group_by_path` and `agent_panes_path` options
    GroupByFolder,
    FullPath,
    // the AI agent pane at this index of `AgentPanes::listed`
    GoToAgentPane(usize),
    // shows or hides this meter (in the `system_meters` option)
    ToggleMeter(SystemMeter),
    ShowGitChanges,
    ShowGitRepos,
    OpenLazygit,
    ShowGitProjects,
    OpenFiles,
    OpenYazi,
    OpenNvim,
    ShowCpu,
    ShowMemory,
    OpenTaskManager,
    ShowBridgeStatus,
    StartBridge,
    StopBridge,
}

impl MenuItem {
    /// What it says (an AI task says what the task is, see `item_text`).
    pub fn label(&self) -> &'static str {
        match self {
            MenuItem::ShowAgentStatus => "Show agent status",
            MenuItem::ShowAgentPanes => "Agent panes",
            MenuItem::ShowAgents => "Agent search",
            MenuItem::ShowAiTasks => "Show AI tasks",
            MenuItem::ShowClaudeUsage => "Show Claude usage",
            MenuItem::GoToAiTask(_) => "AI task",
            MenuItem::UsageOf(_) => "Usage of",
            MenuItem::GroupByFolder => "Group by folder",
            MenuItem::FullPath => "Full path",
            MenuItem::GoToAgentPane(_) => "AI agent pane",
            MenuItem::ToggleMeter(_) => "Show meter",
            MenuItem::ShowGitChanges => "Show git changes",
            MenuItem::ShowGitRepos => "Show git repos",
            MenuItem::OpenLazygit => "Open lazygit",
            MenuItem::ShowGitProjects => "Show git projects",
            MenuItem::OpenFiles => "Open files",
            MenuItem::OpenYazi => "Open yazi",
            MenuItem::OpenNvim => "Open nvim",
            MenuItem::ShowCpu => "Show CPU",
            MenuItem::ShowMemory => "Show memory",
            MenuItem::OpenTaskManager => "Open task manager",
            MenuItem::ShowBridgeStatus => "Bridge status",
            MenuItem::StartBridge => "Start bridge",
            MenuItem::StopBridge => "Stop bridge",
        }
    }
    /// The message to the command palette that does it, for the items the palette does.
    fn palette_message(&self) -> Option<&'static str> {
        match self {
            MenuItem::ShowAgentStatus => Some(AGENT_STATUS_MESSAGE),
            MenuItem::ShowAgents => Some(AGENTS_MESSAGE),
            MenuItem::ShowAiTasks => Some(AI_TASKS_MESSAGE),
            MenuItem::ShowClaudeUsage => Some("show_claude_usage"),
            MenuItem::ShowGitChanges => Some(GIT_CHANGES_MESSAGE),
            MenuItem::ShowGitRepos => Some(GIT_REPOS_MESSAGE),
            MenuItem::OpenLazygit => Some(LAZYGIT_MESSAGE),
            MenuItem::OpenFiles => Some(FILES_MESSAGE),
            MenuItem::ShowCpu => Some(CPU_MESSAGE),
            MenuItem::ShowMemory => Some(MEMORY_MESSAGE),
            MenuItem::OpenYazi => Some(YAZI_MESSAGE),
            MenuItem::OpenNvim => Some(NVIM_MESSAGE),
            MenuItem::OpenTaskManager => Some(TASK_MANAGER_MESSAGE),
            MenuItem::ShowBridgeStatus => Some(BRIDGE_STATUS_MESSAGE),
            MenuItem::StartBridge => Some(START_BRIDGE_MESSAGE),
            MenuItem::StopBridge => Some(STOP_BRIDGE_MESSAGE),
            MenuItem::ShowGitProjects => Some("show_git_projects"),
            MenuItem::ShowAgentPanes
            | MenuItem::GoToAiTask(_)
            | MenuItem::UsageOf(_)
            | MenuItem::GroupByFolder
            | MenuItem::FullPath
            | MenuItem::GoToAgentPane(_)
            | MenuItem::ToggleMeter(_) => None,
        }
    }
}

/// Asks for a menu, from a right click in a bar.
#[derive(Debug, Clone)]
pub struct MenuRequest {
    of: MenuOf,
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
    /// For a right click at `col` on a bar: the menu of the meters there, if they have one.
    pub fn for_meters(
        meters_ranges: &MetersRanges,
        col: usize,
        client_id: ClientId,
    ) -> Option<Self> {
        let (menu, column, meters_end) = meters_ranges.menu_at(col)?;
        Some(MenuRequest {
            of: MenuOf::Meter(menu),
            client_id,
            column,
            end: Some(meters_end),
            at_top: true,
        })
    }
}

#[derive(Debug)]
struct MenuSlot {
    of: MenuOf,
    client_id: Option<ClientId>,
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
/// key that does the same, how an AI task is going, or how long ago an agent finished).
fn item_text(item: MenuItem, data: &MenuData) -> (String, Option<String>) {
    let check = |on: bool| if on { "[x]" } else { "[ ]" };
    match item {
        // (of the agent whose usage the `ai` meters show)
        MenuItem::ShowClaudeUsage => (
            format!("Show {} usage", data.meters.ai_usage_agent().label()),
            None,
        ),
        MenuItem::GoToAiTask(index) => match data.ai_tasks.get(index) {
            Some(task) => (
                task.label.clone(),
                Some(task.badge.clone()).filter(|badge| !badge.is_empty()),
            ),
            None => (String::new(), None),
        },
        MenuItem::UsageOf(agent) => {
            let chosen = data.meters.ai_usage_agent() == agent;
            let mark = if chosen { "(•)" } else { "( )" };
            (format!("{} {}", mark, agent.label()), None)
        },
        MenuItem::GroupByFolder => (
            format!(
                "{} Group by folder",
                check(data.meters.agent_panes_group_by_path())
            ),
            None,
        ),
        MenuItem::FullPath => (
            format!(
                "{} Full path",
                check(data.meters.agent_panes_path() == AgentPanesPath::Full)
            ),
            None,
        ),
        MenuItem::ToggleMeter(meter) => (
            format!(
                "{} {}",
                check(data.meters.configured().contains(&meter)),
                meter_label(meter)
            ),
            None,
        ),
        MenuItem::GoToAgentPane(index) => {
            let grouped = data.meters.agent_panes_group_by_path();
            match data.agents.item_text(
                index,
                !grouped,
                data.meters.agent_panes_path(),
                data.now_ms,
            ) {
                Some((label, ago)) => (label, Some(ago)),
                None => (String::new(), None),
            }
        },
        _ => (item.label().to_owned(), None),
    }
}

/// What the meters section of the menus calls `meter`.
fn meter_label(meter: SystemMeter) -> &'static str {
    match meter {
        SystemMeter::Cpu => "CPU",
        SystemMeter::Ram => "Memory",
        SystemMeter::Disk => "Disk",
        SystemMeter::Net => "Network",
        SystemMeter::Git => "Git changes",
        SystemMeter::ClaudeSession => "AI usage (5h)",
        SystemMeter::ClaudeWeekly => "AI usage (week)",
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
fn menu_size(
    lines: &[Line],
    title: &str,
    text: impl Fn(MenuItem) -> (String, Option<String>),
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
    // the AI agents running in the panes of this session
    agents: AgentPanes,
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
        self.slots.remove(&slot_id);
    }

    /// Takes the AI tasks open in this session that the command palette sent (see
    /// `AI_TASK_MENU_MESSAGE`), and fits the menus that list them to them.
    pub fn set_ai_tasks(&mut self, payload: &str, meters: &SystemMeters) -> RenderResponse {
        let ai_tasks = AiTask::parse_all(payload);
        if ai_tasks == self.ai_tasks {
            return RenderResponse::Nothing;
        }
        self.ai_tasks = ai_tasks;
        self.refresh_ai_menus(meters)
    }

    /// Resizes a menu to what it shows, if that changed (and keeps its selection on an item).
    fn fit(&mut self, slot_id: SlotId, meters: &SystemMeters) {
        let Some(slot) = self.slots.get(&slot_id) else {
            return;
        };
        let data = self.data(meters);
        let lines = slot.of.lines(&data);
        let size = menu_size(&lines, &slot.of.title(), |item| item_text(item, &data));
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
        let of = request.of;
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
        // (the AI tasks are not asked for (the `ai_task_menu` message): no menu lists them, and the
        // message would start the pages' plugin - in a pane of its own - where it is not loaded
        // in the background)
        let title = of.title();
        let data = self.data(meters);
        let lines = of.lines(&data);
        let size = menu_size(&lines, &title, |item| item_text(item, &data));
        self.launches += 1;
        let mut config = BTreeMap::new();
        config.insert(CONFIG_ROLE.to_owned(), ROLE.to_owned());
        config.insert(CONFIG_MENU.to_owned(), of.name().to_owned());
        if !of.is_pinnable() {
            config.insert(CONFIG_PINNABLE.to_owned(), "false".to_owned());
        }
        if of.is_pinnable() {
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
        let coordinates = menu_coordinates(
            request.column,
            request.end,
            request.at_top,
            size,
            Some(false),
        );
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

    fn data<'a>(&'a self, meters: &'a SystemMeters) -> MenuData<'a> {
        MenuData {
            meters,
            ai_tasks: &self.ai_tasks,
            agents: &self.agents,
            now_ms: agent_panes::now_ms(),
        }
    }

    fn items_of(&self, slot: &MenuSlot, meters: &SystemMeters) -> Vec<MenuItem> {
        items_in(&self.lines_of(slot, meters))
    }

    fn lines_of(&self, slot: &MenuSlot, meters: &SystemMeters) -> Vec<Line> {
        slot.of.lines(&self.data(meters))
    }

    /// The menus of the AI usage meters and of the AI agent panes (which show the usage, the
    /// agent panes and the settings of both).
    fn ai_slot_ids(&self) -> Vec<SlotId> {
        self.slots
            .iter()
            .filter(|(_, slot)| {
                matches!(
                    slot.of,
                    MenuOf::Meter(MeterMenu::AiUsage) | MenuOf::AgentPanes
                )
            })
            .map(|(slot_id, _)| *slot_id)
            .collect()
    }

    /// Fits every menu to what it shows now (eg. the meters shown changed), and renders them
    /// again.
    pub fn refresh_menus(&mut self, meters: &SystemMeters) -> RenderResponse {
        let slot_ids: Vec<SlotId> = self.slots.keys().copied().collect();
        for slot_id in &slot_ids {
            self.fit(*slot_id, meters);
        }
        RenderResponse::Slots(slot_ids)
    }

    /// Fits the menus of the AI usage meters to what they show now (eg. the settings changed),
    /// and renders them again.
    pub fn refresh_ai_menus(&mut self, meters: &SystemMeters) -> RenderResponse {
        let slot_ids = self.ai_slot_ids();
        for slot_id in &slot_ids {
            self.fit(*slot_id, meters);
        }
        RenderResponse::Slots(slot_ids)
    }

    /// Follows the AI agents in the panes of this session (on every `PaneUpdate`, and the
    /// working directories of the panes), whether a menu is open or not: when one finished is
    /// only known by watching.
    pub fn track_agents(&mut self, event: &Event, meters: &SystemMeters) -> RenderResponse {
        let changed = match event {
            Event::PaneUpdate(manifest) => self.agents.update(manifest),
            Event::CwdChanged(PaneId::Terminal(pane_id), cwd, _) => self
                .agents
                .set_cwd(*pane_id, cwd.to_string_lossy().to_string()),
            _ => false,
        };
        if changed {
            self.refresh_ai_menus(meters)
        } else {
            RenderResponse::Nothing
        }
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

    /// Does the item at `index` of a menu, which then closes - unless it is pinned, or the item
    /// changes a setting (the menu shows the change).
    fn choose(&mut self, slot_id: SlotId, index: usize, meters: &SystemMeters) -> RenderResponse {
        let Some(slot) = self.slots.get(&slot_id) else {
            return RenderResponse::Nothing;
        };
        let item = self.items_of(slot, meters).get(index).copied();
        let setting = match item {
            Some(MenuItem::UsageOf(agent)) => Some(format!("ai_usage_agent \"{}\"", agent.name())),
            Some(MenuItem::GroupByFolder) => Some(format!(
                "agent_panes_group_by_path {}",
                !meters.agent_panes_group_by_path()
            )),
            Some(MenuItem::FullPath) => Some(format!(
                "agent_panes_path \"{}\"",
                match meters.agent_panes_path() {
                    AgentPanesPath::Full => "last",
                    AgentPanesPath::Last => "full",
                }
            )),
            Some(MenuItem::ToggleMeter(meter)) => {
                let meters = meters.toggled(meter);
                // (the last meter stays: with none, there is no menu to show them again from)
                if meters.is_empty() {
                    return RenderResponse::Nothing;
                }
                Some(system_meters_setting(&meters))
            },
            _ => None,
        };
        if let Some(setting) = setting {
            // (saved in the configuration file; the meters bring the new setting back, and the
            // menu shows it then)
            let save_configuration_file = true;
            reconfigure(setting, save_configuration_file);
            return RenderResponse::Nothing;
        }
        if let Some(MenuItem::ShowAgentPanes) = item {
            let request = MenuRequest {
                of: MenuOf::AgentPanes,
                client_id: slot.client_id.unwrap_or_default(),
                column: slot.column,
                end: slot.end,
                at_top: slot.at_top,
            };
            // (in place of this one)
            self.open(request, meters);
            return RenderResponse::Nothing;
        }
        if let Some(MenuItem::GoToAgentPane(index)) = item {
            if let Some(pane) = self.agents.pane_at(index) {
                let should_float_if_hidden = false;
                let should_be_in_place_if_hidden = false;
                focus_pane_with_id(
                    PaneId::Terminal(pane.pane_id),
                    should_float_if_hidden,
                    should_be_in_place_if_hidden,
                );
            }
        }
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
            // (the usage of the agent the `ai` meters show)
            Some(MenuItem::ShowClaudeUsage) => message_palette_with_payload(
                "show_claude_usage",
                Some(meters.ai_usage_agent().name().to_owned()),
            ),
            Some(item) => {
                if let Some(message) = item.palette_message() {
                    message_palette(message);
                }
            },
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
                    let switched_tab =
                        slot.active_tab_id.is_some() && slot.active_tab_id != active_tab_id;
                    let floating_panes_hidden = slot.saw_floating_panes && !floating_panes_shown;
                    slot.saw_floating_panes |= floating_panes_shown;
                    if !slot.pinned && (switched_tab || floating_panes_hidden) {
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
                let count = self.items_of(slot, meters).len();
                let selected = slot.selected;
                match key.bare_key {
                    BareKey::Up | BareKey::Char('k') if count > 0 => {
                        self.select(slot_id, (selected + count - 1) % count, meters)
                    },
                    BareKey::Down | BareKey::Char('j') if count > 0 => {
                        self.select(slot_id, (selected + 1) % count, meters)
                    },
                    BareKey::Enter | BareKey::Char(' ') => self.choose(slot_id, selected, meters),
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
                        Some(index) => self.choose(slot_id, index, meters),
                        None => RenderResponse::Nothing,
                    },
                    Mouse::Hover(line, _) => match self.item_index(slot_id, *line, meters) {
                        Some(index) => self.select(slot_id, index, meters),
                        None => RenderResponse::Nothing,
                    },
                    _ => RenderResponse::Nothing,
                }
            },
            _ => RenderResponse::Nothing,
        }
    }

    fn select(&mut self, slot_id: SlotId, index: usize, meters: &SystemMeters) -> RenderResponse {
        let count = match self.slots.get(&slot_id) {
            Some(slot) => self.items_of(slot, meters).len(),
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
        // (as in the command palette: a line too long for the menu is cut short with "…", and
        // what goes at the right end is only shown if it fits)
        let room = cols.saturating_sub(2);
        let pad = |text: &str| format!(" {:<room$} ", truncate(text, room));
        let data = self.data(meters);
        let mut index = 0;
        for (y, line) in slot.of.lines(&data).iter().enumerate() {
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
            let (label, key) = item_text(item, &data);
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
            // an agent pane's sign in the color of how it is going
            if let MenuItem::GoToAgentPane(pane_index) = item {
                if let Some(pane) = self.agents.pane_at(pane_index) {
                    let start = label.chars().take_while(|c| *c == ' ').count() + 1;
                    let range = start..start + 1;
                    text = match pane.state {
                        ProgramState::Blocked | ProgramState::Error => {
                            text.error_color_range(range)
                        },
                        ProgramState::Working => text.color_range(2, range),
                        ProgramState::Done => text.success_color_range(range),
                        ProgramState::Idle if pane.interrupted => text.color_range(1, range),
                        ProgramState::Idle => text.success_color_range(range),
                    };
                }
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
        let meters = SystemMeters::default();
        let agents = AgentPanes::default();
        let data = MenuData {
            meters: &meters,
            ai_tasks: &tasks,
            agents: &agents,
            now_ms: 0,
        };
        let (label, badge) = item_text(MenuItem::GoToAiTask(1), &data);
        assert_eq!((label, badge), (tasks[1].label.clone(), None));
    }

    #[test]
    fn the_ai_usage_menu_starts_with_what_clicking_does_and_the_agent_panes_have_their_own() {
        use MenuItem::*;
        let menu = MenuOf::Meter(MeterMenu::AiUsage);
        let meters = SystemMeters::default();
        let tasks = AiTask::parse_all("3\t\tFix the build\n4\t\tWrite the docs\n");
        let agents = AgentPanes::default();
        let data = MenuData {
            meters: &meters,
            ai_tasks: &tasks,
            agents: &agents,
            now_ms: 0,
        };
        let lines = menu.lines(&data);
        assert_eq!(
            items_in(&lines),
            vec![
                ShowAgentStatus,
                ShowAgentPanes,
                ShowAgents,
                ShowAiTasks,
                ShowClaudeUsage,
                UsageOf(AiAgent::Claude),
                UsageOf(AiAgent::Antigravity),
                ToggleMeter(SystemMeter::Cpu),
                ToggleMeter(SystemMeter::Ram),
                ToggleMeter(SystemMeter::Disk),
                ToggleMeter(SystemMeter::Net),
                ToggleMeter(SystemMeter::Git),
                ToggleMeter(SystemMeter::ClaudeSession),
                ToggleMeter(SystemMeter::ClaudeWeekly),
            ]
        );
        // the usage first; the agent panes are in the menu that left clicking opens, which
        // says when no agent runs
        assert_eq!(lines[0], Line::Info("Claude usage: week -".to_owned()));
        let agent_lines = MenuOf::AgentPanes.lines(&data);
        assert_eq!(items_in(&agent_lines), vec![GroupByFolder, FullPath]);
        assert!(agent_lines.contains(&Line::Info(
            "No AI agents running in this session".to_owned()
        )));
        assert!(MenuOf::AgentPanes.is_pinnable());
        assert!(!menu.is_pinnable());
        assert_eq!(item_text(UsageOf(AiAgent::Claude), &data).0, "(•) Claude");
        assert_eq!(item_text(GroupByFolder, &data).0, "[ ] Group by folder");
        // the usage it shows is the selected agent's
        assert_eq!(item_text(ShowClaudeUsage, &data).0, "Show Claude usage");
        // the built-in pages first (what clicking the meter does), then the programs they used
        // to open
        assert_eq!(
            MenuOf::Meter(MeterMenu::Git).items(),
            vec![ShowGitChanges, ShowGitRepos, OpenLazygit, ShowGitProjects]
        );
        assert_eq!(
            MenuOf::Meter(MeterMenu::Disk).items(),
            vec![OpenFiles, OpenYazi, OpenNvim]
        );
        assert_eq!(
            MenuOf::Meter(MeterMenu::Net).items(),
            vec![ShowBridgeStatus, StartBridge, StopBridge]
        );
        assert_eq!(
            MenuOf::Meter(MeterMenu::Cpu).items(),
            vec![ShowCpu, ShowMemory, OpenTaskManager]
        );
        assert_eq!(
            MenuOf::Meter(MeterMenu::Ram).items(),
            vec![ShowMemory, ShowCpu, OpenTaskManager]
        );
        for meter in MeterMenu::ALL {
            let first = MenuOf::Meter(meter).items()[0];
            assert_eq!(first.palette_message(), Some(meter.click_message()));
        }
    }

    #[test]
    fn every_menu_ends_with_a_checkbox_for_each_meter() {
        let meters = SystemMeters::default();
        let agents = AgentPanes::default();
        let data = MenuData {
            meters: &meters,
            ai_tasks: &[],
            agents: &agents,
            now_ms: 0,
        };
        for of in MeterMenu::ALL.into_iter().map(MenuOf::Meter) {
            let lines = of.lines(&data);
            let n = SystemMeter::ALL.len();
            assert_eq!(lines[lines.len() - n - 1], Line::Info("Meters".to_owned()));
            let toggles: Vec<Line> = SystemMeter::ALL
                .into_iter()
                .map(|meter| Line::Item(MenuItem::ToggleMeter(meter)))
                .collect();
            assert_eq!(lines[lines.len() - n..], toggles[..]);
        }
        assert_eq!(
            item_text(MenuItem::ToggleMeter(SystemMeter::Cpu), &data).0,
            "[ ] CPU"
        );
        assert_eq!(
            system_meters_setting(&[SystemMeter::Cpu, SystemMeter::ClaudeWeekly]),
            "system_meters \"cpu ai7\""
        );
    }

    #[test]
    fn each_menu_is_found_again_from_its_configuration() {
        for of in MeterMenu::ALL
            .into_iter()
            .map(MenuOf::Meter)
            .chain([MenuOf::AgentPanes])
        {
            let mut config = BTreeMap::new();
            config.insert(CONFIG_MENU.to_owned(), of.name().to_owned());
            assert_eq!(MenuOf::from_config(&config), Some(of));
        }
        assert_eq!(MenuOf::from_config(&BTreeMap::new()), None);
    }
}
