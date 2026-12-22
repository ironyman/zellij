mod agent_status;
mod agents;
mod bridge_panel;
mod changes;
mod claude_sessions;
mod commands;
mod detected_paths;
mod inbox;
mod notify;
mod pickers;
mod projects;
mod remote;
mod settings;
mod tasks;
mod text_edit;
mod timers;
mod usage;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::{Duration, Instant};

use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;
use zellij_utils::input::command::RunCommandAction;
use zellij_utils::input::layout::RunPluginOrAlias;

use claude_sessions::{Session, SessionStats};
use commands::{Command, CommandKind};
use detected_paths::{PathAction, PathMenu};
use pickers::{Item, Picker, Target};
use settings::{Detect, SettingKind, Suggestion, SETTINGS};
use tasks::{Field, RunStatus, Task, TaskForm, TaskState, When};
use text_edit::TextEdit;
use timers::{Regular, WakeUp};

type Keybinds = [(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)];

// smallest size the palette is comfortable at
const MIN_COLUMNS: usize = 60;
const MIN_ROWS: usize = 14;
// how often AI tasks are checked (whether one is due, or the usage one waits for is available),
// in seconds
const TASK_CHECK_INTERVAL: f64 = 10.0;
/// Narrower than this (eg. docked), the Agents page puts what doesn't fit next to a title on rows
/// under it.
const NARROW_AGENT_ROWS: usize = 70;
/// How often the Zellij Remote panel reads the bridge's status again, while it is open.
const BRIDGE_PANEL_INTERVAL: f64 = 4.0;
/// How often the "Agent status" page is drawn again while open (its spinner, its times).
const AGENT_STATUS_INTERVAL: f64 = 1.0;
// how often the local offset from UTC is checked again (eg. for daylight saving time), in checks
const OFFSET_CHECK_EVERY: u64 = 240;
// how often the processes of the live Claude sessions are checked (whether they are still
// running), in checks

const MODE_ORDER: &[InputMode] = &[
    InputMode::Normal,
    InputMode::Locked,
    InputMode::Pane,
    InputMode::Tab,
    InputMode::Resize,
    InputMode::Move,
    InputMode::Scroll,
    InputMode::Search,
    InputMode::EnterSearch,
    InputMode::Session,
    InputMode::RenamePane,
    InputMode::RenameTab,
    InputMode::Tmux,
    InputMode::Prompt,
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Palette,
    Help,
    // entering a value for `settings::SETTINGS[index]`
    SettingValue(usize),
    // waiting for the key to bind to a command
    CaptureKey(RebindTarget),
    // the "Configure system meters" screen
    Meters,
    // entering a new name for the session
    RenameSession,
    // a list of tabs, panes, sessions... to pick from
    Pick(Picker),
    // creating or editing an AI task
    TaskForm(TaskForm),
    // editing a long or multi-line setting as a whole
    SettingEditor(SettingEditor),
    // all about an AI task or a Claude session, and what its session used (from the task list,
    // where it was at `selected`)
    Details {
        of: Target,
        selected: usize,
    },
    // the secondary menu of an entry (Ctrl k): more that can be done with it
    Menu(Menu),
    // the Zellij Remote panel: the bridge's control panel (see `bridge_panel`)
    Bridge,
    // a conversation with an AI agent, read-only (from the Agents page)
    AgentPreview(AgentPreview),
    // what the Agents page shows and how it searches (<Tab> there): the row selected, and the
    // conversation that was selected, to go back to
    AgentFilters {
        row: usize,
        back_selected: usize,
        // the column the cursor is on, in the row of columns
        column: usize,
    },
    // what is known about a conversation (<Ctrl d> on the Agents page): the conversation, and
    // the one that was selected, to go back to
    AgentDetails {
        agent: String,
        id: String,
        back_input: String,
        back_selected: usize,
    },
    // whether to delete these conversations (agent, id, title): <y> deletes them
    AgentDelete {
        conversations: Vec<(String, String, String)>,
        back_input: String,
        back_selected: usize,
    },
}

/// The preview of a conversation (see `agents`), and the Agents page as it was, to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentPreview {
    agent: String,
    id: String,
    // the first row shown, once known (it starts at the message that matched the search, or at
    // the end)
    scroll: Option<usize>,
    // the message to start at (its line in the conversation's text)
    start_at: Option<usize>,
    // the row of the match last gone to (`n` and `N` go on from it, also where the end of the
    // conversation keeps it from the top)
    match_row: Option<usize>,
    // the words of the search, to highlight
    words: Vec<String>,
    // the words a message must all have to match the search (`n`, `N`), if they were searched
    // apart (else it is one that has any of `words`: what was typed together, or close words)
    all_of: Vec<String>,
    back_input: String,
    back_selected: usize,
    // the rows there were when last shown, to scroll by pages and to the matches
    rows_shown: usize,
}

/// The secondary menu of an entry, and the page it was opened from (to go back to it as it was).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Menu {
    of: MenuOf,
    back: Box<View>,
    back_input: String,
    back_selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuOf {
    // index into `State::commands`
    Command(usize),
    Item(Target),
    // a path detected in a terminal pane
    Path(PathMenu),
}

/// An entry of a secondary menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Run,
    Rebind,
    OpenProject(ProjectApp),
    ProjectDetails,
    ForgetProject,
    Path(PathAction),
    // on a conversation of the Agents page
    AgentPreview,
    AgentMain,
    AgentResume,
    AgentOnlyAgent,
    AgentOnlyFolder,
    AgentDetails,
    AgentOpenFolder,
    AgentOpenTranscriptFolder,
    AgentDelete,
    AgentDeleteShown,
}

/// Editing the value of a `SettingKind::TextWithDefault` setting.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SettingEditor {
    // index into `settings::SETTINGS`
    index: usize,
    edit: TextEdit,
    // the width the text was last shown at, to move the cursor between its rows
    width: usize,
}

/// What adding up the stats of a Claude session (see `claude_sessions::start_stats`) came to.
#[derive(Debug)]
enum StatsState {
    Adding,
    Done(SessionStats),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RebindTarget {
    name: String,
    actions: Vec<Action>,
}

#[derive(Debug)]
enum Status {
    Saving(String),
    Saved(String),
    Done(String),
    Error(String),
}

/// One row of the keybinding help: all keys in `mode` that trigger `actions`.
#[derive(Debug)]
struct HelpRow {
    mode: InputMode,
    keys: String,
    description: String,
    actions: Vec<Action>,
}

/// The state of one open palette pane.
#[derive(Debug)]
struct Panel {
    view: View,
    input: String,
    // where the cursor is in `input`: how many characters are after it (so that it stays at the end
    // when the input is set)
    input_after: usize,
    selected: usize,
    scroll_offset: usize,
    // the key pressed while in `View::CaptureKey`, waiting to be confirmed
    captured_key: Option<KeyWithModifier>,
    // the client the pane is shown to (eg. to know which tab is theirs)
    client_id: Option<ClientId>,
    // whether its pane is docked (see `is_docked`), as of its last render: eg. for its key hints
    docked: bool,
    // opened right on a page (with its own keybinding), so going back closes the pane rather
    // than showing the commands
    close_on_back: bool,
    // the AI tasks shown: all of them, or the ones in this state
    task_filter: Option<TaskState>,
    // the keys of the page are shown (F1), scrolled this far
    keys_shown: Option<usize>,
    // how the git projects are listed
    project_sort: projects::Sort,
    // the keybindings shown: of this mode only, or all of them
    help_mode: Option<InputMode>,
    // the input mode the client was in when the palette opened (eg. scroll mode, whose keys
    // would not reach the palette), to go back to when it is closed without doing anything
    return_mode: Option<InputMode>,
    // where the entries of the list were last rendered, to select them by clicking
    hits: Vec<Hit>,
    // the section headers of the "Agent status" page: their row, and their key (to fold them)
    header_hits: Vec<(usize, String)>,
    // on the "Git changes" page: typing the message of a commit (what was typed before, to go
    // back to), and how far down the diff shown under a file is scrolled
    changes_commit: Option<String>,
    diff_scroll: usize,
    // what was typed into the commands and the one selected, while on another page, to go back
    // to them as they were (see `set_view`)
    palette_back: Option<(String, usize)>,
    // the Zellij Remote panel's sections and focus (`View::Bridge`)
    bridge: bridge_panel::BridgePanel,
    // the conversations shown on the Agents page
    agent_filters: agents::Filters,
    // the working directory of the focused pane, when the filter view last opened (the "current"
    // folder)
    agent_folder_here: Option<String>,
}

/// The rows of the pane an entry of a list was rendered on.
#[derive(Debug, Clone, Copy)]
struct Hit {
    y: usize,
    rows: usize,
    index: usize,
}

impl Panel {
    fn add_hit(&mut self, y: usize, rows: usize, index: usize) {
        self.hits.push(Hit { y, rows, index });
    }
    /// The entry rendered on row `line` of the pane.
    fn entry_at(&self, line: isize) -> Option<usize> {
        let line = usize::try_from(line).ok()?;
        self.hits
            .iter()
            .find(|hit| hit.y <= line && line < hit.y + hit.rows)
            .map(|hit| hit.index)
    }
}

impl Default for Panel {
    fn default() -> Self {
        Panel {
            view: View::Palette,
            input: String::new(),
            input_after: 0,
            selected: 0,
            scroll_offset: 0,
            captured_key: None,
            client_id: None,
            docked: false,
            close_on_back: false,
            task_filter: None,
            keys_shown: None,
            project_sort: projects::Sort::default(),
            help_mode: None,
            return_mode: None,
            hits: vec![],
            header_hits: vec![],
            changes_commit: None,
            diff_scroll: 0,
            palette_back: None,
            bridge: bridge_panel::BridgePanel::default(),
            agent_filters: agents::Filters::default(),
            agent_folder_here: None,
        }
    }
}

/// A single instance of this plugin serves every palette pane (a "slot"). It is loaded in the
/// background when the session starts (see `load_plugins` in the default config), so opening the
/// palette only adds a pane to an instance that already has everything it needs to render - no
/// loading screen and no layout changes while it starts up.
#[derive(Debug)]
struct State {
    panels: BTreeMap<SlotId, Panel>,
    commands: Vec<Command>,
    // the key sequence that triggers each command, parallel to `commands`
    command_keys: Vec<Option<String>>,
    // what a keybinding runs to trigger each command (None if it cannot be bound), parallel to
    // `commands` - parsed once, since parsing them over and over made describing keybindings slow
    command_actions: Vec<Option<Vec<Action>>>,
    open_palette_actions: Vec<Action>,
    // built when the keybindings view is opened, since describing every keybinding is slow
    // (seconds in the plugin interpreter)
    help_rows: Vec<HelpRow>,
    help_rows_are_stale: bool,
    // the mode `help_rows` were built for, or None for all of them
    help_rows_mode: Option<InputMode>,
    keybinds: Vec<(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)>,
    base_mode: InputMode,
    // the input mode the client is in (eg. scroll mode, whose keys would not reach the palette)
    input_mode: InputMode,
    // the panel that currently receives all key presses to capture a new keybinding
    capturing_slot: Option<SlotId>,
    // the input mode is locked because text is being edited, see `sync_editing_lock`
    editing_lock: bool,
    tab_size: Option<(usize, usize)>,
    // the tabs as each client sees them (eg. which one is active)
    tabs: BTreeMap<ClientId, Vec<TabInfo>>,
    pane_manifest: PaneManifest,
    // the terminal pane each client was last in (not the palette, which takes the focus when it
    // opens), see `remember_focused_terminals`
    last_focused_terminals: BTreeMap<ClientId, u32>,
    sessions: Vec<SessionInfo>,
    resurrectable_sessions: Vec<(String, Duration)>,
    // the page the next palette pane opens on, and whether going back from it closes the pane
    pending_view: Option<(View, bool)>,
    // and its `Panel::help_mode` and `Panel::return_mode`
    pending_modes: (Option<InputMode>, Option<InputMode>),
    detected: BTreeMap<Detect, Vec<Suggestion>>,
    // a task manager was asked for before the detection finished
    launch_task_manager_when_detected: bool,
    current_shell: Option<String>,
    session_name: Option<String>,
    top_bar_style: Option<TopBarStyle>,
    compact_tabs: Option<bool>,
    task_manager: Option<String>,
    bottom_bar_style: Option<BottomBarStyle>,
    shell_integration: Option<bool>,
    shell_integration_args: Option<String>,
    git_tracking: Option<bool>,
    lock_indicator: Option<String>,
    ai_notifications: Option<String>,
    notification_duration: Option<String>,
    ai_notifications_focused_pane: Option<bool>,
    sticky_pinned_panes: Option<bool>,
    // the plugin that shows the AI tasks open in this session (the bars, in the menu of the Claude
    // usage meters), and what it was last sent (see `send_ai_task_menu`)
    ai_task_menu: Option<(u32, Option<String>)>,
    // a Zellij Remote setup or pairing was opened in a pane: the bridge starts (owned by this
    // session) once Zellij Remote is set up
    start_bridge_once_set_up: bool,
    // the meter settings, as last reported by the server
    meters: Option<SystemStats>,
    // values saved from the palette in this session, by setting key (they cannot be read back
    // from the server)
    saved_values: BTreeMap<String, String>,
    // the setting being saved, recorded in `saved_values` once that succeeds
    saving: Option<(String, String)>,
    // values set here that the session has not reported back yet, by setting key: the palette
    // is only sent ModeUpdate while it is shown, so what it last heard can be out of date (eg.
    // when compact tabs are toggled from the menu of the new tab button)
    unconfirmed_values: BTreeMap<String, String>,
    // meter settings changed here that the server has not reported back yet, and how many
    // reports with other settings were ignored since (they were sampled before the change)
    pending_meter_settings: Option<(MeterSettings, usize)>,
    status: Option<Status>,
    // the AI tasks, as last read from disk (other sessions can change them too)
    tasks: Vec<Task>,
    // the local offset from UTC in minutes, once known
    utc_offset: Option<i32>,
    task_checks: u64,
    // the Claude subscription usage, for tasks that wait for it
    usage: Option<usage::Usage>,
    // when the running `/usage` check started (a failed one keeps it, to retry later)
    usage_check_started: Option<u64>,
    usage_error: Option<String>,
    // the runs started from this session, by task id, followed until their pane exits
    tracked_runs: BTreeMap<u64, TrackedRun>,
    // the status each terminal pane reported last (its root record, see `notify_agent_turns`),
    // once the first pane update came
    agent_records: Option<BTreeMap<u32, ProgramStatusRecord>>,
    // (title, body) of notifications to show, see `flush_notifications`
    /// (title, body, the agent's program, whose icon the notification shows)
    pending_notifications: Vec<(String, String, Option<String>)>,
    // where the hooks of a run write how it goes, once known
    host_cache_dir: Option<tasks::HostCacheDir>,
    // the Claude sessions running in this Zellij session's panes (see `sessions_from_panes`)
    claude_sessions: Vec<Session>,
    // the stats of sessions, by id, as last added up (when their details were shown)
    session_stats: BTreeMap<String, StatsState>,
    // the git projects, as last read from disk (the sessions record them, see `projects`)
    projects: Vec<zellij_utils::git_projects::GitProject>,
    // what is known about projects, by path, from when their details were shown
    project_stats: BTreeMap<String, projects::Stats>,
    // the "Git changes" page's repository (see `changes`), and the folder and time `git status`
    // last started for it
    git_changes: Option<changes::Repo>,
    git_changes_started: Option<(String, u64)>,
    // the AI agents in panes, for the "Agent status" page (see `agent_status`)
    agent_status: agent_status::AgentStatus,
    // how that page puts them together, and its folded sections (the keys of their headers)
    agent_status_grouping: agent_status::Grouping,
    agent_status_folded: std::collections::BTreeSet<String>,
    // the step of the working agents' spinner
    agent_status_frame: usize,
    // the timer that is set, and what is done regularly (see `timers`)
    wake_up: WakeUp,
    task_check_turns: Regular,
    bridge_panel_turns: Regular,
    agent_status_turns: Regular,
    // what the Zellij Remote panels show of the bridge (see `bridge_panel`)
    bridge: bridge_panel::BridgeInfo,
    // its status is being read
    bridge_reading: bool,
    // the bridge is being restarted: started once it stopped
    bridge_restart: bool,
    // the AI tasks and the Agents page list one row per entry, without the details under it
    compact_lists: bool,
    // the conversations with AI agents (see `agents`), as last read from the index
    agent_conversations: Vec<agents::Conversation>,
    // the Claude Code processes running now, as last read
    agent_processes: Vec<agents::LiveProcess>,
    // the last search and what it found
    agent_search: Option<(String, Result<Vec<agents::SearchResult>, String>)>,
    // the search running, and the one to run once it is done (what was typed since)
    agent_search_running: Option<String>,
    agent_search_next: Option<String>,
    // what was typed for the last search asked for (to search again once the index changed)
    agent_search_input: String,
    // titles or full text, fuzzy or not
    agent_settings: agents::SearchSettings,
    // whether yazi is installed (to open folders with it), once known, and whether that is being
    // found out
    yazi: Option<bool>,
    yazi_probing: bool,
    // the conversation to continue once its transcript is back from the archive
    agent_pending_resume: Option<(agents::Entry, Option<ClientId>)>,
    // the index is being brought up to date, when it last was, and why that failed
    agent_indexing: bool,
    agent_indexed_at: Option<u64>,
    agent_index_error: Option<String>,
    // the live processes are being read, and when they last were
    agent_live_reading: bool,
    agent_live_read_at: u64,
    // the messages of the conversation previewed, by (agent, id, when it was updated, how many
    // messages it had), read from the index
    agent_messages: Option<((String, String, u64, u64), Vec<agents::Message>)>,
}

/// A run of an AI task started from this session: its tab, then (once it shows up) its pane.
#[derive(Debug)]
struct TrackedRun {
    run: u64,
    tab_name: String,
    pane: Option<u32>,
}

impl Default for State {
    fn default() -> Self {
        let commands = commands::all();
        let command_keys = vec![None; commands.len()];
        let command_actions = commands
            .iter()
            .map(|command| command.kind.key_actions())
            .collect();
        State {
            panels: BTreeMap::new(),
            commands,
            command_keys,
            command_actions,
            open_palette_actions: commands::open_palette_actions(),
            help_rows: vec![],
            help_rows_are_stale: true,
            help_rows_mode: None,
            keybinds: vec![],
            base_mode: InputMode::Normal,
            input_mode: InputMode::Normal,
            capturing_slot: None,
            editing_lock: false,
            tab_size: None,
            tabs: BTreeMap::new(),
            pane_manifest: PaneManifest::default(),
            last_focused_terminals: BTreeMap::new(),
            sessions: vec![],
            resurrectable_sessions: vec![],
            pending_view: None,
            pending_modes: (None, None),
            detected: BTreeMap::new(),
            launch_task_manager_when_detected: false,
            current_shell: None,
            session_name: None,
            top_bar_style: None,
            compact_tabs: None,
            task_manager: None,
            bottom_bar_style: None,
            shell_integration: None,
            shell_integration_args: None,
            git_tracking: None,
            lock_indicator: None,
            ai_notifications: None,
            notification_duration: None,
            ai_notifications_focused_pane: None,
            sticky_pinned_panes: None,
            ai_task_menu: None,
            start_bridge_once_set_up: false,
            meters: None,
            saved_values: BTreeMap::new(),
            saving: None,
            unconfirmed_values: BTreeMap::new(),
            pending_meter_settings: None,
            status: None,
            tasks: vec![],
            utc_offset: None,
            task_checks: 0,
            usage: None,
            usage_check_started: None,
            usage_error: None,
            tracked_runs: BTreeMap::new(),
            agent_records: None,
            pending_notifications: vec![],
            host_cache_dir: None,
            claude_sessions: vec![],
            session_stats: BTreeMap::new(),
            projects: vec![],
            project_stats: BTreeMap::new(),
            git_changes: None,
            git_changes_started: None,
            agent_status: agent_status::AgentStatus::default(),
            agent_status_grouping: agent_status::Grouping::default(),
            agent_status_folded: std::collections::BTreeSet::new(),
            agent_status_frame: 0,
            wake_up: WakeUp::default(),
            task_check_turns: Regular::every(TASK_CHECK_INTERVAL),
            bridge_panel_turns: Regular::every(BRIDGE_PANEL_INTERVAL),
            agent_status_turns: Regular::every(AGENT_STATUS_INTERVAL),
            bridge: bridge_panel::BridgeInfo::default(),
            bridge_reading: false,
            bridge_restart: false,
            compact_lists: false,
            agent_conversations: vec![],
            agent_processes: vec![],
            agent_search: None,
            agent_search_running: None,
            agent_search_next: None,
            agent_search_input: String::new(),
            agent_settings: agents::SearchSettings::default(),
            yazi: None,
            yazi_probing: false,
            agent_pending_resume: None,
            agent_indexing: false,
            agent_indexed_at: None,
            agent_index_error: None,
            agent_live_reading: false,
            agent_live_read_at: 0,
            agent_messages: None,
        }
    }
}

register_shared_plugin!(State);
register_worker!(LoadWorker, load_worker, LOAD_WORKER);

/// The worker that reads the AI tasks, Claude sessions and git projects when the palette starts,
/// in the background: parsing them takes a while (the Claude sessions especially), and the
/// palette is usable meanwhile. It sends them to the palette in a `LOADED_MESSAGE`.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct LoadWorker {}

/// The name `load_worker` registers the worker under.
const LOAD_WORKER_NAME: &str = "load";
/// The message that has the worker read the files, and the one it answers with.
const LOAD_MESSAGE: &str = "load";
const LOADED_MESSAGE: &str = "loaded";

/// What the worker read, see `LoadWorker`.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Loaded {
    tasks: Vec<Task>,
    projects: Vec<zellij_utils::git_projects::GitProject>,
}

impl<'de> ZellijWorker<'de> for LoadWorker {
    fn on_message(&mut self, message: String, _payload: String) {
        if message != LOAD_MESSAGE {
            return;
        }
        let loaded = Loaded {
            tasks: tasks::load(),
            projects: projects::load(),
        };
        match serde_json::to_string(&loaded) {
            Ok(payload) => {
                post_message_to_plugin(PluginMessage::new_to_plugin(LOADED_MESSAGE, &payload))
            },
            Err(e) => eprintln!("Failed to send what was loaded to the palette: {}", e),
        }
    }
}

impl ZellijSharedPlugin for State {
    fn load(&mut self, _configuration: BTreeMap<String, String>) {
        // (what panicked and where, in Zellij's log: its own hook does not get the message)
        std::panic::set_hook(Box::new(|info| eprintln!("command-palette: {}", info)));
        subscribe(&[
            EventType::Key,
            EventType::Mouse,
            EventType::InterceptedKeyPress,
            // delivered right away (and whenever they change) - unlike ModeUpdate, which only
            // arrives once something happens in the session, so the palette would first open
            // without them
            EventType::InitialKeybinds,
            EventType::ModeUpdate,
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::SessionUpdate,
            EventType::RunCommandResult,
            EventType::ConfigWasWrittenToDisk,
            EventType::FailedToWriteConfigToDisk,
            EventType::SystemStats,
            EventType::Timer,
            EventType::PastedText,
            // what the worker read, see `LoadWorker`
            EventType::CustomMessage,
        ]);
        self.compact_lists = agents::load_compact();
        self.agent_settings = agents::SearchSettings::load();
        settings::start_detection();
        tasks::start_offset_detection();
        tasks::start_cache_dir_detection();
        // read in the background (see `LoadWorker`), so that loading does not wait for it
        post_message_to(PluginMessage::new_to_worker(
            LOAD_WORKER_NAME,
            LOAD_MESSAGE,
            "",
        ));
        // (the first check of the tasks is only after a while)
        self.task_check_turns.take_due(Instant::now());
        self.set_wake_up();
    }
    fn slot_added(&mut self, slot: Slot) {
        // the pane is created only after this returns, so its title is set by `ensure_titles`
        if slot.kind == SlotKind::Pane {
            set_selectable(true);
            let mut panel = Panel::default();
            if let Some((view, close_on_back)) = self.pending_view.take() {
                scan_sessions_for(&view);
                panel.view = view;
                panel.close_on_back = close_on_back;
                (panel.help_mode, panel.return_mode) = std::mem::take(&mut self.pending_modes);
            }
            self.panels.insert(slot.id, panel);
        }
        self.sync_editing_lock();
    }
    fn slot_removed(&mut self, slot_id: SlotId) {
        self.panels.remove(&slot_id);
        if self.capturing_slot == Some(slot_id) {
            self.stop_capturing();
        }
        self.sync_editing_lock();
    }
    fn pipe(&mut self, pipe_message: PipeMessage, context: EventContext) -> RenderResponse {
        let response = self.handle_pipe(pipe_message, context);
        self.sync_editing_lock();
        response
    }
    fn update(&mut self, event: Event, context: EventContext) -> RenderResponse {
        let response = self.handle_event(event, context);
        self.sync_editing_lock();
        // (after any event: it may have opened a page, or brought one into view)
        self.set_wake_up();
        response
    }
    fn render(&mut self, rows: usize, cols: usize, slot_id: SlotId, client_id: ClientId) {
        if rows < 4 || cols < 10 {
            return;
        }
        let Some(mut panel) = self.panels.remove(&slot_id) else {
            return;
        };
        if panel.view == View::Pick(Picker::Projects) {
            // (the sessions record projects as their panes go to them)
            self.projects = projects::load();
        }
        if panel.view == View::Pick(Picker::Changes) {
            self.refresh_git_changes();
        }
        if matches!(
            panel.view,
            View::Pick(Picker::Agents)
                | View::AgentPreview(_)
                | View::AgentFilters { .. }
                | View::AgentDetails { .. }
                | View::AgentDelete { .. }
        ) {
            self.refresh_agents();
        }
        if let View::AgentPreview(preview) = &panel.view {
            let preview = preview.clone();
            self.load_preview_messages(&preview);
        }
        panel.client_id = Some(client_id);
        panel.docked = is_docked(slot_id);
        self.render_panel(&mut panel, rows, cols);
        self.panels.insert(slot_id, panel);
    }
}

impl State {
    /// Sets a timer for what is to be done next, unless one that goes off by then is set.
    fn set_wake_up(&mut self) {
        let now = Instant::now();
        let mut next = self.task_check_turns.next(now);
        if self.bridge_panel_open() {
            next = next.min(self.bridge_panel_turns.next(now));
        }
        if self.agent_status_in_view() {
            next = next.min(self.agent_status_turns.next(now));
        }
        if let Some(after) = self.wake_up.ask(now, next) {
            set_timeout(after.as_secs_f64());
        }
    }
    /// Does what is due. (`update` then sets the next timer.)
    fn handle_timer(&mut self) -> RenderResponse {
        let now = Instant::now();
        if !self.wake_up.went_off(now) {
            return RenderResponse::Nothing;
        }
        if self.bridge_panel_open() && self.bridge_panel_turns.take_due(now) {
            self.read_bridge_status();
        }
        if self.agents_page_open() {
            self.refresh_agents();
        }
        if self.picker_open(Picker::Changes) {
            self.refresh_git_changes();
        }
        // (the spinner of the working agents turns, the times go on)
        let status_slots = if self.agent_status_in_view() && self.agent_status_turns.take_due(now)
        {
            self.agent_status_frame = self.agent_status_frame.wrapping_add(1);
            self.render_picking(&[Picker::Status])
        } else {
            RenderResponse::Nothing
        };
        if !self.task_check_turns.take_due(now) {
            return status_slots;
        }
        match (self.check_tasks(), status_slots) {
            (RenderResponse::Slots(mut slots), RenderResponse::Slots(more)) => {
                slots.extend(more);
                slots.sort();
                slots.dedup();
                RenderResponse::Slots(slots)
            },
            (RenderResponse::Nothing, status_slots) => status_slots,
            (other, _) => other,
        }
    }
    /// Whether an "Agent status" page can be seen: in the tab a client is in (not in a hidden
    /// floating pane), or docked, which shows it in every tab.
    fn agent_status_in_view(&self) -> bool {
        if !self.picker_open(Picker::Status) {
            return false;
        }
        self.pane_manifest.panes.iter().any(|(position, panes)| {
            panes.iter().any(|pane| {
                let is_status_page = pane.is_plugin
                    && self
                        .panels
                        .get(&pane.id)
                        .map_or(false, |panel| panel.view == View::Pick(Picker::Status));
                is_status_page
                    && !pane.is_suppressed
                    && (pane.dock.is_some()
                        || self.tabs.values().flatten().any(|tab| {
                            tab.active
                                && tab.position == *position
                                && (!pane.is_floating
                                    || pane.is_pinned
                                    || tab.are_floating_panes_visible)
                        }))
            })
        })
    }
    /// Locks the input mode while text is being edited (eg. a setting or an AI task), so that the
    /// keys zellij binds - like Ctrl s, which goes to scroll mode - reach the editor rather than
    /// running their actions. Back to the base mode once nothing is edited anymore.
    fn sync_editing_lock(&mut self) {
        let editing = self.capturing_slot.is_none()
            && self
                .panels
                .values()
                .any(|panel| matches!(panel.view, View::SettingEditor(_) | View::TaskForm(_)));
        if editing != self.editing_lock {
            let mode = if editing {
                InputMode::Locked
            } else {
                self.base_mode
            };
            switch_to_input_mode(&mode);
            self.editing_lock = editing;
        }
    }
    fn handle_pipe(&mut self, pipe_message: PipeMessage, _context: EventContext) -> RenderResponse {
        if pipe_message.name == commands::OPEN_MESSAGE {
            self.open();
        } else if let Some(picker) = Picker::from_message(&pipe_message.name) {
            return self.open_from_mode(View::Pick(picker), None, Some(self.input_mode));
        } else if pipe_message.name == commands::LAUNCH_TASK_MANAGER_MESSAGE {
            return self.launch_task_manager();
        } else if pipe_message.name == commands::NEW_TASK_MESSAGE {
            let form = TaskForm::new("", self.default_task_cwd(None), false);
            return self.open_from_mode(View::TaskForm(form), None, Some(self.input_mode));
        } else if pipe_message.name == commands::SHOW_CLAUDE_USAGE_MESSAGE {
            // (the agent whose usage the `ai` meters show, eg. "antigravity"; Claude without one)
            match pipe_message.payload.as_deref() {
                Some("antigravity") => self.show_antigravity_usage(),
                _ => self.show_claude_usage(),
            }
        } else if let Some(key) = commands::toggled_setting(&pipe_message.name) {
            self.toggle_setting(key);
        } else if pipe_message.name == commands::OPEN_YAZI_MESSAGE {
            self.open_yazi(None);
        } else if pipe_message.name == commands::OPEN_LAZYGIT_MESSAGE {
            self.open_lazygit(None);
        } else if pipe_message.name == commands::OPEN_NVIM_MESSAGE {
            self.open_nvim(None);
        } else if pipe_message.name == commands::BRIDGE_STATUS_MESSAGE {
            self.read_bridge_status();
            return self.open_from_mode(View::Bridge, None, Some(self.input_mode));
        } else if pipe_message.name == commands::START_BRIDGE_MESSAGE {
            self.run_remote(remote::RemoteCommand::Start);
        } else if pipe_message.name == commands::STOP_BRIDGE_MESSAGE {
            self.run_remote(remote::RemoteCommand::Stop);
        } else if pipe_message.name == commands::AI_TASK_MENU_MESSAGE {
            // (no plugin id once the menu closed)
            self.ai_task_menu = pipe_message
                .payload
                .as_deref()
                .and_then(|id| id.trim().parse().ok())
                .map(|plugin_id| (plugin_id, None));
            self.send_ai_task_menu();
        } else if pipe_message.name == commands::SHOW_KEYBINDINGS_MESSAGE {
            let mode = pipe_message
                .payload
                .as_deref()
                .and_then(|mode| InputMode::from_str(mode.trim()).ok());
            self.ensure_help_rows(mode);
            return self.open_from_mode(View::Help, mode, mode);
        } else if pipe_message.name == commands::DETECTED_PATH_MENU_MESSAGE {
            let Some(path_menu) = PathMenu::from_args(&pipe_message.args) else {
                return RenderResponse::Nothing;
            };
            let return_mode = pipe_message
                .args
                .get("return_mode")
                .and_then(|mode| InputMode::from_str(mode).ok());
            let menu = Menu {
                of: MenuOf::Path(path_menu),
                back: Box::new(View::Palette),
                back_input: String::new(),
                back_selected: 0,
            };
            return self.open_from_mode(View::Menu(menu), None, return_mode);
        }
        RenderResponse::Nothing
    }
    fn handle_event(&mut self, event: Event, context: EventContext) -> RenderResponse {
        self.flush_notifications();
        match event {
            Event::CustomMessage(name, payload) if name == LOADED_MESSAGE => {
                match serde_json::from_str::<Loaded>(&payload) {
                    Ok(loaded) => {
                        self.tasks = loaded.tasks;
                        self.projects = loaded.projects;
                    },
                    Err(e) => {
                        // (read here rather than not at all)
                        eprintln!("Failed to read what the worker loaded: {}", e);
                        self.tasks = tasks::load();
                        self.projects = projects::load();
                    },
                }
                // (eg. the menu of the Claude usage meters lists the tasks)
                self.send_ai_task_menu();
                self.render_panels()
            },
            Event::Key(key) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    let typed = panel.input.clone();
                    let should_render = state.handle_key(slot_id, panel, key);
                    if panel.view == View::Pick(Picker::Agents) && panel.input != typed {
                        state.request_agent_search(&panel.input);
                    }
                    should_render
                }),
                None => RenderResponse::Nothing,
            },
            Event::Mouse(mouse) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    state.handle_mouse(slot_id, panel, mouse)
                }),
                None => RenderResponse::Nothing,
            },
            Event::InterceptedKeyPress(key) => match self.capturing_slot {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    state.handle_captured_key(slot_id, panel, key)
                }),
                None => RenderResponse::Nothing,
            },
            Event::InitialKeybinds(mut keybinds) => {
                // these are sent again whenever the configuration changes (eg. every time a
                // setting is saved), mostly without any change to the keybindings (but in a
                // different order)
                normalize_keybinds(&mut keybinds);
                if keybinds == self.keybinds {
                    return RenderResponse::Nothing;
                }
                self.keybinds = keybinds;
                self.update_keybind_descriptions();
                self.render_panels()
            },
            Event::ModeUpdate(mode_info) => {
                // keybinds come with InitialKeybinds instead, since we subscribe to it
                let base_mode = mode_info.base_mode.unwrap_or(InputMode::Normal);
                let base_mode_changed = base_mode != self.base_mode;
                self.base_mode = base_mode;
                self.input_mode = mode_info.mode;
                if base_mode_changed {
                    self.update_keybind_descriptions();
                }
                self.current_shell = mode_info.shell.map(|s| s.display().to_string());
                self.session_name = mode_info.session_name;
                self.top_bar_style = mode_info.top_bar_style;
                self.compact_tabs = mode_info.compact_tabs;
                self.task_manager = mode_info.task_manager;
                self.bottom_bar_style = mode_info.bottom_bar_style;
                self.shell_integration = mode_info.shell_integration;
                self.shell_integration_args = mode_info.shell_integration_args;
                self.git_tracking = mode_info.git_tracking;
                self.lock_indicator = mode_info.lock_indicator.clone();
                self.ai_notifications = mode_info.ai_notifications.clone();
                self.notification_duration = mode_info.notification_duration.clone();
                self.ai_notifications_focused_pane = mode_info.ai_notifications_focused_pane;
                self.sticky_pinned_panes = mode_info.sticky_pinned_panes;
                let unconfirmed = std::mem::take(&mut self.unconfirmed_values);
                self.unconfirmed_values = unconfirmed
                    .into_iter()
                    .filter(|(key, value)| self.session_value(key).as_ref() != Some(value))
                    .collect();
                self.render_panels()
            },
            Event::RunCommandResult(exit_code, stdout, stderr, context) => {
                if notify::handle_result(exit_code, &context) {
                    return RenderResponse::Nothing;
                }
                if let Some(outcome) = agents::handle_result(exit_code, &stdout, &stderr, &context)
                {
                    return self.handle_agents_outcome(outcome);
                }
                if let Some(read) =
                    remote::handle_status_result(exit_code, &stdout, &stderr, &context)
                {
                    self.bridge_reading = false;
                    match read {
                        Ok(status) => {
                            self.bridge.status = Some(status);
                            self.bridge.error = None;
                        },
                        Err(error) => self.bridge.error = Some(error),
                    }
                    return self.render_bridge_panels();
                }
                if let Some(outcome) = remote::handle_result(exit_code, &stdout, &stderr, &context)
                {
                    if self.bridge_outcome(remote::command_of(&context), &outcome) {
                        return self.render_bridge_panels();
                    }
                    match outcome {
                        remote::Outcome::Open(command) => self.open_remote_pane(command),
                        remote::Outcome::Done(message) => self.status = Some(Status::Done(message)),
                        remote::Outcome::Failed(error) => {
                            self.status = Some(Status::Error(format!("Zellij Remote: {}", error)))
                        },
                    }
                    if remote::shows_status(&context) {
                        self.open_remote_pane(remote::RemoteCommand::Status);
                    }
                    return self.render_panels();
                }
                let git_changes_before = self.git_changes.clone();
                if changes::handle_result(
                    exit_code,
                    &stdout,
                    &stderr,
                    &context,
                    &mut self.git_changes,
                )
                .is_some()
                {
                    if self.git_changes == git_changes_before {
                        return RenderResponse::Nothing;
                    }
                    return self.render_picking(&[Picker::Changes]);
                }
                if let Some(outcome) = projects::handle_result(
                    exit_code,
                    &stdout,
                    &stderr,
                    &context,
                    &mut self.project_stats,
                ) {
                    return match outcome {
                        projects::Outcome::Stats => self.render_details(),
                        projects::Outcome::CodeFailed(e) => {
                            self.status = Some(Status::Error(e));
                            self.render_panels()
                        },
                    };
                }
                if let Some(cache_dir) =
                    tasks::handle_cache_dir_result(exit_code, &stdout, &context)
                {
                    if let Some(cache_dir) = cache_dir {
                        // the stats script, kept up to date
                        claude_sessions::write_stats_script(cache_dir.windows);
                        // the bridge to the Zellij Remote apps, once it is set up (it runs once,
                        // whichever session starts it)
                        if remote::autostart() {
                            remote::run_in_background(
                                &cache_dir,
                                remote::RemoteCommand::Start,
                                self.session_name.as_deref(),
                            );
                        }
                        self.host_cache_dir = Some(cache_dir);
                    }
                    return RenderResponse::Nothing;
                }
                if let Some((session_id, result)) =
                    claude_sessions::handle_stats_result(exit_code, &stdout, &stderr, &context)
                {
                    let state = match result {
                        Ok(stats) => StatsState::Done(stats),
                        Err(e) => StatsState::Failed(e),
                    };
                    self.session_stats.insert(session_id, state);
                    return self.render_details();
                }
                if let Some(result) = usage::handle_result(&stdout, &stderr, &context, tasks::now())
                {
                    match result {
                        Ok(reading) => {
                            usage::save(&reading);
                            self.usage = Some(reading);
                            self.usage_error = None;
                            self.usage_check_started = None;
                            // tasks waiting for it may be able to run now
                            return self.check_tasks();
                        },
                        Err(e) => {
                            self.usage_error = Some(e);
                            return self.render_task_views();
                        },
                    }
                }
                if let Some(offset) = tasks::handle_offset_result(&stdout, &context) {
                    if offset.is_some() && offset != self.utc_offset {
                        self.utc_offset = offset;
                        return self.render_panels();
                    }
                    return RenderResponse::Nothing;
                }
                match settings::handle_detection_result(&stdout, &context) {
                    Some((detect, found)) => {
                        self.detected.insert(detect, found);
                        if detect == Detect::TaskManagers && self.launch_task_manager_when_detected
                        {
                            self.launch_task_manager_when_detected = false;
                            self.launch_task_manager();
                        }
                        self.render_panels()
                    },
                    None => RenderResponse::Nothing,
                }
            },
            Event::SystemStats(stats) => {
                let reported = meter_settings_of(&stats);
                if let Some((pending, ignored)) = self.pending_meter_settings.as_mut() {
                    if *pending == reported {
                        self.pending_meter_settings = None;
                    } else if *ignored < MAX_STALE_METER_REPORTS {
                        // sampled before our change reached the server - showing it would
                        // briefly undo the change on screen
                        *ignored += 1;
                        return RenderResponse::Nothing;
                    } else {
                        // the change did not take (eg. it was rejected), show what is in effect
                        self.pending_meter_settings = None;
                    }
                }
                let settings_changed = self
                    .meters
                    .as_ref()
                    .map_or(true, |known| meter_settings_of(known) != reported);
                self.meters = Some(stats);
                if settings_changed {
                    self.render_panels()
                } else {
                    RenderResponse::Nothing
                }
            },
            Event::ConfigWasWrittenToDisk => match self.status.take() {
                Some(Status::Saving(config)) => {
                    if let Some((key, value)) = self.saving.take() {
                        self.saved_values.insert(key, value);
                    }
                    self.status = Some(Status::Saved(config));
                    self.render_panels()
                },
                status => {
                    self.status = status;
                    RenderResponse::Nothing
                },
            },
            Event::FailedToWriteConfigToDisk(file_path) => match self.status.take() {
                Some(Status::Saving(config)) => {
                    let location = file_path.map(|p| format!(" at {}", p)).unwrap_or_default();
                    self.status = Some(Status::Error(format!(
                        "Applied '{}' to this session, but failed to write the config file{}",
                        config, location
                    )));
                    self.render_panels()
                },
                status => {
                    self.status = status;
                    RenderResponse::Nothing
                },
            },
            Event::TabUpdate(tab_info) => {
                // (the tab of the client this update is for: tabs can differ in size, eg. one a
                // phone views at its own size)
                if let Some(tab) = tab_info.iter().find(|tab| tab.active).or(tab_info.first()) {
                    self.tab_size = Some((tab.display_area_columns, tab.display_area_rows));
                }
                // each client gets its own update (they may be in different tabs)
                let client_id = context.client_id.unwrap_or_default();
                self.tabs.insert(client_id, tab_info);
                self.remember_focused_terminals();
                if self.track_runs() {
                    return self.render_panels();
                }
                self.render_picking(&[Picker::Tabs, Picker::Panes, Picker::TabPanes])
            },
            Event::PaneUpdate(pane_manifest) => {
                let docking_changed = update_docked_slots(&pane_manifest);
                self.ensure_usable_size(&pane_manifest);
                self.ensure_titles(&pane_manifest);
                self.notify_agent_turns(&pane_manifest);
                self.agent_status.update(&pane_manifest);
                self.pane_manifest = pane_manifest;
                self.remember_focused_terminals();
                let runs_changed = self.track_runs();
                let sessions_before = self.claude_sessions.clone();
                self.update_claude_sessions();
                let sessions_changed = self.claude_sessions != sessions_before;
                // (a pane of an AI task may have closed)
                self.send_ai_task_menu();
                if runs_changed || docking_changed {
                    return self.render_panels();
                }
                if sessions_changed {
                    return self.render_task_views();
                }
                self.render_picking(&[
                    Picker::Panes,
                    Picker::TabPanes,
                    Picker::Inbox,
                    Picker::Changes,
                    Picker::Status,
                ])
            },
            Event::PastedText(text) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    let pasted = paste(panel, &text);
                    if panel.view == View::Pick(Picker::Agents) {
                        state.request_agent_search(&panel.input);
                    }
                    pasted
                }),
                None => RenderResponse::Nothing,
            },
            Event::Timer(_) => self.handle_timer(),
            Event::SessionUpdate(sessions, resurrectable_sessions) => {
                self.sessions = sessions;
                self.resurrectable_sessions = resurrectable_sessions;
                self.render_picking(&[Picker::Sessions, Picker::Layouts])
            },
            _ => RenderResponse::Nothing,
        }
    }
}

impl State {
    /// Runs `f` with the panel of `slot_id` taken out of `self.panels`, so that it can be
    /// mutated alongside the shared state.
    fn with_panel(
        &mut self,
        slot_id: SlotId,
        f: impl FnOnce(&mut Self, &mut Panel) -> bool,
    ) -> RenderResponse {
        let Some(mut panel) = self.panels.remove(&slot_id) else {
            return RenderResponse::Nothing;
        };
        let should_render = f(self, &mut panel);
        self.panels.insert(slot_id, panel);
        if should_render {
            RenderResponse::Slots(vec![slot_id])
        } else {
            RenderResponse::Nothing
        }
    }
    /// Shows the palette: focuses its pane if it is already open, otherwise opens one at its final
    /// size and with its final title, so that nothing changes after it appears.
    ///
    /// Like `open_from_mode`, it leaves the mode the client is in for the base mode, so that eg.
    /// the keys of scroll mode reach the palette rather than scrolling.
    fn open(&mut self) {
        let return_mode = self.leave_mode(Some(self.input_mode));
        if let Some(slot_id) = self.undocked_panel() {
            focus_palette_pane(slot_id);
            if let Some(panel) = self.panels.get_mut(&slot_id) {
                if return_mode.is_some() {
                    panel.return_mode = return_mode;
                }
            }
            return;
        }
        self.pending_modes = (None, return_mode);
        self.open_pane(View::Palette, false);
    }
    /// Switches to the base mode if `from_mode` is another one, returning the mode to go back to
    /// when the palette is closed without doing anything. (Not the mode the palette itself
    /// locked, see `sync_editing_lock` and `start_capturing`.)
    fn leave_mode(&self, from_mode: Option<InputMode>) -> Option<InputMode> {
        let locked_by_palette = self.editing_lock || self.capturing_slot.is_some();
        let return_mode = from_mode.filter(|mode| *mode != self.base_mode && !locked_by_palette);
        if return_mode.is_some() {
            switch_to_input_mode(&self.base_mode);
        }
        return_mode
    }
    /// Shows the palette on a page (eg. its keybinding was pressed): in the open pane if there is
    /// one, otherwise in a new pane that closes when going back from that page.
    fn open_on(&mut self, view: View) -> RenderResponse {
        if let Some(slot_id) = self.undocked_panel() {
            focus_palette_pane(slot_id);
            if let Some(panel) = self.panels.get_mut(&slot_id) {
                if panel.view != view {
                    set_view(slot_id, panel, view);
                    panel.close_on_back = true;
                }
            }
            return RenderResponse::Slots(vec![slot_id]);
        }
        self.open_pane(view, true);
        RenderResponse::Nothing
    }
    /// Shows the palette on a page (see `open_on`) to a client that is in `from_mode`: leaving it
    /// for the base mode (the keys of eg. scroll mode would not reach the palette), to go back to
    /// it when the palette is closed without doing anything. `help_mode` limits the keybindings
    /// shown to that mode.
    fn open_from_mode(
        &mut self,
        view: View,
        help_mode: Option<InputMode>,
        from_mode: Option<InputMode>,
    ) -> RenderResponse {
        let return_mode = self.leave_mode(from_mode);
        match self.undocked_panel() {
            Some(slot_id) => {
                let response = self.open_on(view.clone());
                if let Some(panel) = self.panels.get_mut(&slot_id) {
                    if panel.view != view {
                        // (eg. the same menu)
                        set_view(slot_id, panel, view);
                    }
                    panel.help_mode = help_mode;
                    if return_mode.is_some() {
                        panel.return_mode = return_mode;
                    }
                }
                response
            },
            None => {
                self.pending_modes = (help_mode, return_mode);
                self.open_on(view)
            },
        }
    }
    /// The panel the palette's key shows: the first one that is not docked (a docked one is kept
    /// in view as it is, see `is_docked`).
    fn undocked_panel(&self) -> Option<SlotId> {
        self.panels
            .keys()
            .copied()
            .find(|slot_id| !is_docked(*slot_id))
    }
    /// Closes the pane of `panel`, going back to the mode the client was in when it opened.
    fn close_panel(&self, slot_id: SlotId, panel: &mut Panel) {
        if is_docked(slot_id) {
            return;
        }
        close(slot_id);
        if let Some(mode) = panel.return_mode.take() {
            switch_to_input_mode(&mode);
        }
    }
    fn open_pane(&mut self, view: View, close_on_back: bool) {
        let plugin = match RunPluginOrAlias::from_url(commands::PALETTE_URL, &None, None, None) {
            Ok(plugin) => plugin,
            Err(e) => {
                eprintln!("Failed to open the command palette: {}", e);
                return;
            },
        };
        let action = Action::NewFloatingPluginPane {
            plugin,
            pane_name: Some(title_of(&view).to_owned()),
            skip_cache: false,
            cwd: None,
            coordinates: self.palette_coordinates(),
            no_focus: false,
            tab_id: None,
        };
        self.pending_view = Some((view, close_on_back));
        run_action(action, BTreeMap::new());
    }
    /// For panes that show a lot (a task manager, yazi): most of the tab, and no smaller than what
    /// a task manager needs (if the tab is big enough), centered.
    fn large_pane_coordinates(&self) -> Option<FloatingPaneCoordinates> {
        // the size the task manager itself gets, plus the pane frame
        const MIN_TASK_MANAGER_COLUMNS: usize = 60 + 2;
        const MIN_TASK_MANAGER_ROWS: usize = 24 + 2;
        let (tab_columns, tab_rows) = self.tab_size.or_else(|| {
            let (tab, _pane) = get_focused_pane_info().ok()?;
            let tab = get_tab_info(tab)?;
            Some((tab.display_area_columns, tab.display_area_rows))
        })?;
        let width = (tab_columns * 9 / 10)
            .max(MIN_TASK_MANAGER_COLUMNS)
            .min(tab_columns);
        let height = (tab_rows * 9 / 10).max(MIN_TASK_MANAGER_ROWS).min(tab_rows);
        let x = tab_columns.saturating_sub(width) / 2;
        let y = tab_rows.saturating_sub(height) / 2;
        FloatingPaneCoordinates::new(
            Some(x.to_string()),
            Some(y.to_string()),
            Some(width.to_string()),
            Some(height.to_string()),
            None,
            None,
        )
    }
    /// Centered at half the size of the tab (like other floating panes), but no smaller than
    /// what the palette needs.
    fn palette_coordinates(&self) -> Option<FloatingPaneCoordinates> {
        // the background instance may not have received a TabUpdate yet (eg. right after the
        // session started), in which case we ask
        let (tab_columns, tab_rows) = self.tab_size.or_else(|| {
            let (tab, _pane) = get_focused_pane_info().ok()?;
            let tab = get_tab_info(tab)?;
            Some((tab.display_area_columns, tab.display_area_rows))
        })?;
        let width = (tab_columns / 2)
            .max(MIN_COLUMNS)
            .min(tab_columns.saturating_sub(2))
            .max(10);
        let height = (tab_rows / 2)
            .max(MIN_ROWS)
            .min(tab_rows.saturating_sub(2))
            .max(6);
        let x = tab_columns.saturating_sub(width) / 2;
        let y = tab_rows.saturating_sub(height) / 2;
        FloatingPaneCoordinates::new(
            Some(x.to_string()),
            Some(y.to_string()),
            Some(width.to_string()),
            Some(height.to_string()),
            None,
            Some(false),
        )
    }
    /// Renders the panels showing one of `pickers`, since what they list changed.
    fn render_picking(&self, pickers: &[Picker]) -> RenderResponse {
        let slots: Vec<SlotId> = self
            .panels
            .iter()
            .filter(|(_, panel)| matches!(panel.view, View::Pick(p) if pickers.contains(&p)))
            .map(|(slot_id, _)| *slot_id)
            .collect();
        if slots.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(slots)
        }
    }
    fn render_panels(&self) -> RenderResponse {
        if self.panels.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(self.panels.keys().copied().collect())
        }
    }
    /// Clicking an entry of a list selects it, clicking the selected one runs it (like Enter),
    /// and the wheel moves the selection (like the arrows).
    fn handle_mouse(&mut self, slot_id: SlotId, panel: &mut Panel, mouse: Mouse) -> bool {
        if panel.view == View::Bridge {
            let action = panel.bridge.handle_mouse(mouse, &self.bridge);
            self.do_bridge_action(slot_id, panel, action);
            return true;
        }
        let is_list = !panel.hits.is_empty()
            || panel.keys_shown.is_some()
            || matches!(panel.view, View::AgentPreview(_));
        match mouse {
            // (a section header of the "Agent status" page: folds it, or unfolds it)
            Mouse::LeftClick(line, _column)
                if panel.view == View::Pick(Picker::Status)
                    && panel.header_hits.iter().any(|(y, _)| *y as isize == line) =>
            {
                if let Some((_, key)) = panel
                    .header_hits
                    .iter()
                    .find(|(y, _)| *y as isize == line)
                    .cloned()
                {
                    if !self.agent_status_folded.remove(&key) {
                        self.agent_status_folded.insert(key);
                    }
                    panel.selected = 0;
                    panel.scroll_offset = 0;
                }
                true
            },
            Mouse::LeftClick(line, _column) => match panel.entry_at(line) {
                // (docked, one click goes to the agent: see the Enter of the Agents page)
                Some(index)
                    if is_docked(slot_id)
                        && matches!(
                            panel.view,
                            View::Pick(Picker::Agents | Picker::Status | Picker::Inbox)
                        ) =>
                {
                    panel.selected = index;
                    self.handle_key(slot_id, panel, KeyWithModifier::new(BareKey::Enter))
                },
                Some(index) if index == panel.selected => {
                    self.handle_key(slot_id, panel, KeyWithModifier::new(BareKey::Enter))
                },
                Some(index) => {
                    panel.selected = index;
                    true
                },
                None => false,
            },
            Mouse::ScrollUp(_) if is_list => {
                self.handle_key(slot_id, panel, KeyWithModifier::new(BareKey::Up))
            },
            Mouse::ScrollDown(_) if is_list => {
                self.handle_key(slot_id, panel, KeyWithModifier::new(BareKey::Down))
            },
            _ => false,
        }
    }
    fn handle_key(&mut self, slot_id: SlotId, panel: &mut Panel, key: KeyWithModifier) -> bool {
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let alt = key.has_modifiers(&[KeyModifier::Alt]);
        if !matches!(self.status, Some(Status::Saving(_))) {
            self.status = None;
        }
        // the keys of the page: the arrows scroll them, any other key closes them
        if let Some(scroll) = panel.keys_shown {
            panel.keys_shown = match key.bare_key {
                BareKey::Up if key.has_no_modifiers() => Some(scroll.saturating_sub(1)),
                BareKey::Down if key.has_no_modifiers() => Some(scroll + 1),
                _ => None,
            };
            return true;
        }
        if key.bare_key == BareKey::F(1)
            && key.has_no_modifiers()
            && !matches!(panel.view, View::CaptureKey(_))
        {
            panel.keys_shown = Some(0);
            return true;
        }
        if panel.view == View::Bridge {
            let action = panel.bridge.handle_key(&key, &self.bridge);
            self.do_bridge_action(slot_id, panel, action);
            return true;
        }
        if panel.view == View::Meters {
            if let Some(should_render) = self.handle_meters_key(panel, &key) {
                return should_render;
            }
        }
        if matches!(panel.view, View::TaskForm(_)) {
            return self.handle_task_form_key(slot_id, panel, &key);
        }
        if matches!(panel.view, View::SettingEditor(_)) {
            return self.handle_setting_editor_key(slot_id, panel, &key);
        }
        if let View::Menu(menu) = panel.view.clone() {
            return self.handle_menu_key(slot_id, panel, menu, &key);
        }
        if matches!(panel.view, View::AgentPreview(_)) {
            return self.handle_agent_preview_key(slot_id, panel, &key);
        }
        if let View::AgentFilters {
            row, back_selected, ..
        } = panel.view
        {
            return self.handle_agent_filters_key(slot_id, panel, row, back_selected, &key);
        }
        if let View::AgentDetails {
            agent,
            id,
            back_input,
            back_selected,
        } = panel.view.clone()
        {
            return self.handle_agent_details_key(
                slot_id,
                panel,
                &agent,
                &id,
                back_input,
                back_selected,
                &key,
            );
        }
        if let View::AgentDelete {
            conversations,
            back_input,
            back_selected,
        } = panel.view.clone()
        {
            let back = |panel: &mut Panel| {
                set_view(slot_id, panel, View::Pick(Picker::Agents));
                panel.input = back_input.clone();
                panel.input_after = 0;
                panel.selected = back_selected;
            };
            match key.bare_key {
                BareKey::Char('y') if key.has_no_modifiers() => {
                    if let Some(cache_dir) = &self.host_cache_dir {
                        let list: Vec<(String, String)> = conversations
                            .iter()
                            .map(|(agent, id, _)| (agent.clone(), id.clone()))
                            .collect();
                        agents::start_delete(cache_dir, &list);
                        self.status = Some(Status::Saving(format!(
                            "deleting {} conversation{}…",
                            list.len(),
                            if list.len() == 1 { "" } else { "s" }
                        )));
                    }
                    back(panel);
                },
                BareKey::Esc | BareKey::Char('n') if key.has_no_modifiers() => back(panel),
                BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => close(slot_id),
                _ => return false,
            }
            return true;
        }
        if matches!(
            panel.view,
            View::Pick(Picker::Agents) | View::Pick(Picker::Tasks)
        ) && key.bare_key == BareKey::Char('d')
            && alt
            && !ctrl
        {
            self.compact_lists = !self.compact_lists;
            agents::save_compact(self.compact_lists);
            panel.scroll_offset = 0;
            return true;
        }
        if panel.view == View::Pick(Picker::Agents) {
            match key.bare_key {
                BareKey::Tab if key.has_no_modifiers() => {
                    self.open_agent_filters(slot_id, panel);
                    return true;
                },
                BareKey::Char('a') if alt && !ctrl => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        self.toggle_agent_filter(panel, &entry, MenuAction::AgentOnlyAgent);
                    }
                    return true;
                },
                BareKey::Char('d') if ctrl && !alt => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        self.open_agent_details(slot_id, panel, &entry);
                    }
                    return true;
                },
                // docked, the page is for going to the agents: Enter goes there (or resumes
                // the conversation), Ctrl Enter shows its details
                BareKey::Enter if key.has_no_modifiers() && is_docked(slot_id) => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        self.do_agent_action(&entry, panel.client_id);
                    }
                    return true;
                },
                BareKey::Enter if ctrl && is_docked(slot_id) => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        self.open_agent_details(slot_id, panel, &entry);
                    }
                    return true;
                },
                BareKey::Enter if ctrl => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        close(slot_id);
                        self.do_agent_action(&entry, panel.client_id);
                    }
                    return true;
                },
                BareKey::Char('r') if ctrl => {
                    if let Some(entry) = self.selected_agent_entry(panel) {
                        close(slot_id);
                        self.resume_agent(&entry, panel.client_id);
                    }
                    return true;
                },
                BareKey::Char('s') if alt && !ctrl => {
                    self.change_agent_settings(panel, |s| s.titles_only = !s.titles_only);
                    return true;
                },
                BareKey::Char('z') if alt && !ctrl => {
                    self.change_agent_settings(panel, |s| s.fuzzy = !s.fuzzy);
                    return true;
                },
                // only the conversations in the folder of the one selected (again: all of them)
                BareKey::Char('w') if alt && !ctrl => {
                    match self.selected_agent_entry(panel) {
                        Some(entry) => {
                            self.toggle_agent_filter(panel, &entry, MenuAction::AgentOnlyFolder)
                        },
                        None => panel.agent_filters.folder = agents::FolderFilter::All,
                    }
                    return true;
                },
                _ => {},
            }
        }
        if let View::Details { of, selected } = panel.view.clone() {
            match key.bare_key {
                BareKey::Char('k') if ctrl && !alt => {
                    let of = MenuOf::Item(of);
                    self.open_menu(slot_id, panel, of);
                },
                BareKey::Esc => {
                    let picker = match of {
                        Target::Project(_) => Picker::Projects,
                        _ => Picker::Tasks,
                    };
                    set_view(slot_id, panel, View::Pick(picker));
                    panel.selected = selected;
                },
                BareKey::Char('c') if ctrl => close(slot_id),
                BareKey::Char('r') if key.has_no_modifiers() => self.add_up_stats(&of),
                BareKey::Enter if key.has_no_modifiers() => {
                    close(slot_id);
                    match of {
                        Target::Task(id) => match self.open_run_pane(id) {
                            Some(pane) => go_to(Target::Pane(PaneId::Terminal(pane))),
                            None => self.run_task_now(id),
                        },
                        Target::ClaudeSession(id) => {
                            let new_tab = false;
                            self.open_claude_session(&id, new_tab);
                        },
                        Target::Project(path) => open_project(&path, ProjectApp::Tab),
                        _ => {},
                    }
                },
                BareKey::Char(c) if ctrl => match (&of, ProjectApp::for_key(c)) {
                    (Target::Project(path), Some(app)) => {
                        close(slot_id);
                        open_project(path, app);
                    },
                    _ => return false,
                },
                _ => return false,
            }
            return true;
        }
        if panel.view == View::Pick(Picker::Changes) {
            // typing the message of a commit: Enter commits everything, Esc goes back
            if let Some(search) = panel.changes_commit.clone() {
                match key.bare_key {
                    BareKey::Enter if key.has_no_modifiers() => {
                        let message = panel.input.trim().to_owned();
                        if !message.is_empty() {
                            if let Some(repo) = self.git_changes.as_mut() {
                                repo.commit_status = Some(Ok("committing…".to_owned()));
                                changes::commit(&repo.folder, repo.root_folder(), &message);
                            }
                        }
                        panel.changes_commit = None;
                        panel.input = search;
                        return true;
                    },
                    BareKey::Esc => {
                        panel.changes_commit = None;
                        panel.input = search;
                        return true;
                    },
                    _ => {},
                }
            }
            match key.bare_key {
                BareKey::Char('c')
                    if key.has_only_modifiers(&[KeyModifier::Alt])
                        && panel.changes_commit.is_none() =>
                {
                    panel.changes_commit = Some(std::mem::take(&mut panel.input));
                    return true;
                },
                // the diff of the selected file in a pane of its own (a new file: the file)
                BareKey::Tab if key.has_no_modifiers() && panel.changes_commit.is_none() => {
                    let selected = self
                        .picker_matches(Picker::Changes, panel)
                        .get(panel.selected)
                        .map(|item| item.target.clone());
                    if let Some(Target::Change {
                        path,
                        root,
                        untracked,
                        ..
                    }) = selected
                    {
                        // (a docked page stays: see `close`)
                        close(slot_id);
                        if untracked {
                            changes::open_file(&path);
                        } else {
                            changes::open_diff(&root, &path);
                        }
                    }
                    return true;
                },
                // (while a diff is shown, it follows the selected file)
                BareKey::Up | BareKey::Down
                    if key.has_no_modifiers()
                        && panel.changes_commit.is_none()
                        && self
                            .git_changes
                            .as_ref()
                            .map_or(false, |repo| repo.open.is_some()) =>
                {
                    self.move_selection(panel, if key.bare_key == BareKey::Up { -1 } else { 1 });
                    self.open_selected_diff(panel, false);
                    return true;
                },
                BareKey::PageDown | BareKey::PageUp
                    if self
                        .git_changes
                        .as_ref()
                        .map_or(false, |repo| repo.open.is_some()) =>
                {
                    let step = 10;
                    panel.diff_scroll = if key.bare_key == BareKey::PageDown {
                        panel.diff_scroll + step
                    } else {
                        panel.diff_scroll.saturating_sub(step)
                    };
                    return true;
                },
                _ => {},
            }
            if let BareKey::Char('e') = key.bare_key {
                if key.has_only_modifiers(&[KeyModifier::Ctrl]) {
                    let selected = self
                        .picker_matches(Picker::Changes, panel)
                        .get(panel.selected)
                        .map(|item| item.target.clone());
                    if let Some(Target::Change {
                        path,
                        deleted: false,
                        ..
                    }) = selected
                    {
                        close(slot_id);
                        changes::open_file(&path);
                    }
                    return true;
                }
            }
        }
        if panel.view == View::Pick(Picker::Status) {
            // by what they need, or by tab
            if key.bare_key == BareKey::Char('g') && key.has_modifiers(&[KeyModifier::Alt]) {
                self.agent_status_grouping = match self.agent_status_grouping {
                    agent_status::Grouping::Priority => agent_status::Grouping::Tabs,
                    agent_status::Grouping::Tabs => agent_status::Grouping::Priority,
                };
                panel.selected = 0;
                panel.scroll_offset = 0;
                return true;
            }
            // folds (or unfolds) the section of the selected agent
            if key.bare_key == BareKey::Char('f') && key.has_modifiers(&[KeyModifier::Alt]) {
                if let Some(row) = self.agent_status_rows(panel).get(panel.selected) {
                    let key = row.group_key(self.agent_status_grouping);
                    self.agent_status_folded.insert(key);
                } else {
                    self.agent_status_folded.clear();
                }
                return true;
            }
            // unfolds them all
            if key.bare_key == BareKey::Char('u') && key.has_modifiers(&[KeyModifier::Alt]) {
                self.agent_status_folded.clear();
                return true;
            }
        }
        if panel.view == View::Pick(Picker::Projects) {
            match key.bare_key {
                BareKey::Tab if key.has_no_modifiers() => {
                    panel.project_sort = panel.project_sort.next();
                    panel.selected = 0;
                    panel.scroll_offset = 0;
                    return true;
                },
                BareKey::Char(c) if ctrl => {
                    if let Some(app) = ProjectApp::for_key(c) {
                        self.open_selected_project(slot_id, panel, app);
                        return true;
                    }
                },
                _ => {},
            }
        }
        match key.bare_key {
            // any modifiers: eg. Esc pressed while Alt is still held arrives as Alt Esc
            BareKey::Esc => match panel.view {
                View::Palette | View::Help => self.close_panel(slot_id, panel),
                View::Pick(_) if panel.close_on_back => self.close_panel(slot_id, panel),
                _ => set_view(slot_id, panel, View::Palette),
            },
            BareKey::Char('x') if ctrl => self.remove_selected(panel),
            BareKey::Char('c') if ctrl => self.close_panel(slot_id, panel),
            BareKey::Enter if key.has_no_modifiers() => self.run_selected(slot_id, panel),
            BareKey::Tab
                if panel.view == View::Pick(Picker::Tasks)
                    && (key.has_no_modifiers() || key.has_modifiers(&[KeyModifier::Shift])) =>
            {
                let step = if key.has_no_modifiers() { 1 } else { -1 };
                self.cycle_task_filter(panel, step);
            },
            BareKey::Tab if key.has_no_modifiers() => match panel.view {
                View::Palette => {
                    self.ensure_help_rows(None);
                    set_view(slot_id, panel, View::Help)
                },
                View::Help => set_view(slot_id, panel, View::Palette),
                View::Pick(picker) if picker.can_peek() => self.peek_selected(slot_id, panel),
                View::SettingValue(index) if SETTINGS[index].accepts_free_text() => {
                    // edit the selected value
                    if let Some(suggestion) = self
                        .setting_value_matches(index, &panel.input)
                        .get(panel.selected)
                    {
                        panel.input = suggestion.value.clone();
                        panel.input_after = 0;
                        panel.selected = 0;
                    }
                },
                _ => {},
            },
            BareKey::Char('k') if ctrl && alt => self.rebind_selected(slot_id, panel),
            BareKey::Char('k') if ctrl => self.open_selected_menu(slot_id, panel),
            BareKey::Char('e') if ctrl => self.edit_selected_task(slot_id, panel),
            BareKey::Char('d') if ctrl => self.show_selected_details(slot_id, panel),
            BareKey::Char('r') if ctrl => self.rerun_selected_task(slot_id, panel),
            BareKey::Up if key.has_no_modifiers() => self.move_selection(panel, -1),
            BareKey::Char('p') if ctrl => self.move_selection(panel, -1),
            BareKey::Down if key.has_no_modifiers() => self.move_selection(panel, 1),
            BareKey::Char('n') if ctrl => self.move_selection(panel, 1),
            BareKey::PageUp if key.has_no_modifiers() => self.move_selection(panel, -10),
            BareKey::PageDown if key.has_no_modifiers() => self.move_selection(panel, 10),
            BareKey::Backspace if key.has_no_modifiers() => edit_input(panel, TextEdit::backspace),
            BareKey::Delete if key.has_no_modifiers() => edit_input(panel, TextEdit::delete),
            BareKey::Char('u') if ctrl => {
                panel.input.clear();
                panel.input_after = 0;
                panel.selected = 0;
            },
            // (Ctrl Backspace too, which some terminals send as Ctrl h)
            BareKey::Char('w') | BareKey::Char('h') if ctrl => {
                edit_input(panel, TextEdit::delete_word)
            },
            BareKey::Backspace if ctrl || alt => edit_input(panel, TextEdit::delete_word),
            // the cursor: by a character, a word (Ctrl or Alt), to the start or the end
            BareKey::Left if ctrl || alt => edit_input(panel, TextEdit::word_left),
            BareKey::Right if ctrl || alt => edit_input(panel, TextEdit::word_right),
            BareKey::Left if key.has_no_modifiers() => edit_input(panel, TextEdit::left),
            BareKey::Right if key.has_no_modifiers() => edit_input(panel, TextEdit::right),
            BareKey::Home if key.has_no_modifiers() => edit_input(panel, TextEdit::to_start),
            BareKey::End if key.has_no_modifiers() => edit_input(panel, |e| e.end()),
            BareKey::Char(c)
                if key.has_no_modifiers() || key.has_modifiers(&[KeyModifier::Shift]) =>
            {
                edit_input(panel, |e| e.insert(c))
            },
            _ => return false,
        }
        true
    }
    fn move_selection(&self, panel: &mut Panel, delta: isize) {
        let len = match &panel.view {
            View::Palette => self.palette_matches(&panel.input).len(),
            View::Help => self.help_matches(&panel.input, panel.help_mode).len(),
            View::SettingValue(index) => self.setting_value_matches(*index, &panel.input).len(),
            View::CaptureKey(_)
            | View::RenameSession
            | View::TaskForm(_)
            | View::SettingEditor(_)
            | View::Details { .. }
            | View::Bridge
            | View::AgentPreview(_)
            | View::AgentFilters { .. }
            | View::AgentDetails { .. }
            | View::AgentDelete { .. }
            | View::Menu(_) => 0,
            View::Meters => MeterRow::COUNT,
            View::Pick(picker) => self.picker_matches(*picker, panel).len(),
        };
        if len == 0 {
            panel.selected = 0;
            return;
        }
        let new_selected = panel.selected as isize + delta;
        panel.selected = new_selected.clamp(0, len as isize - 1) as usize;
    }
    fn run_selected(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let actions = match &panel.view {
            View::Palette => {
                let Some(&index) = self.palette_matches(&panel.input).get(panel.selected) else {
                    return;
                };
                let command = &self.commands[index];
                match &command.kind {
                    CommandKind::ShowKeybindings => {
                        self.ensure_help_rows(None);
                        set_view(slot_id, panel, View::Help);
                        return;
                    },
                    CommandKind::EditSetting(setting_index) => {
                        let setting_index = *setting_index;
                        let setting = &SETTINGS[setting_index];
                        let current = self.current_value(setting.key);
                        if let SettingKind::TextWithDefault(default) = setting.kind {
                            let mut edit = TextEdit::new(current.as_deref().unwrap_or(default));
                            edit.to_start();
                            let editor = SettingEditor {
                                index: setting_index,
                                edit,
                                width: 1,
                            };
                            set_view(slot_id, panel, View::SettingEditor(editor));
                            return;
                        }
                        if let (SettingKind::Bool, Some(current)) = (&setting.kind, &current) {
                            let flipped = if current == "true" { "false" } else { "true" };
                            self.save_setting_in_place(setting_index, flipped);
                            return;
                        }
                        set_view(slot_id, panel, View::SettingValue(setting_index));
                        // start on the current value
                        if let Some(current) = current {
                            if let Some(position) = self
                                .setting_value_matches(setting_index, "")
                                .iter()
                                .position(|s| s.value == current)
                            {
                                panel.selected = position;
                            }
                        }
                        return;
                    },
                    CommandKind::ToggleSetting(key) => {
                        // (stays open, showing the new value)
                        let key = *key;
                        self.toggle_setting(key);
                        return;
                    },
                    CommandKind::ToggleMeter(meter) => {
                        let meter = *meter;
                        self.toggle_meter(meter);
                        return;
                    },
                    CommandKind::ConfigureMeters => {
                        set_view(slot_id, panel, View::Meters);
                        return;
                    },
                    CommandKind::LaunchTaskManager => {
                        close(slot_id);
                        self.launch_task_manager();
                        return;
                    },
                    CommandKind::ShowClaudeUsage => {
                        close(slot_id);
                        self.show_claude_usage();
                        return;
                    },
                    CommandKind::ShowStartupProfile => {
                        let client_id = panel.client_id;
                        close(slot_id);
                        self.show_startup_profile(client_id);
                        return;
                    },
                    CommandKind::OpenYazi => {
                        let client_id = panel.client_id;
                        close(slot_id);
                        self.open_yazi(client_id);
                        return;
                    },
                    CommandKind::OpenLazygit => {
                        let client_id = panel.client_id;
                        close(slot_id);
                        self.open_lazygit(client_id);
                        return;
                    },
                    CommandKind::Remote(remote::RemoteCommand::Status) => {
                        self.read_bridge_status();
                        set_view(slot_id, panel, View::Bridge);
                        panel.close_on_back = true;
                        return;
                    },
                    CommandKind::Remote(command) => {
                        let command = *command;
                        close(slot_id);
                        self.run_remote(command);
                        return;
                    },
                    CommandKind::RemoteSetting(setting) => {
                        // (stays open, showing the new value)
                        self.status = Some(match remote::toggle_setting(*setting) {
                            Ok(value) => {
                                let value = match value.as_str() {
                                    "on" => "Turned on".to_owned(),
                                    "off" => "Turned off".to_owned(),
                                    other => format!("Set to {}", other),
                                };
                                Status::Done(if setting.needs_restart() {
                                    format!("{} (a running bridge sees it once restarted)", value)
                                } else {
                                    value
                                })
                            },
                            Err(e) => Status::Error(e),
                        });
                        return;
                    },
                    CommandKind::Pick(picker) => {
                        let picker = *picker;
                        set_view(slot_id, panel, View::Pick(picker));
                        panel.close_on_back = false;
                        return;
                    },
                    CommandKind::NewTask => {
                        let cwd = self.default_task_cwd(panel.client_id);
                        set_view(
                            slot_id,
                            panel,
                            View::TaskForm(TaskForm::new("", cwd, false)),
                        );
                        return;
                    },
                    CommandKind::RenameSession => {
                        set_view(slot_id, panel, View::RenameSession);
                        // start on the current name, like renaming a tab starts on its name
                        panel.input = self.session_name.clone().unwrap_or_default();
                        panel.input_after = 0;
                        return;
                    },
                    CommandKind::ChangePaletteHotkey => {
                        let target = RebindTarget {
                            name: "Open command palette".to_owned(),
                            actions: self.open_palette_actions.clone(),
                        };
                        self.start_capturing(slot_id, panel, target);
                        return;
                    },
                    CommandKind::Actions(actions) => actions.clone(),
                }
            },
            View::Help => {
                let Some(&index) = self
                    .help_matches(&panel.input, panel.help_mode)
                    .get(panel.selected)
                else {
                    return;
                };
                self.help_rows[index].actions.clone()
            },
            View::SettingValue(index) => {
                let index = *index;
                if let Some(suggestion) = self
                    .setting_value_matches(index, &panel.input)
                    .get(panel.selected)
                {
                    let value = suggestion.value.clone();
                    self.save_setting(slot_id, panel, index, &value);
                }
                return;
            },
            View::RenameSession => {
                self.rename_session(slot_id, panel);
                return;
            },
            View::Pick(picker) => {
                let picker = *picker;
                let Some(item) = self
                    .picker_matches(picker, panel)
                    .get(panel.selected)
                    .cloned()
                else {
                    return;
                };
                match item.target {
                    Target::NewTask(prompt) => {
                        let cwd = self.default_task_cwd(panel.client_id);
                        set_view(
                            slot_id,
                            panel,
                            View::TaskForm(TaskForm::new(&prompt, cwd, true)),
                        );
                    },
                    Target::Task(id) => {
                        close(slot_id);
                        match self.open_run_pane(id) {
                            Some(pane) => go_to(Target::Pane(PaneId::Terminal(pane))),
                            None => self.run_task_now(id),
                        }
                    },
                    Target::ClaudeSession(id) => {
                        close(slot_id);
                        let new_tab = false;
                        self.open_claude_session(&id, new_tab);
                    },
                    Target::Agent { .. } => {
                        if let Some(entry) = self.selected_agent_entry(panel) {
                            self.open_agent_preview(slot_id, panel, &entry);
                        }
                    },
                    Target::Project(path) => {
                        close(slot_id);
                        open_project(&path, ProjectApp::Tab);
                    },
                    // (the diff in the page; Tab opens it in a pane)
                    Target::Change { .. } => self.toggle_inline_diff(panel),
                    target => {
                        // close first so that the palette does not stay behind in the tab we leave
                        close(slot_id);
                        go_to(target);
                    },
                }
                return;
            },
            View::CaptureKey(_)
            | View::Meters
            | View::Bridge
            | View::TaskForm(_)
            | View::SettingEditor(_)
            | View::Details { .. }
            | View::AgentPreview(_)
            | View::AgentFilters { .. }
            | View::AgentDetails { .. }
            | View::AgentDelete { .. }
            | View::Menu(_) => return,
        };
        // close first so that actions apply to the pane that was focused before we opened (and
        // in the mode it was in, eg. the keys of scroll mode)
        self.close_panel(slot_id, panel);
        for action in actions {
            run_action(action, BTreeMap::new());
        }
    }
    /// Ctrl k: the secondary menu of the selected entry, if it has one.
    fn open_selected_menu(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let of = match panel.view {
            View::Palette => self
                .palette_matches(&panel.input)
                .get(panel.selected)
                .map(|index| MenuOf::Command(*index)),
            View::Pick(picker) => self
                .picker_matches(picker, panel)
                .get(panel.selected)
                .map(|item| MenuOf::Item(item.target.clone())),
            _ => None,
        };
        let Some(of) = of else {
            return;
        };
        self.open_menu(slot_id, panel, of);
    }
    fn open_menu(&mut self, slot_id: SlotId, panel: &mut Panel, of: MenuOf) {
        if self.menu_entries(&of).is_empty() {
            self.status = Some(Status::Error("nothing more to do with it".to_owned()));
            return;
        }
        let menu = Menu {
            of,
            back: Box::new(panel.view.clone()),
            back_input: panel.input.clone(),
            back_selected: panel.selected,
        };
        set_view(slot_id, panel, View::Menu(menu));
    }
    /// The entries of a secondary menu: (what it does, the key that does it from the page).
    fn menu_entries(&self, of: &MenuOf) -> Vec<(String, &'static str, MenuAction)> {
        let entries = match of {
            MenuOf::Path(path_menu) => {
                return path_menu
                    .entries()
                    .into_iter()
                    .map(|(label, key, action)| (label, key, MenuAction::Path(action)))
                    .collect()
            },
            MenuOf::Command(_) => vec![
                ("Run", "Enter", MenuAction::Run),
                ("Bind to a key…", "Ctrl Alt k", MenuAction::Rebind),
            ],
            MenuOf::Item(Target::Project(_)) => vec![
                (
                    "Open in a new tab",
                    "Enter",
                    MenuAction::OpenProject(ProjectApp::Tab),
                ),
                (
                    "Open in VS Code",
                    "Ctrl r",
                    MenuAction::OpenProject(ProjectApp::Code),
                ),
                (
                    "Open in nvim",
                    "Ctrl e",
                    MenuAction::OpenProject(ProjectApp::Nvim),
                ),
                (
                    "Open in yazi",
                    "Ctrl y",
                    MenuAction::OpenProject(ProjectApp::Yazi),
                ),
                ("Details", "Ctrl d", MenuAction::ProjectDetails),
                ("Forget", "Ctrl x", MenuAction::ForgetProject),
            ],
            MenuOf::Item(Target::Agent { agent, id }) => {
                return self.agent_menu_entries(agent, id);
            },
            MenuOf::Item(_) => vec![],
        };
        entries
            .into_iter()
            .map(|(label, key, action)| (label.to_owned(), key, action))
            .collect()
    }
    /// Back to the page the menu was opened from, as it was.
    fn leave_menu(&self, slot_id: SlotId, panel: &mut Panel, menu: &Menu) {
        set_view(slot_id, panel, (*menu.back).clone());
        panel.input = menu.back_input.clone();
        panel.input_after = 0;
        panel.selected = menu.back_selected;
    }
    fn handle_menu_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        menu: Menu,
        key: &KeyWithModifier,
    ) -> bool {
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let len = self.menu_entries(&menu.of).len();
        let step = |panel: &mut Panel, delta: isize| {
            let selected = panel.selected as isize + delta;
            panel.selected = selected.clamp(0, len.saturating_sub(1) as isize) as usize;
        };
        match key.bare_key {
            // (a path's menu was opened on its own)
            BareKey::Esc if matches!(menu.of, MenuOf::Path(_)) => self.close_panel(slot_id, panel),
            BareKey::Esc => self.leave_menu(slot_id, panel, &menu),
            BareKey::Char('c') if ctrl => self.close_panel(slot_id, panel),
            BareKey::Up if key.has_no_modifiers() => step(panel, -1),
            BareKey::Char('p') if ctrl => step(panel, -1),
            BareKey::Down if key.has_no_modifiers() => step(panel, 1),
            BareKey::Char('n') if ctrl => step(panel, 1),
            BareKey::Enter if key.has_no_modifiers() => {
                let Some(action) = self
                    .menu_entries(&menu.of)
                    .get(panel.selected)
                    .map(|(_, _, action)| *action)
                else {
                    return false;
                };
                self.run_menu_action(slot_id, panel, menu, action);
            },
            // the key next to an entry
            BareKey::Char(c) if key.has_no_modifiers() => {
                let Some(action) = self
                    .menu_entries(&menu.of)
                    .iter()
                    .find(|(_, key, _)| key.len() == 1 && key.starts_with(c))
                    .map(|(_, _, action)| *action)
                else {
                    return false;
                };
                self.run_menu_action(slot_id, panel, menu, action);
            },
            _ => return false,
        }
        true
    }
    fn run_menu_action(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        menu: Menu,
        action: MenuAction,
    ) {
        let project = match &menu.of {
            MenuOf::Item(Target::Project(path)) => Some(path.clone()),
            _ => None,
        };
        if let MenuOf::Item(Target::Agent { agent, id }) = &menu.of {
            let Some(entry) = self.agent_entry(agent, id) else {
                return;
            };
            self.leave_menu(slot_id, panel, &menu);
            match action {
                MenuAction::AgentPreview => self.open_agent_preview(slot_id, panel, &entry),
                MenuAction::AgentDetails => self.open_agent_details(slot_id, panel, &entry),
                MenuAction::AgentOpenFolder => {
                    if let Some(cwd) = entry.cwd.clone() {
                        close(slot_id);
                        self.open_folder(&cwd);
                    }
                },
                MenuAction::AgentOpenTranscriptFolder => {
                    if let Some(folder) = entry.transcript_folder() {
                        close(slot_id);
                        self.open_folder(&folder);
                    }
                },
                MenuAction::AgentDelete => {
                    self.ask_to_delete_agents(slot_id, panel, std::slice::from_ref(&entry))
                },
                MenuAction::AgentDeleteShown => {
                    let shown = self.agent_entries(panel);
                    self.ask_to_delete_agents(slot_id, panel, &shown);
                },
                MenuAction::AgentMain => {
                    close(slot_id);
                    self.do_agent_action(&entry, panel.client_id);
                },
                MenuAction::AgentResume => {
                    close(slot_id);
                    self.resume_agent(&entry, panel.client_id);
                },
                MenuAction::AgentOnlyAgent | MenuAction::AgentOnlyFolder => {
                    self.toggle_agent_filter(panel, &entry, action)
                },
                _ => {},
            }
            return;
        }
        if let (MenuAction::Path(action), MenuOf::Path(path_menu)) = (action, &menu.of) {
            // (the mode stays the base mode, like after the keys of scroll mode that do these)
            close(slot_id);
            path_menu.run(action, self.large_pane_coordinates());
            return;
        }
        match (action, project) {
            // the command is selected again on the page it was on
            (MenuAction::Run, _) => {
                self.leave_menu(slot_id, panel, &menu);
                self.run_selected(slot_id, panel);
            },
            (MenuAction::Rebind, _) => {
                self.leave_menu(slot_id, panel, &menu);
                self.rebind_selected(slot_id, panel);
            },
            (MenuAction::OpenProject(app), Some(path)) => {
                close(slot_id);
                open_project(&path, app);
            },
            (MenuAction::ProjectDetails, Some(path)) => {
                let of = Target::Project(path);
                self.add_up_stats(&of);
                let selected = match *menu.back {
                    View::Details { selected, .. } => selected,
                    _ => menu.back_selected,
                };
                set_view(slot_id, panel, View::Details { of, selected });
            },
            (MenuAction::ForgetProject, Some(path)) => {
                match projects::forget(&path) {
                    Ok(projects) => self.projects = projects,
                    Err(e) => self.status = Some(Status::Error(e)),
                }
                set_view(slot_id, panel, View::Pick(Picker::Projects));
            },
            _ => {},
        }
    }
    fn render_menu(&self, panel: &mut Panel, menu: &Menu, rows: usize, cols: usize) {
        let name = match &menu.of {
            MenuOf::Command(index) => self.commands[*index].name.to_owned(),
            MenuOf::Item(Target::Project(path)) => self
                .projects
                .iter()
                .find(|p| &p.path == path)
                .map(|p| p.name().to_owned())
                .unwrap_or_else(|| path.clone()),
            MenuOf::Item(Target::Agent { agent, id }) => self
                .agent_entry(agent, id)
                .map(|e| e.title)
                .unwrap_or_default(),
            MenuOf::Item(_) => String::new(),
            MenuOf::Path(path_menu) => path_menu.name(),
        };
        let title = " More ";
        // (the end of a long path, which has its name)
        let name = truncate_start(&name, cols.saturating_sub(title.len() + 1));
        let header = format!("{} {}", title, name);
        let text = Text::from(truncate(&header, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let entries = self.menu_entries(&menu.of);
        panel.selected = panel.selected.min(entries.len().saturating_sub(1));
        let label_width = entries
            .iter()
            .map(|(label, _, _)| label.chars().count())
            .max()
            .unwrap_or(0);
        let height = rows.saturating_sub(3);
        clamp_scroll(panel, entries.len(), height);
        for (row, (label, key, _)) in entries
            .iter()
            .enumerate()
            .skip(panel.scroll_offset)
            .take(height)
        {
            let line = format!(" {:<label_width$}  {}", label, key);
            let line = format!("{:<cols$}", truncate(&line, cols));
            let key_start = 1 + label_width + 2;
            let mut text = Text::from(line.as_str())
                .dim_range(key_start..(key_start + key.chars().count()).min(cols));
            if row == panel.selected {
                text = text.selected();
            }
            let y = 2 + row - panel.scroll_offset;
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            panel.add_hit(y, 1, row);
        }
    }
    /// Ctrl Alt k on a command in the palette: choose a new key for it.
    fn rebind_selected(&mut self, slot_id: SlotId, panel: &mut Panel) {
        if panel.view != View::Palette {
            return;
        }
        let Some(&index) = self.palette_matches(&panel.input).get(panel.selected) else {
            return;
        };
        let command = &self.commands[index];
        let target = match (&command.kind, &self.command_actions[index]) {
            (CommandKind::ChangePaletteHotkey, _) => RebindTarget {
                name: "Open command palette".to_owned(),
                actions: self.open_palette_actions.clone(),
            },
            (_, Some(actions)) => RebindTarget {
                name: command.name.to_owned(),
                actions: actions.clone(),
            },
            (_, None) => {
                self.status = Some(Status::Error(format!(
                    "'{}' cannot be bound to a key",
                    command.name
                )));
                return;
            },
        };
        self.start_capturing(slot_id, panel, target);
    }
    fn start_capturing(&mut self, slot_id: SlotId, panel: &mut Panel, target: RebindTarget) {
        set_view(slot_id, panel, View::CaptureKey(target));
        // Intercepting only covers keys that zellij would otherwise send to the pane - bound keys
        // (eg. "Alt k") still run their actions. In locked mode nothing but the key that unlocks
        // is bound, so every other key ends up here.
        switch_to_input_mode(&InputMode::Locked);
        intercept_key_presses();
        self.capturing_slot = Some(slot_id);
    }
    fn stop_capturing(&mut self) {
        clear_key_presses_intercepts();
        switch_to_input_mode(&self.base_mode);
        self.capturing_slot = None;
    }
    fn handle_captured_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        key: KeyWithModifier,
    ) -> bool {
        let View::CaptureKey(target) = panel.view.clone() else {
            self.stop_capturing();
            return false;
        };
        match (key.bare_key, panel.captured_key.clone()) {
            (BareKey::Esc, _) => {
                self.stop_capturing();
                set_view(slot_id, panel, View::Palette);
            },
            (BareKey::Enter, Some(new_key)) if key.has_no_modifiers() => {
                self.stop_capturing();
                self.save_keybinding(&target, new_key);
                set_view(slot_id, panel, View::Palette);
            },
            // a plain Enter confirms - it would make a poor global hotkey anyway
            (BareKey::Enter, None) if key.has_no_modifiers() => return false,
            _ => panel.captured_key = Some(key),
        }
        true
    }
    /// Runs the first task manager found (see `settings::TASK_MANAGERS`) in a floating pane.
    fn launch_task_manager(&mut self) -> RenderResponse {
        let Some(found) = self.detected.get(&Detect::TaskManagers) else {
            self.launch_task_manager_when_detected = true;
            return RenderResponse::Nothing;
        };
        let preferred = self.current_value("task_manager");
        match settings::pick_task_manager(found, preferred.as_deref()) {
            Some(command) => {
                let action = Action::NewFloatingPane {
                    command: Some(RunCommandAction {
                        command: command.clone().into(),
                        // quitting the task manager closes its pane
                        hold_on_close: false,
                        ..Default::default()
                    }),
                    pane_name: Some(command),
                    coordinates: self.large_pane_coordinates(),
                    near_current_pane: false,
                    no_focus: false,
                    tab_id: None,
                };
                run_action(action, BTreeMap::new());
                RenderResponse::Nothing
            },
            None => {
                // the palette shows why nothing happened
                self.status = Some(Status::Error(match preferred.as_deref() {
                    None | Some("auto") => format!(
                        "No task manager found, install one of: {}",
                        settings::TASK_MANAGERS.join(", ")
                    ),
                    Some(preferred) => {
                        format!("{} (the task_manager setting) is not installed", preferred)
                    },
                }));
                self.open();
                self.render_panels()
            },
        }
    }
    /// Shows what Claude Code's `/usage` says (in print mode: no session, no request to the model)
    /// in a floating pane, until a key is pressed - which closes it. Print mode has no bars (only
    /// the interactive `/usage` draws them), so a bar is drawn under each "N% used" line, colored
    /// like the meters.
    fn show_claude_usage(&mut self) {
        // the platform is known once the cache folder was found (soon after the palette started)
        let windows = self
            .host_cache_dir
            .as_ref()
            .map_or(true, |cache_dir| cache_dir.windows);
        let (program, args) = if windows {
            (
                "powershell.exe",
                vec![
                    "-NoProfile".to_owned(),
                    "-Command".to_owned(),
                    // one line: PowerShell does not take a command with line breaks as an argument
                    r#"[Console]::OutputEncoding = [Text.Encoding]::UTF8;
claude -p /usage --no-session-persistence --settings '{\"disableAllHooks\":true}' | ForEach-Object {
    Write-Host $_;
    if ($_ -match ': (\d+)% used') {
        $p = [int]$Matches[1];
        $f = [math]::Min(50, [math]::Ceiling($p / 2));
        $c = if ($p -ge 90) { 'Red' } elseif ($p -ge 70) { 'Yellow' } else { 'Green' };
        Write-Host ('  ' + ([string][char]0x2588 * $f)) -ForegroundColor $c -NoNewline;
        Write-Host ([string][char]0x2591 * (50 - $f)) -ForegroundColor DarkGray;
    }
};
Write-Host '';
Write-Host 'Press any key to close' -NoNewline;
[void][Console]::ReadKey($true)"#
                        .lines()
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join(" "),
                ],
            )
        } else {
            (
                "sh",
                vec![
                    "-c".to_owned(),
                    r#"claude -p /usage --no-session-persistence --settings '{"disableAllHooks":true}' | awk '{ print }
match($0, /: [0-9]+% used/) {
    p = substr($0, RSTART + 2, RLENGTH - 8) + 0
    f = int((p + 1) / 2); if (f > 50) f = 50
    c = p >= 90 ? 31 : p >= 70 ? 33 : 32
    b = ""; for (i = 0; i < f; i++) b = b "█"
    e = ""; for (; i < 50; i++) e = e "░"
    printf "  \033[%dm%s\033[90m%s\033[0m\n", c, b, e
}'
printf '\nPress any key to close'
stty -icanon -echo min 1
dd bs=1 count=1 >/dev/null 2>&1"#
                        .to_owned(),
                ],
            )
        };
        let command = RunCommandAction {
            command: program.into(),
            args,
            hold_on_close: false,
            ..Default::default()
        };
        let action = Action::NewFloatingPane {
            command: Some(command),
            pane_name: Some("Claude usage".to_owned()),
            coordinates: self.large_pane_coordinates(),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
    }
    /// Shows `agy usage` in a large floating pane, with a bar for each limit (`agy` prints what
    /// is left of it: the bar shows what is used, like Claude's).
    fn show_antigravity_usage(&mut self) {
        let windows = self
            .host_cache_dir
            .as_ref()
            .map_or(true, |cache_dir| cache_dir.windows);
        let (program, args) = if windows {
            (
                "powershell.exe",
                vec![
                    "-NoProfile".to_owned(),
                    "-Command".to_owned(),
                    r#"[Console]::OutputEncoding = [Text.Encoding]::UTF8;
agy usage | ForEach-Object {
    $f = $_ -split "`t";
    if ($f.Count -ge 3 -and $f[2] -match '^(\d+)%') {
        $n = [int]$Matches[1];
        $p = if ($f[1] -match 'remaining') { 100 - $n } else { $n };
        Write-Host ('{0} - {1}: {2}% used' -f $f[0], ($f[1] -replace ' Remaining', ''), $p);
        if ($f.Count -ge 4 -and $f[3]) { Write-Host ('  resets ' + $f[3]) -ForegroundColor DarkGray };
        $b = [math]::Min(50, [math]::Ceiling($p / 2));
        $c = if ($p -ge 90) { 'Red' } elseif ($p -ge 70) { 'Yellow' } else { 'Green' };
        Write-Host ('  ' + ([string][char]0x2588 * $b)) -ForegroundColor $c -NoNewline;
        Write-Host ([string][char]0x2591 * (50 - $b)) -ForegroundColor DarkGray;
    } else { Write-Host $_ }
};
Write-Host '';
Write-Host 'Press any key to close' -NoNewline;
[void][Console]::ReadKey($true)"#
                        .lines()
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join(" "),
                ],
            )
        } else {
            (
                "sh",
                vec![
                    "-c".to_owned(),
                    r#"agy usage | awk -F '\t' 'NF >= 3 && $3 ~ /^[0-9]+%/ {
    n = $3 + 0; name = $2
    p = tolower(name) ~ /remaining/ ? 100 - n : n
    sub(/ Remaining/, "", name)
    printf "%s - %s: %d%% used\n", $1, name, p
    if ($4 != "") printf "  \033[90mresets %s\033[0m\n", $4
    f = int((p + 1) / 2); if (f > 50) f = 50
    c = p >= 90 ? 31 : p >= 70 ? 33 : 32
    b = ""; for (i = 0; i < f; i++) b = b "█"
    e = ""; for (; i < 50; i++) e = e "░"
    printf "  \033[%dm%s\033[90m%s\033[0m\n", c, b, e
    next
} { print }'
printf '\nPress any key to close'
stty -icanon -echo min 1
dd bs=1 count=1 >/dev/null 2>&1"#
                        .to_owned(),
                ],
            )
        };
        let command = RunCommandAction {
            command: program.into(),
            args,
            hold_on_close: false,
            ..Default::default()
        };
        let action = Action::NewFloatingPane {
            command: Some(command),
            pane_name: Some("Antigravity usage".to_owned()),
            coordinates: self.large_pane_coordinates(),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
    }
    /// Runs yazi in a large floating pane, in the working directory of the focused pane.
    /// Shows how long each step of starting this session took, in a large floating pane.
    fn show_startup_profile(&mut self, client_id: Option<ClientId>) {
        let cwd = PathBuf::from(self.default_task_cwd(client_id));
        let mut args = vec!["--startup-profile".to_owned()];
        if let Some(session_name) = &self.session_name {
            args.push(session_name.clone());
        }
        args.push("--wait".to_owned());
        self.open_in_large_pane("zellij", args, cwd);
    }
    fn open_yazi(&mut self, client_id: Option<ClientId>) {
        let cwd = PathBuf::from(self.default_task_cwd(client_id));
        let args = vec![cwd.display().to_string()];
        self.open_in_large_pane("yazi", args, cwd);
    }
    /// Runs nvim in a large floating pane, on the working directory of the focused pane.
    fn open_nvim(&mut self, client_id: Option<ClientId>) {
        let cwd = PathBuf::from(self.default_task_cwd(client_id));
        let args = vec![cwd.display().to_string()];
        self.open_in_large_pane("nvim", args, cwd);
    }
    /// Runs lazygit in a large floating pane, in the repository of the focused pane.
    fn open_lazygit(&mut self, client_id: Option<ClientId>) {
        let cwd = PathBuf::from(self.default_task_cwd(client_id));
        let args = vec!["-p".to_owned(), cwd.display().to_string()];
        self.open_in_large_pane("lazygit", args, cwd);
    }
    /// A "Zellij Remote" item: in a pane when it talks with the user, else in the background.
    fn bridge_panel_open(&self) -> bool {
        self.panels.values().any(|panel| panel.view == View::Bridge)
    }
    fn render_bridge_panels(&self) -> RenderResponse {
        let slots: Vec<SlotId> = self
            .panels
            .iter()
            .filter(|(_, panel)| panel.view == View::Bridge)
            .map(|(slot_id, _)| *slot_id)
            .collect();
        if slots.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(slots)
        }
    }
    /// Reads the bridge's status for the Zellij Remote panel (once at a time).
    fn read_bridge_status(&mut self) {
        if self.bridge_reading {
            return;
        }
        match &self.host_cache_dir {
            Some(cache_dir) => {
                self.bridge_reading = true;
                remote::read_status(cache_dir);
            },
            None => {
                self.bridge.error = Some("not ready yet, a moment".to_owned());
            },
        }
    }
    /// Does what the Zellij Remote panel asks.
    fn do_bridge_action(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        action: Option<bridge_panel::Action>,
    ) {
        use bridge_panel::Action;
        let Some(action) = action else {
            return;
        };
        if action == Action::Close {
            if panel.close_on_back {
                self.close_panel(slot_id, panel);
            } else {
                set_view(slot_id, panel, View::Palette);
            }
            return;
        }
        let Some(cache_dir) = self.host_cache_dir.clone() else {
            self.bridge.notice = Some((
                "Zellij Remote: not ready yet, try again in a moment".to_owned(),
                true,
            ));
            return;
        };
        self.bridge.notice = None;
        let session = self.session_name.clone();
        match action {
            Action::Start => {
                self.bridge.busy = Some("Starting the bridge…".to_owned());
                remote::run_in_background(
                    &cache_dir,
                    remote::RemoteCommand::Start,
                    session.as_deref(),
                );
            },
            Action::Stop => {
                self.bridge.busy = Some("Stopping the bridge…".to_owned());
                remote::run_in_background(&cache_dir, remote::RemoteCommand::Stop, None);
            },
            Action::Restart => {
                self.bridge.busy = Some("Restarting the bridge…".to_owned());
                self.bridge_restart = true;
                remote::run_in_background(&cache_dir, remote::RemoteCommand::Stop, None);
            },
            Action::Refresh => self.read_bridge_status(),
            Action::Setup => self.run_remote(remote::RemoteCommand::Setup),
            Action::Pair => self.run_remote(remote::RemoteCommand::Pair),
            Action::Disconnect(id) => {
                self.bridge.busy = Some("Disconnecting…".to_owned());
                remote::run_on_device(&cache_dir, "disconnect", &id);
            },
            Action::Unpair(id) => {
                self.bridge.busy = Some("Unpairing…".to_owned());
                remote::run_on_device(&cache_dir, "revoke", &id);
            },
            Action::Toggle(setting) => match remote::toggle_setting(setting) {
                // (no notice: the toggle itself shows its new value)
                Ok(_) => {
                    if setting.needs_restart() && self.bridge.running() {
                        self.bridge.restart_needed = true;
                    }
                },
                Err(error) => self.bridge.notice = Some((error, true)),
            },
            Action::Close => {},
        }
    }
    /// What a bridge command came to, for the Zellij Remote panel; returns whether it was one the
    /// panel ran (then it alone tells, rather than the palette's status line or a status pane).
    fn bridge_outcome(&mut self, command: Option<&str>, outcome: &remote::Outcome) -> bool {
        if self.bridge.busy.is_none() {
            return false;
        }
        let command = command.unwrap_or("");
        if !matches!(command, "start" | "stop" | "disconnect" | "revoke") {
            return false;
        }
        if self.bridge_restart && command == "stop" {
            self.bridge_restart = false;
            if let Some(cache_dir) = self.host_cache_dir.clone() {
                remote::run_in_background(
                    &cache_dir,
                    remote::RemoteCommand::Start,
                    self.session_name.as_deref(),
                );
                return true;
            }
        }
        self.bridge_restart = false;
        self.bridge.busy = None;
        self.bridge.notice = Some(match outcome {
            remote::Outcome::Done(message) => {
                (message.lines().last().unwrap_or("").to_owned(), false)
            },
            remote::Outcome::Failed(error) => (error.clone(), true),
            remote::Outcome::Open(_) => return false,
        });
        if command == "start" {
            self.bridge.restart_needed = false;
        }
        self.read_bridge_status();
        true
    }
    fn run_remote(&mut self, command: remote::RemoteCommand) {
        let Some(cache_dir) = self.host_cache_dir.clone() else {
            self.status = Some(Status::Error(
                "Zellij Remote: not ready yet, try again in a moment".to_owned(),
            ));
            return;
        };
        if command.is_interactive() {
            // (checked first: a pane whose command fails closes before its error can be read)
            remote::check_then(&cache_dir, command);
        } else {
            // (start and stop then show the status, as it is after them)
            remote::run_then_show_status(&cache_dir, command, self.session_name.as_deref());
        }
    }
    fn open_remote_pane(&mut self, command: remote::RemoteCommand) {
        let Some(cache_dir) = self.host_cache_dir.clone() else {
            return;
        };
        let cwd = PathBuf::from(&cache_dir.path);
        self.open_in_large_pane("zellij", remote::args(&cache_dir, command), cwd);
        if matches!(
            command,
            remote::RemoteCommand::Setup | remote::RemoteCommand::Pair
        ) {
            self.start_bridge_once_set_up = true;
            self.start_bridge_if_set_up();
        }
    }
    /// Starts the bridge for the setup or pairing opened in a pane, once Zellij Remote is set up
    /// (checked again with the tasks, while it is not).
    fn start_bridge_if_set_up(&mut self) {
        if !self.start_bridge_once_set_up || !remote::is_set_up() {
            return;
        }
        if let Some(cache_dir) = &self.host_cache_dir {
            self.start_bridge_once_set_up = false;
            remote::run_in_background(
                cache_dir,
                remote::RemoteCommand::Start,
                self.session_name.as_deref(),
            );
        }
    }
    fn open_in_large_pane(&self, program: &str, args: Vec<String>, cwd: PathBuf) {
        let command = RunCommandAction {
            command: program.into(),
            args,
            cwd: Some(cwd),
            // quitting the program closes its pane
            hold_on_close: false,
            ..Default::default()
        };
        let action = Action::NewFloatingPane {
            command: Some(command),
            pane_name: Some(program.to_owned()),
            coordinates: self.large_pane_coordinates(),
            near_current_pane: false,
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
    }
    fn rename_session(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let new_name = panel.input.trim();
        if new_name.is_empty() {
            self.status = Some(Status::Error("session name cannot be empty".to_owned()));
            return;
        }
        if new_name.contains('/') {
            self.status = Some(Status::Error("session name cannot contain '/'".to_owned()));
            return;
        }
        if self.session_name.as_deref() != Some(new_name) {
            rename_session(new_name);
        }
        close(slot_id);
    }
    fn save_keybinding(&mut self, target: &RebindTarget, new_key: KeyWithModifier) {
        let (keys_to_unbind, keys_to_bind) =
            plan_rebind(&self.keybinds, self.base_mode, &target.actions, &new_key);
        let write_config_to_disk = true;
        rebind_keys(keys_to_unbind, keys_to_bind, write_config_to_disk);
        self.status = Some(Status::Saving(format!("{} = {}", target.name, new_key)));
    }
    fn save_setting(&mut self, slot_id: SlotId, panel: &mut Panel, index: usize, value: &str) {
        if self.save_setting_in_place(index, value) {
            set_view(slot_id, panel, View::Palette);
        }
    }
    /// Applies the setting to the session and writes it into the config file (only that line,
    /// the rest of the file stays as it is). Returns whether the value was valid.
    fn save_setting_in_place(&mut self, index: usize, value: &str) -> bool {
        let setting = &SETTINGS[index];
        match setting.to_config(value) {
            Ok(config) => {
                let save_configuration_file = true;
                reconfigure(config.clone(), save_configuration_file);
                self.unconfirmed_values
                    .insert(setting.key.to_owned(), value.trim().to_owned());
                self.saving = Some((setting.key.to_owned(), value.trim().to_owned()));
                self.status = Some(Status::Saving(config));
                true
            },
            Err(e) => {
                self.status = Some(Status::Error(e));
                false
            },
        }
    }
    /// Switches a setting on or off, or one with a choice of values between its first two (eg.
    /// the bottom bar style between "default" and "hidden").
    fn toggle_setting(&mut self, key: &str) {
        let Some(index) = SETTINGS.iter().position(|s| s.key == key) else {
            return;
        };
        let current = self.current_value(key);
        let value = match SETTINGS[index].kind {
            // (on until known to be off: compact tabs, the one toggled this way, are on by
            // default)
            SettingKind::Bool if current.as_deref() == Some("false") => "true",
            SettingKind::Bool => "false",
            SettingKind::Choice(&[first, second, ..]) if current.as_deref() == Some(second) => {
                first
            },
            SettingKind::Choice(&[_, second, ..]) => second,
            _ => return,
        };
        self.save_setting_in_place(index, value);
    }
    fn toggle_meter(&mut self, meter: SystemMeter) {
        let mut meters = self
            .meters
            .as_ref()
            .map(|stats| stats.meters.clone())
            .unwrap_or_default();
        match meters.iter().position(|m| *m == meter) {
            Some(position) => {
                meters.remove(position);
            },
            None => meters.push(meter),
        }
        self.save_meters(meters);
    }
    /// Moves a shown meter `step` places towards the end (or the start, when negative).
    fn move_meter(&mut self, meter: SystemMeter, step: isize) {
        let mut meters = self.meter_settings().0;
        let Some(from) = meters.iter().position(|m| *m == meter) else {
            return;
        };
        let to = (from as isize + step).clamp(0, meters.len() as isize - 1) as usize;
        if to != from {
            let meter = meters.remove(from);
            meters.insert(to, meter);
            self.save_meters(meters);
        }
    }
    fn save_meters(&mut self, meters: Vec<SystemMeter>) {
        let value = meters
            .iter()
            .map(|m| m.name())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(index) = SETTINGS.iter().position(|s| s.key == "system_meters") {
            if self.save_setting_in_place(index, &value) {
                // show the new state right away rather than when the server reports it
                if let Some(stats) = self.meters.as_mut() {
                    stats.meters = meters;
                } else {
                    self.meters = Some(SystemStats {
                        meters,
                        ..Default::default()
                    });
                }
                self.expect_meter_settings();
            }
        }
    }
    /// The current value of a setting, when the palette can know it.
    fn current_value(&self, key: &str) -> Option<String> {
        if let Some(value) = self.unconfirmed_values.get(key) {
            return Some(value.clone());
        }
        self.session_value(key)
            .or_else(|| self.saved_values.get(key).cloned())
    }
    /// The value of a setting as the session last reported it.
    fn session_value(&self, key: &str) -> Option<String> {
        match key {
            "default_shell" => self.current_shell.clone(),
            "system_meters" => self.meters.as_ref().map(|stats| {
                stats
                    .meters
                    .iter()
                    .map(|m| m.name())
                    .collect::<Vec<_>>()
                    .join(" ")
            }),
            "system_meters_position" => self
                .meters
                .as_ref()
                .map(|stats| stats.position.name().to_owned()),
            "system_meters_style" => self
                .meters
                .as_ref()
                .map(|stats| stats.style.name().to_owned()),
            "system_meters_labels" => self
                .meters
                .as_ref()
                .map(|stats| stats.labels.name().to_owned()),
            "system_meters_hide_from" => self
                .meters
                .as_ref()
                .map(|stats| stats.hide_from.name().to_owned()),
            "top_bar_style" => self.top_bar_style.map(|style| style.name().to_owned()),
            "compact_tabs" => self.compact_tabs.map(|compact| compact.to_string()),
            "task_manager" => self.task_manager.clone(),
            "bottom_bar_style" => self.bottom_bar_style.map(|style| style.name().to_owned()),
            "shell_integration" => self.shell_integration.map(|enabled| enabled.to_string()),
            "shell_integration_args" => self.shell_integration_args.clone(),
            "git_tracking" => self.git_tracking.map(|enabled| enabled.to_string()),
            "lock_indicator" => self.lock_indicator.clone(),
            "ai_notifications" => self.ai_notifications.clone(),
            "notification_duration" => self.notification_duration.clone(),
            "ai_notifications_focused_pane" => self
                .ai_notifications_focused_pane
                .map(|enabled| enabled.to_string()),
            "sticky_pinned_panes" => self.sticky_pinned_panes.map(|enabled| enabled.to_string()),
            _ => None,
        }
    }
    /// What the palette shows on the right of a command that has no keybinding: the value of a
    /// setting, or whether a meter is on.
    fn command_value(&self, command: &Command) -> Option<String> {
        match &command.kind {
            CommandKind::RemoteSetting(setting) => remote::setting(*setting),
            CommandKind::ConfigureMeters => {
                let meters = self.current_value("system_meters").unwrap_or_default();
                Some(if meters.is_empty() {
                    "off".to_owned()
                } else {
                    meters
                })
            },
            CommandKind::EditSetting(index) => {
                let setting = &SETTINGS[*index];
                self.current_value(setting.key)
                    .map(|value| match setting.kind {
                        SettingKind::Bool if value == "true" => "on".to_owned(),
                        SettingKind::Bool if value == "false" => "off".to_owned(),
                        SettingKind::Choice(_)
                            if settings::choice_detail(setting.key, &value).is_some() =>
                        {
                            settings::choice_detail(setting.key, &value)
                                .unwrap_or_default()
                                .to_owned()
                        },
                        _ if value.is_empty() => "off".to_owned(),
                        // on one row, however many lines it has
                        _ => value.split_whitespace().collect::<Vec<_>>().join(" "),
                    })
            },
            CommandKind::RenameSession => self.session_name.clone(),
            CommandKind::ToggleMeter(meter) => Some(
                if self
                    .meters
                    .as_ref()
                    .map_or(false, |stats| stats.meters.contains(meter))
                {
                    "on"
                } else {
                    "off"
                }
                .to_owned(),
            ),
            CommandKind::ToggleSetting(key) => self.current_value(key),
            _ => None,
        }
    }
    /// The values offered for a setting, filtered by what was typed. When the setting takes free
    /// text, what was typed is offered first so that any value can be used.
    fn setting_value_matches(&self, index: usize, input: &str) -> Vec<Suggestion> {
        let setting = &SETTINGS[index];
        let mut suggestions = setting.suggestions(&self.detected);
        if setting.accepts_free_text() {
            if let Some(current) = self.current_value(setting.key) {
                match suggestions.iter_mut().find(|s| s.value == current) {
                    Some(suggestion) if suggestion.detail.is_empty() => {
                        suggestion.detail = "current".to_owned()
                    },
                    Some(suggestion) => suggestion.detail.push_str(", current"),
                    None if !current.is_empty() => suggestions.insert(
                        0,
                        Suggestion {
                            value: current,
                            detail: "current".to_owned(),
                        },
                    ),
                    None => {},
                }
            }
        }
        let typed = input.trim();
        let words = query_words(typed);
        let mut matches: Vec<Suggestion> = suggestions
            .iter()
            .filter(|s| {
                let haystack = format!("{} {}", s.value, s.detail).to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .cloned()
            .collect();
        let typed_is_suggestion = suggestions.iter().any(|s| s.value == typed);
        if setting.accepts_free_text() && !typed.is_empty() && !typed_is_suggestion {
            matches.insert(
                0,
                Suggestion {
                    value: typed.to_owned(),
                    detail: "use as typed".to_owned(),
                },
            );
        }
        matches
    }
    fn update_keybind_descriptions(&mut self) {
        let keybinds = &self.keybinds;
        let base_mode = self.base_mode;
        self.command_keys = self
            .command_actions
            .iter()
            .map(|actions| {
                actions
                    .as_ref()
                    .and_then(|actions| find_key_sequence(keybinds, base_mode, actions))
            })
            .collect();
        self.help_rows_are_stale = true;
        let shown_modes: Vec<Option<InputMode>> = self
            .panels
            .values()
            .filter(|panel| panel.view == View::Help)
            .map(|panel| panel.help_mode)
            .collect();
        if let Some(first) = shown_modes.first() {
            let mode = if shown_modes.iter().all(|mode| mode == first) {
                *first
            } else {
                None
            };
            self.ensure_help_rows(mode);
        }
    }
    /// Builds the keybinding help of `mode` (or of all modes) if it is not built yet.
    fn ensure_help_rows(&mut self, mode: Option<InputMode>) {
        let is_built = !self.help_rows_are_stale
            && (self.help_rows_mode.is_none() || self.help_rows_mode == mode);
        if !is_built {
            self.help_rows = self.build_help_rows(mode);
            self.help_rows_mode = mode;
            self.help_rows_are_stale = false;
        }
    }
    fn build_help_rows(&self, mode: Option<InputMode>) -> Vec<HelpRow> {
        let base_mode = self.base_mode;
        let modes: Vec<InputMode> = match mode {
            // (all of them take seconds to describe)
            Some(mode) => vec![mode],
            None => std::iter::once(base_mode)
                .chain(MODE_ORDER.iter().copied().filter(|m| *m != base_mode))
                .collect(),
        };
        let mut rows = vec![];
        for mode in modes {
            let Some((_, binds)) = self.keybinds.iter().find(|(m, _)| *m == mode) else {
                continue;
            };
            // group keys that trigger identical actions (eg. "h" and "Left")
            let mut grouped: Vec<(Vec<String>, &Vec<Action>)> = vec![];
            for (key, actions) in binds {
                if actions.is_empty() {
                    continue;
                }
                match grouped.iter_mut().find(|(_, a)| *a == actions) {
                    Some((keys, _)) => keys.push(key.to_string()),
                    None => grouped.push((vec![key.to_string()], actions)),
                }
            }
            for (keys, actions) in grouped {
                rows.push(HelpRow {
                    mode,
                    keys: keys.join(" / "),
                    description: self.describe_actions(actions),
                    actions: actions.clone(),
                });
            }
        }
        rows
    }
    fn describe_actions(&self, actions: &[Action]) -> String {
        let without_mode_reset = strip_mode_reset(actions, self.base_mode);
        if actions_match(&without_mode_reset, &self.open_palette_actions) {
            return "Open command palette".to_owned();
        }
        for (command, command_actions) in self.commands.iter().zip(&self.command_actions) {
            match command_actions {
                Some(command_actions) if actions_match(&without_mode_reset, command_actions) => {
                    return command.name.to_owned();
                },
                _ => {},
            }
        }
        actions
            .iter()
            .map(|action| match action {
                Action::SwitchToMode { input_mode } => format!("Switch to {:?} mode", input_mode),
                action => action
                    .to_kdl()
                    .map(|node| {
                        node.to_string()
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_else(|| format!("{:?}", action)),
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
    /// What `key` currently does in the base mode, if anything.
    fn current_binding(&self, key: &KeyWithModifier) -> Option<String> {
        self.keybinds
            .iter()
            .find(|(mode, _)| *mode == self.base_mode)
            .and_then(|(_, binds)| binds.iter().find(|(bound_key, _)| bound_key == key))
            .map(|(_, actions)| self.describe_actions(actions))
    }
    fn palette_matches(&self, input: &str) -> Vec<usize> {
        let words = query_words(input);
        let mut matches: Vec<usize> = self
            .commands
            .iter()
            .enumerate()
            .filter(|(i, command)| {
                let haystack = format!(
                    "{} {} {}",
                    command.name,
                    command.category,
                    self.command_keys[*i].as_deref().unwrap_or("")
                )
                .to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        // best matches first, keeping the listed order otherwise (the sort is stable)
        matches.sort_by_key(|i| std::cmp::Reverse(match_score(self.commands[*i].name, input)));
        matches
    }
    fn help_matches(&self, input: &str, mode: Option<InputMode>) -> Vec<usize> {
        let words = query_words(input);
        self.help_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| mode.map_or(true, |mode| row.mode == mode))
            .filter(|(_, row)| {
                let haystack =
                    format!("{:?} {} {}", row.mode, row.keys, row.description).to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect()
    }
    fn render_panel(&self, panel: &mut Panel, rows: usize, cols: usize) {
        panel.hits.clear();
        panel.header_hits.clear();
        if let View::CaptureKey(target) = &panel.view {
            self.render_capture(panel, target, rows, cols);
            return;
        }
        if panel.keys_shown.is_some() {
            render_page_keys(panel, rows, cols);
            return;
        }
        if panel.view == View::Bridge {
            panel.bridge.render(&self.bridge, rows, cols);
            return;
        }
        if panel.view == View::Meters {
            self.render_meters(panel, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::TaskForm(form) = &mut panel.view {
            self.render_task_form(form, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::SettingEditor(editor) = &mut panel.view {
            self.render_setting_editor(editor, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::Details { of, .. } = &panel.view {
            self.render_details_view(of, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::Menu(menu) = panel.view.clone() {
            self.render_menu(panel, &menu, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::AgentPreview(_) = &panel.view {
            self.render_agent_preview(panel, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::AgentFilters { row, .. } = panel.view {
            self.render_agent_filters(panel, row, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::AgentDetails { agent, id, .. } = panel.view.clone() {
            self.render_agent_details(&agent, &id, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::AgentDelete { conversations, .. } = panel.view.clone() {
            self.render_agent_delete(&conversations, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        self.render_header(panel, cols);
        render_input(panel, cols);
        let list_height = rows.saturating_sub(4);
        match panel.view.clone() {
            View::Palette => self.render_palette(panel, list_height, cols),
            View::Help => self.render_help(panel, list_height, cols),
            View::SettingValue(index) => {
                self.render_setting_values(panel, index, list_height, cols)
            },
            View::RenameSession => {
                let text = Text::from(truncate(
                    " <Enter> renames the session (shown in the top bar and session list)",
                    cols,
                ))
                .dim_all();
                print_text_with_coordinates(text, 0, 2, Some(cols), None);
            },
            View::Pick(Picker::Agents) => self.render_agents(panel, list_height, cols),
            View::Pick(Picker::Status) => self.render_agent_status(panel, list_height, cols),
            View::Pick(Picker::Changes) => self.render_changes(panel, list_height, cols),
            View::Pick(picker) => self.render_picker(panel, picker, list_height, cols),
            View::CaptureKey(_)
            | View::Meters
            | View::Bridge
            | View::TaskForm(_)
            | View::SettingEditor(_)
            | View::Details { .. }
            | View::AgentPreview(_)
            | View::AgentFilters { .. }
            | View::AgentDetails { .. }
            | View::AgentDelete { .. }
            | View::Menu(_) => {},
        }
        self.render_footer(panel, rows, cols);
    }
    fn render_header(&self, panel: &Panel, cols: usize) {
        if let View::SettingValue(index) = panel.view {
            self.render_setting_header(index, cols);
            return;
        }
        if panel.view == View::Pick(Picker::Tasks) {
            self.render_tasks_header(panel, cols);
            return;
        }
        if panel.view == View::Pick(Picker::Projects) {
            self.render_projects_header(panel, cols);
            return;
        }
        if panel.view == View::Pick(Picker::Agents) {
            self.render_agents_header(panel, cols);
            return;
        }
        if panel.view == View::Pick(Picker::Changes) {
            self.render_changes_header(cols);
            return;
        }
        if panel.view == View::Pick(Picker::Status) {
            self.render_agent_status_header(panel, cols);
            return;
        }
        if let View::Pick(picker) = panel.view {
            let title = format!(" {} ", picker.title());
            let count = self.picker_items(picker, panel).len();
            let mut line = format!("{} {} {}", title, count, picker.noun());
            if picker == Picker::Sessions {
                if let Some(name) = &self.session_name {
                    line.push_str(&format!(" · current: {}", name));
                }
            }
            let text = Text::from(truncate(&line, cols))
                .color_range(2, 0..title.len())
                .dim_range(title.len()..);
            print_text_with_coordinates(text, 0, 0, Some(cols), None);
            return;
        }
        if panel.view == View::RenameSession {
            let title = " Rename session ";
            let line = match &self.session_name {
                Some(name) => format!("{} current: {}", title, name),
                None => title.to_owned(),
            };
            let text = Text::from(truncate(&line, cols))
                .color_range(2, 0..title.len())
                .dim_range(title.len()..);
            print_text_with_coordinates(text, 0, 0, Some(cols), None);
            return;
        }
        let commands = " Commands ";
        let keybindings = " Keybindings ";
        let hint = "  <Tab> switch";
        let line = format!("{}{}{}", commands, keybindings, hint);
        let palette_tab = 0..commands.len();
        let help_tab = commands.len()..commands.len() + keybindings.len();
        let (active, inactive) = match panel.view {
            View::Help => (help_tab, palette_tab),
            _ => (palette_tab, help_tab),
        };
        let text = Text::from(truncate(&line, cols))
            .color_range(2, active)
            .dim_range(inactive)
            .dim_range(commands.len() + keybindings.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// The filters of the task list (<Tab> goes through them): all tasks, then the states that
    /// some are in, with how many. (The title is in the pane frame already.)
    fn render_tasks_header(&self, panel: &Panel, cols: usize) {
        let items = self.ai_task_items();
        let mut line = String::new();
        let mut selected = 0..0;
        let mut filters = vec![(None, "All", items.len())];
        for state in TaskState::ALL {
            let count = items.iter().filter(|(s, _)| *s == state).count();
            if count > 0 || panel.task_filter == Some(state) {
                filters.push((Some(state), state.label(), count));
            }
        }
        for (filter, label, count) in filters {
            let tab = format!(" {} {} ", label, count);
            if filter == panel.task_filter {
                selected = line.len()..line.len() + tab.len();
            }
            line.push_str(&tab);
        }
        let hint = "  <Tab> filter";
        if line.len() + hint.len() <= cols {
            line.push_str(hint);
        }
        // (the other filters dimmed around the selected one - dimming it too would wash its color
        // out)
        let text = Text::from(truncate(&line, cols))
            .dim_range(0..selected.start)
            .dim_range(selected.end..)
            .color_range(3, selected);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// The title of the git projects and how they are sorted (<Tab> changes it).
    fn render_projects_header(&self, panel: &Panel, cols: usize) {
        let title = format!(" {} ", Picker::Projects.title());
        let mut line = format!("{} {} ", title, self.projects.len());
        let mut selected = 0..0;
        for sort in projects::Sort::ALL {
            let tab = format!(" {} ", sort.label());
            if sort == panel.project_sort {
                selected = line.len()..line.len() + tab.len();
            }
            line.push_str(&tab);
        }
        let hint = "  <Tab> sort";
        if line.chars().count() + hint.len() <= cols {
            line.push_str(hint);
        }
        if self.git_tracking == Some(false) {
            line.push_str("  (git_tracking is off)");
        }
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..selected.start)
            .dim_range(selected.end..)
            .color_range(3, selected);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// Ctrl r, Ctrl e or Ctrl y on the git projects: opens the selected one with that app.
    fn open_selected_project(&mut self, slot_id: SlotId, panel: &mut Panel, app: ProjectApp) {
        let Some(item) = self
            .picker_matches(Picker::Projects, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        if let Target::Project(path) = item.target {
            close(slot_id);
            open_project(&path, app);
        }
    }
    fn render_project_details(&self, path: &str, rows: usize, cols: usize) {
        let now = tasks::now();
        let offset = self.utc_offset();
        let time = |at: u64| {
            format!(
                "{} ({} ago)",
                tasks::format_time(at, now, offset),
                tasks::format_duration(now.saturating_sub(at))
            )
        };
        let project = self.projects.iter().find(|p| p.path == path);
        let title = " Git project ";
        let name = project.map(|p| p.name()).unwrap_or(path);
        let header = format!("{} {}", title, name);
        let text = Text::from(truncate(&header, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);

        let reading = "reading…".to_owned();
        let failed = |e: &String| format!("✗ {}", e);
        let stats = self.project_stats.get(path);
        let mut lines: Vec<(String, String)> = vec![("Path".to_owned(), path.to_owned())];
        if let Some(project) = project {
            lines.push(("Last opened".to_owned(), time(project.last_opened)));
            lines.push(("Opened".to_owned(), plural(project.times_opened, "time")));
        }
        let branch = match stats.and_then(|s| s.branch.as_ref()) {
            None => reading.clone(),
            Some(Ok(branch)) => branch.clone(),
            Some(Err(e)) => failed(e),
        };
        lines.push(("Branch".to_owned(), branch));
        let last_commit = match stats.and_then(|s| s.last_commit.as_ref()) {
            None => reading.clone(),
            Some(Ok(Some((at, subject)))) => format!("{} · {}", time(*at), subject),
            Some(Ok(None)) => "none yet".to_owned(),
            Some(Err(e)) => failed(e),
        };
        lines.push(("Last commit".to_owned(), last_commit));
        let uncommitted = match stats.and_then(|s| s.uncommitted.as_ref()) {
            None => reading.clone(),
            Some(Ok((0, _, _))) => "nothing".to_owned(),
            Some(Ok((files, added, removed))) => {
                format!("+{} -{} in {}", added, removed, plural(*files, "file"))
            },
            Some(Err(e)) => failed(e),
        };
        lines.push(("Uncommitted".to_owned(), uncommitted));
        let email = stats.and_then(|s| s.email.clone()).flatten();
        match stats.and_then(|s| s.changes(now)) {
            None => lines.push(("Changed".to_owned(), reading)),
            Some(Err(e)) => lines.push(("Changed".to_owned(), failed(&e))),
            Some(Ok(changes)) => {
                let header = match &email {
                    Some(email) => format!("lines and commits, all branches (yours: {})", email),
                    None => "lines and commits, all branches".to_owned(),
                };
                lines.push(("Changed".to_owned(), header));
                for ((label, _), (all, own)) in
                    zellij_utils::git_projects::PERIODS.iter().zip(changes)
                {
                    let mut line = format!(
                        "+{:<7} -{:<7} {:>4} commits",
                        all.added, all.removed, all.commits
                    );
                    if email.is_some() {
                        line.push_str(&format!(
                            "   yours +{} -{} in {}",
                            own.added, own.removed, own.commits
                        ));
                    }
                    lines.push((format!("  {}", label), line));
                }
            },
        }
        let height = rows.saturating_sub(3);
        for (row, (label, value)) in lines.iter().take(height).enumerate() {
            let line = if label == "Path" {
                // (paths: their end says more)
                let room = cols.saturating_sub(14);
                format!(" {:<12} {}", label, truncate_start(value, room))
            } else {
                truncate(&format!(" {:<12} {}", label, value), cols)
            };
            let text = Text::from(line.as_str()).dim_range(0..13.min(line.chars().count()));
            print_text_with_coordinates(text, 0, 2 + row, Some(cols), None);
        }
    }
    fn render_setting_header(&self, index: usize, cols: usize) {
        let setting = &SETTINGS[index];
        let title = format!(" {} ", setting.key);
        let current = self.current_value(setting.key);
        let line = match current {
            Some(current) => format!("{} current: {}", title, current),
            None => format!("{} will be saved to your config file", title),
        };
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// The current meter settings, as last reported by the server (or changed here).
    fn meter_settings(&self) -> MeterSettings {
        match &self.meters {
            Some(stats) => meter_settings_of(stats),
            None => Default::default(),
        }
    }
    /// Keys on the meters screen; `None` for the ones handled like anywhere else (eg. Esc).
    fn handle_meters_key(&mut self, panel: &mut Panel, key: &KeyWithModifier) -> Option<bool> {
        let rows = MeterRow::all(&self.meter_settings().0);
        let row = rows[panel.selected.min(rows.len() - 1)];
        let shift = key.has_modifiers(&[KeyModifier::Shift]);
        match key.bare_key {
            BareKey::Up if shift => self.move_meter_row(row, -1),
            BareKey::Down if shift => self.move_meter_row(row, 1),
            BareKey::Char('K') => self.move_meter_row(row, -1),
            BareKey::Char('J') => self.move_meter_row(row, 1),
            BareKey::Up | BareKey::Char('k') => {
                self.move_selection(panel, -1);
                return Some(true);
            },
            BareKey::Down | BareKey::Char('j') => {
                self.move_selection(panel, 1);
                return Some(true);
            },
            BareKey::Char(' ') | BareKey::Enter => self.change_meter_row(row, 1),
            BareKey::Right | BareKey::Char('l') => self.change_meter_row(row, 1),
            BareKey::Left | BareKey::Char('h') => self.change_meter_row(row, -1),
            BareKey::Esc => return None,
            BareKey::Char('c') if key.has_modifiers(&[KeyModifier::Ctrl]) => return None,
            // nothing to type here
            _ => return Some(false),
        }
        if let MeterRow::Meter(_) = row {
            // the selection stays on the meter (toggling or moving it moves its row)
            let rows = MeterRow::all(&self.meter_settings().0);
            if let Some(index) = rows.iter().position(|r| *r == row) {
                panel.selected = index;
            }
        }
        Some(true)
    }
    fn move_meter_row(&mut self, row: MeterRow, step: isize) {
        if let MeterRow::Meter(meter) = row {
            self.move_meter(meter, step);
        }
    }
    /// Toggles a meter or steps an option, applying (and saving) it right away.
    fn change_meter_row(&mut self, row: MeterRow, step: isize) {
        let (_, position, style, labels, hide_from) = self.meter_settings();
        match row {
            MeterRow::Meter(meter) => self.toggle_meter(meter),
            MeterRow::Position => {
                let positions = [SystemMetersPosition::Bottom, SystemMetersPosition::Top];
                let next = cycle(&positions, position, step);
                if self.save_meter_setting("system_meters_position", next.name()) {
                    if let Some(stats) = self.meters.as_mut() {
                        stats.position = next;
                    }
                    self.expect_meter_settings();
                }
            },
            MeterRow::Style => {
                let styles = [
                    SystemMetersStyle::Bars,
                    SystemMetersStyle::Braille,
                    SystemMetersStyle::Text,
                ];
                let next = cycle(&styles, style, step);
                if self.save_meter_setting("system_meters_style", next.name()) {
                    if let Some(stats) = self.meters.as_mut() {
                        stats.style = next;
                    }
                    self.expect_meter_settings();
                }
            },
            MeterRow::Labels => {
                let all_labels = [
                    SystemMetersLabels::Letters,
                    SystemMetersLabels::Ascii,
                    SystemMetersLabels::Emoji,
                    SystemMetersLabels::None,
                ];
                let next = cycle(&all_labels, labels, step);
                if self.save_meter_setting("system_meters_labels", next.name()) {
                    if let Some(stats) = self.meters.as_mut() {
                        stats.labels = next;
                    }
                    self.expect_meter_settings();
                }
            },
            MeterRow::HideFrom => {
                let sides = [SystemMetersHideFrom::Right, SystemMetersHideFrom::Left];
                let next = cycle(&sides, hide_from, step);
                if self.save_meter_setting("system_meters_hide_from", next.name()) {
                    if let Some(stats) = self.meters.as_mut() {
                        stats.hide_from = next;
                    }
                    self.expect_meter_settings();
                }
            },
        }
    }
    /// Waits for the server to report the meter settings as they are now (see
    /// `pending_meter_settings`).
    fn expect_meter_settings(&mut self) {
        if let Some(stats) = &self.meters {
            self.pending_meter_settings = Some((meter_settings_of(stats), 0));
        }
    }
    fn save_meter_setting(&mut self, key: &str, value: &str) -> bool {
        match SETTINGS.iter().position(|s| s.key == key) {
            Some(index) => {
                let saved = self.save_setting_in_place(index, value);
                if saved && self.meters.is_none() {
                    self.meters = Some(SystemStats::default());
                }
                saved
            },
            None => false,
        }
    }
    fn render_meters(&self, panel: &mut Panel, cols: usize) {
        let settings = self.meter_settings();
        let (meters, position, style, labels, hide_from) = settings.clone();
        let title = " System meters";
        let note = "changes apply and are saved right away";
        let header = if title.len() + note.len() + 3 <= cols {
            format!(
                "{}{}{} ",
                title,
                " ".repeat(cols - title.len() - note.len() - 1),
                note
            )
        } else {
            title.to_owned()
        };
        let text = Text::from(truncate(&header, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let rows = MeterRow::all(&meters);
        for (index, row) in rows.iter().enumerate() {
            let line = match row {
                MeterRow::Meter(meter) => {
                    let checkbox = if meters.contains(meter) { "[x]" } else { "[ ]" };
                    format!(" {} {}", checkbox, meter_title(*meter))
                },
                MeterRow::Position => format!(
                    "     Position  ◂ {} ▸  {}",
                    match position {
                        SystemMetersPosition::Top => "top   ",
                        SystemMetersPosition::Bottom => "bottom",
                    },
                    match position {
                        SystemMetersPosition::Top => "replaces the right side of the tab bar",
                        SystemMetersPosition::Bottom => "replaces the right side of the status bar",
                    }
                ),
                MeterRow::Style => format!(
                    "     Style     ◂ {:<7} ▸  {}",
                    style.name(),
                    match style {
                        SystemMetersStyle::Bars => "a bar per meter",
                        SystemMetersStyle::Braille => "the last two samples per meter",
                        SystemMetersStyle::Text => "percentages and rates",
                    }
                ),
                MeterRow::Labels => format!(
                    "     Labels    ◂ {:<7} ▸  {}",
                    labels.name(),
                    match labels {
                        SystemMetersLabels::None => "the most compact".to_owned(),
                        _ => SystemMeter::ALL
                            .iter()
                            .map(|meter| labels.label(*meter))
                            .collect::<Vec<_>>()
                            .join(" "),
                    }
                ),
                MeterRow::HideFrom => format!(
                    "     Hide from ◂ {:<7} ▸  {}",
                    hide_from.name(),
                    match hide_from {
                        SystemMetersHideFrom::Right => {
                            "the last meters go first when the bar is too narrow"
                        },
                        SystemMetersHideFrom::Left => {
                            "the first meters go first when the bar is too narrow"
                        },
                    }
                ),
            };
            let mut text = Text::from(truncate(&line, cols));
            match row {
                MeterRow::Meter(meter) if meters.contains(meter) => {
                    text = text.color_range(2, 1..4);
                },
                MeterRow::Meter(_) => {},
                _ => {
                    let value_start = line.find('◂').map(|i| line[..i].chars().count());
                    if let Some(start) = value_start {
                        text = text
                            .color_range(2, start..start + 11)
                            .dim_range(start + 12..);
                    }
                },
            }
            if index == panel.selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + index, Some(cols), None);
            panel.add_hit(2 + index, 1, index);
        }
        let preview = if meters.is_empty() {
            "(no meters - the bar is left as it is)".to_owned()
        } else {
            meter_preview(&settings)
        };
        let line = format!(" Preview  {}", preview);
        let text = Text::from(truncate(&line, cols))
            .dim_range(0..9)
            .color_range(0, 10..);
        print_text_with_coordinates(text, 0, 3 + rows.len(), Some(cols), None);
    }
    fn render_capture(&self, panel: &Panel, target: &RebindTarget, rows: usize, cols: usize) {
        let title = format!(" Bind a key to: {} ", target.name);
        let text = Text::from(truncate(&title, cols)).color_range(2, ..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let current = find_key_sequence(&self.keybinds, self.base_mode, &target.actions)
            .map(|keys| format!(" Currently: {}", keys))
            .unwrap_or_else(|| " Currently not bound".to_owned());
        let text = Text::from(truncate(&current, cols)).dim_all();
        print_text_with_coordinates(text, 0, 1, Some(cols), None);
        match &panel.captured_key {
            None => {
                let text = Text::from(truncate(" Press the new key…", cols)).color_range(3, ..);
                print_text_with_coordinates(text, 0, 3, Some(cols), None);
            },
            Some(key) => {
                let key = key.to_string();
                let line = format!(" New key: {}", key);
                let text = Text::from(truncate(&line, cols)).color_range(2, 10..);
                print_text_with_coordinates(text, 0, 3, Some(cols), None);
                if let Some(replaced) = self.current_binding(&panel.captured_key.clone().unwrap()) {
                    let line = format!(" {} currently does: {} (will be replaced)", key, replaced);
                    let text = Text::from(truncate(&line, cols)).error_color_all();
                    print_text_with_coordinates(text, 0, 4, Some(cols), None);
                }
            },
        }
        let line = match panel.captured_key {
            None => "<Esc> cancel",
            Some(_) => "<Enter> save to config  <Esc> cancel  (or press another key)",
        };
        let text = Text::from(truncate(line, cols))
            .color_substring(3, "<Enter>")
            .color_substring(3, "<Esc>");
        print_text_with_coordinates(text, 0, rows.saturating_sub(1), Some(cols), None);
    }
    fn render_footer(&self, panel: &Panel, rows: usize, cols: usize) {
        let y = rows.saturating_sub(1);
        let status = match &self.status {
            Some(Status::Saving(config)) => {
                Some(Text::from(truncate(&format!("Saving {}…", config), cols)).dim_all())
            },
            Some(Status::Saved(config)) => Some(
                Text::from(truncate(
                    &format!("✓ Saved {} to config file", config),
                    cols,
                ))
                .success_color_range(0..1),
            ),
            Some(Status::Done(message)) => Some(
                Text::from(truncate(&format!("✓ {}", message), cols)).success_color_range(0..1),
            ),
            Some(Status::Error(error)) => {
                Some(Text::from(truncate(&format!("✗ {}", error), cols)).error_color_all())
            },
            None => None,
        };
        let text = match status {
            Some(status) => status,
            None => {
                let pick_hints;
                let preview_hints;
                let line = match panel.view {
                    View::AgentPreview(ref preview) => {
                        let action = self
                            .agent_entry(&preview.agent, &preview.id)
                            .map_or(AgentAction::Resume, |entry| self.agent_action(&entry));
                        let resume = if action == AgentAction::Resume {
                            "resume"
                        } else {
                            "fork"
                        };
                        preview_hints = format!(
                            "<↑↓> <PgUp/PgDn> scroll  <Enter> {}  <n/N> next/prev match  <Ctrl r> {}  <Esc> back",
                            action.label(),
                            resume
                        );
                        preview_hints.as_str()
                    },
                    View::Pick(picker) => {
                        pick_hints = format!(
                            "<↑↓> select  <Enter> {}{}{}  <Esc> {}",
                            if picker == Picker::Agents && panel.docked {
                                "go to/resume"
                            } else {
                                picker.enter_hint()
                            },
                            if picker == Picker::Status {
                                "  <Tab> peek  <Alt g> by tab/by need  <Alt f> fold  <Alt u> unfold all  <Ctrl x> mute"
                            } else if picker.can_peek() {
                                "  <Tab> peek"
                            } else if picker == Picker::Tasks {
                                "  <Ctrl d> details  <Tab> filter  <Ctrl r> run again/resume  <Ctrl e> edit  <Alt d> compact/detailed"
                            } else if picker == Picker::Agents && panel.docked {
                                "  <Ctrl Enter> details  <Tab> filters  <Ctrl k> more  <Alt a> this agent  <Alt w> this folder  <Alt s> titles/text  <Alt z> fuzzy  <Ctrl r> resume/fork  <Alt d> compact/detailed"
                            } else if picker == Picker::Agents {
                                "  <Ctrl Enter> go to/resume  <Tab> filters  <Ctrl d> details  <Ctrl k> more  <Alt a> this agent  <Alt w> this folder  <Alt s> titles/text  <Alt z> fuzzy  <Ctrl r> resume/fork  <Alt d> compact/detailed"
                            } else if picker == Picker::Projects {
                                "  <Tab> sort  <Ctrl k> open with…  <Ctrl d> details"
                            } else if picker == Picker::Changes && panel.changes_commit.is_some() {
                                "  (type the commit's message: <Enter> commits all the changes, <Esc> cancels)"
                            } else if picker == Picker::Changes {
                                "  <Tab> diff in a pane  <PgUp/PgDn> scroll it  <Ctrl e> edit  <Alt c> commit"
                            } else {
                                ""
                            },
                            picker
                                .remove_hint()
                                .map(|hint| format!("  <Ctrl x> {}", hint))
                                .unwrap_or_default(),
                            if panel.close_on_back { "close" } else { "back" }
                        );
                        pick_hints.as_str()
                    },
                    View::AgentFilters { .. } => {
                        "<↑↓> select  <←→> change  <Space> on/off (columns)  <Enter> back  <Esc> back"
                    },
                    View::AgentDelete { .. } => "<y> delete  <Esc> cancel",
                    View::AgentDetails { .. } => {
                        "<Enter> preview  <Ctrl Enter> go to/resume  <Ctrl r> resume/fork  <Esc> back"
                    },
                    View::SettingValue(index) if SETTINGS[index].accepts_free_text() => {
                        "<↑↓> select  <Tab> edit  <Enter> save to config  <Esc> back"
                    },
                    View::SettingValue(_) => "<↑↓> select  <Enter> save to config  <Esc> back",
                    View::Details {
                        of: Target::Project(_),
                        ..
                    } => "<Enter> new tab  <Ctrl k> open with…  <r> refresh  <Esc> back",
                    View::Details { .. } => "<Enter> open  <r> add up the stats again  <Esc> back",
                    View::RenameSession => "<Enter> rename  <Ctrl u> clear  <Esc> back",
                    View::TaskForm(ref form) => match form.field {
                        Field::Prompt => {
                            "<Tab> next  <Shift Tab> back  <Enter> new line  <Ctrl s> save"
                        },
                        Field::Directory | Field::Agent => {
                            "<Tab> next  <Shift Tab> back  <Ctrl s> save  <Ctrl r> save & run"
                        },
                        Field::Day | Field::Hour | Field::Minute => {
                            "<←→> change  <Tab> next  <Shift Tab> back  <0-9> type  <Ctrl s> save"
                        },
                        Field::Usage => {
                            "<←→> how much  <0-9> type %  <Bksp> any  <Tab> next  <Ctrl s> save"
                        },
                        Field::Notify => {
                            "<←→> change  <Tab> next  <Shift Tab> back  <Ctrl s> save  <Ctrl r> save & run"
                        },
                    },
                    View::Meters => {
                        "<↑↓> move  <Space> toggle  <Shift ↑↓> reorder  <←→> change  <Esc> back"
                    },
                    View::SettingEditor(_) => {
                        "<Ctrl s> save to config  <Ctrl r> default  <Enter> new line  <Esc> back"
                    },
                    View::Help => "<↑↓> select  <Enter> run  <Tab> commands  <Esc> close",
                    View::Menu(Menu {
                        of: MenuOf::Path(_),
                        ..
                    }) => "<↑↓> select  <Enter> run  <o g y i…> the key next to it  <Esc> close",
                    View::Menu(_) => "<↑↓> select  <Enter> run  <Esc> back",
                    _ => "<↑↓> select  <Enter> run  <Ctrl k> more  <Ctrl Alt k> rebind  <Tab> keys  <Esc> close",
                };
                let more = "<F1> keys";
                let line = if cols > more.len() + 2 {
                    let hints = truncate(line, cols - more.len() - 2);
                    let gap = cols - hints.chars().count() - more.len();
                    format!("{}{}{}", hints, " ".repeat(gap), more)
                } else {
                    truncate(line, cols)
                };
                Text::from(line)
                    .color_substring(3, "<F1>")
                    .color_substring(3, "<↑↓>")
                    .color_substring(3, "<Space>")
                    .color_substring(3, "<←→>")
                    .color_substring(3, "<Enter>")
                    .color_substring(3, "<Ctrl k>")
                    .color_substring(3, "<Ctrl Alt k>")
                    .color_substring(3, "<Ctrl e>")
                    .color_substring(3, "<Ctrl r>")
                    .color_substring(3, "<Ctrl s>")
                    .color_substring(3, "<0-9>")
                    .color_substring(3, "<Bksp>")
                    .color_substring(3, "<r>")
                    .color_substring(3, "<Ctrl d>")
                    .color_substring(3, "<Ctrl Enter>")
                    .color_substring(3, "<Alt d>")
                    .color_substring(3, "<Alt s>")
                    .color_substring(3, "<Alt z>")
                    .color_substring(3, "<Alt w>")
                    .color_substring(3, "<Alt a>")
                    .color_substring(3, "<n/N>")
                    .color_substring(3, "<PgUp/PgDn>")
                    .color_substring(3, "<Ctrl y>")
                    .color_substring(3, "<Shift Tab>")
                    .color_substring(3, "<Ctrl u>")
                    .color_substring(3, "<Ctrl x>")
                    .color_substring(3, "<Tab>")
                    .color_substring(3, "<Esc>")
            },
        };
        print_text_with_coordinates(text, 0, y, Some(cols), None);
    }
    fn render_setting_values(&self, panel: &mut Panel, index: usize, height: usize, cols: usize) {
        let matches = self.setting_value_matches(index, &panel.input);
        if matches.is_empty() {
            let message = if SETTINGS[index].accepts_free_text() {
                " Type a value"
            } else {
                " No matches"
            };
            let text = Text::from(truncate(message, cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            // what the setting does (its doc comment), below
            let help = SETTINGS[index].help;
            if !help.is_empty() {
                let lines = wrap_chars(help, cols.saturating_sub(2));
                for (row, line) in lines.iter().take(height.saturating_sub(2)).enumerate() {
                    let text = Text::from(format!(" {}", line)).dim_all();
                    print_text_with_coordinates(text, 0, 4 + row, Some(cols), None);
                }
            }
            return;
        }
        let value_width = matches
            .iter()
            .map(|s| s.value.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols / 2);
        // the whole selected value, below the list, when it doesn't fit on its row
        let selected = panel.selected.min(matches.len() - 1);
        let preview = if matches[selected].value.chars().count() > value_width {
            wrap_chars(&matches[selected].value, cols.saturating_sub(2))
        } else {
            vec![]
        };
        let list_height = if preview.is_empty() {
            height
        } else {
            matches.len().min(height / 3).max(1)
        };
        clamp_scroll(panel, matches.len(), list_height);
        if !preview.is_empty() {
            let top = 2 + list_height + 1;
            let room = (2 + height).saturating_sub(top);
            let text = Text::from(truncate(" the whole value:", cols)).dim_all();
            print_text_with_coordinates(text, 0, top - 1, Some(cols), None);
            for (row, line) in preview.iter().take(room).enumerate() {
                let line = if row + 1 == room && preview.len() > room {
                    truncate(&format!("{}…", line), line.chars().count())
                } else {
                    line.clone()
                };
                let text = Text::from(format!(" {}", line));
                print_text_with_coordinates(text, 0, top + row, Some(cols), None);
            }
        }
        for (row, suggestion) in matches
            .iter()
            .enumerate()
            .skip(panel.scroll_offset)
            .take(list_height)
        {
            let line = format!(
                " {:<value_width$}  {}",
                truncate(&suggestion.value, value_width),
                suggestion.detail
            );
            let detail_start = value_width + 3;
            let mut text = Text::from(truncate(&line, cols)).dim_range(detail_start..);
            if row == panel.selected {
                text = text.selected();
            }
            let y = 2 + row - panel.scroll_offset;
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            panel.add_hit(y, 1, row);
        }
    }
    fn render_palette(&self, panel: &mut Panel, height: usize, cols: usize) {
        let matches = self.palette_matches(&panel.input);
        if matches.is_empty() {
            render_no_matches(cols);
            return;
        }
        let name_width = self
            .commands
            .iter()
            .map(|c| c.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols / 2);
        panel.selected = panel.selected.min(matches.len() - 1);
        // the selected command's whole name when it is cut short in its column: over the
        // category, and wrapped onto more rows when wider than the palette
        let mut expanded = {
            let name = self.commands[matches[panel.selected]].name;
            if name.chars().count() > name_width {
                wrap_chars(name, cols.saturating_sub(2))
            } else {
                vec![]
            }
        };
        if expanded.len() > height.max(1) {
            expanded.truncate(height.max(1));
            if let Some(last) = expanded.last_mut() {
                *last = truncate(&format!("{}…", last), last.chars().count());
            }
        }
        let heights: Vec<usize> = (0..matches.len())
            .map(|row| {
                if row == panel.selected {
                    expanded.len().max(1)
                } else {
                    1
                }
            })
            .collect();
        clamp_scroll_rows(panel, &heights, height);
        let mut y = 2;
        for (row, &index) in matches.iter().enumerate().skip(panel.scroll_offset) {
            if y + heights[row] > 2 + height {
                break;
            }
            let command = &self.commands[index];
            let is_expanded = row == panel.selected && !expanded.is_empty();
            let lines: Vec<String> = if is_expanded {
                expanded.iter().map(|line| format!(" {}", line)).collect()
            } else {
                // (cut short to its column, so that the category is where it is dimmed)
                let name = truncate(command.name, name_width);
                vec![format!(" {:<name_width$}  {}", name, command.category)]
            };
            let last = lines.len() - 1;
            for (i, left) in lines.iter().enumerate() {
                let left_len = left.chars().count();
                // the keybinding or value goes on the last row; a value is cut short to the
                // room left on it, a keybinding is shown whole
                let room = cols.saturating_sub(left_len + 3);
                let value = match self.command_keys[index].as_deref() {
                    _ if i != last => None,
                    Some(_) => None,
                    None => self
                        .command_value(command)
                        .filter(|_| room >= 4)
                        .map(|v| truncate(&v, (cols / 3).min(room))),
                };
                let key = match self.command_keys[index].as_deref() {
                    Some(key) if i == last => key,
                    _ => value.as_deref().unwrap_or(""),
                };
                let key_len = key.chars().count();
                let key_fits = key_len > 0 && left_len + key_len + 2 <= cols;
                let line = if key_fits {
                    format!(
                        "{}{}{} ",
                        left,
                        " ".repeat(cols - left_len - key_len - 1),
                        key
                    )
                } else {
                    truncate(left, cols)
                };
                let mut text = Text::from(line.as_str());
                if !is_expanded {
                    let category_start = name_width + 3;
                    text = text.dim_range(category_start..category_start + command.category.len());
                }
                if key_fits {
                    let key_start = line.chars().count() - key_len - 1;
                    // values are told apart from keybindings by their color
                    let color = if value.is_some() { 1 } else { 2 };
                    text = text.color_range(color, key_start..key_start + key_len);
                }
                if row == panel.selected {
                    text = text.selected();
                }
                print_text_with_coordinates(text, 0, y + i, Some(cols), None);
            }
            panel.add_hit(y, lines.len(), row);
            y += lines.len();
        }
    }
    fn render_help(&self, panel: &mut Panel, height: usize, cols: usize) {
        let matches = self.help_matches(&panel.input, panel.help_mode);
        if matches.is_empty() {
            render_no_matches(cols);
            return;
        }
        clamp_scroll(panel, matches.len(), height);
        let mode_width = 11;
        let keys_width = matches
            .iter()
            .map(|i| self.help_rows[*i].keys.chars().count())
            .max()
            .unwrap_or(0)
            .min(24);
        for (row, &index) in matches
            .iter()
            .enumerate()
            .skip(panel.scroll_offset)
            .take(height)
        {
            let help_row = &self.help_rows[index];
            let mode = format!("{:?}", help_row.mode);
            let keys = truncate(&help_row.keys, keys_width);
            let line = format!(
                " {:<mode_width$} {:<keys_width$}  {}",
                mode, keys, help_row.description
            );
            let keys_start = 1 + mode_width + 1;
            let mut text = Text::from(truncate(&line, cols))
                .dim_range(1..1 + mode.len())
                .color_range(2, keys_start..keys_start + keys.chars().count());
            if row == panel.selected {
                text = text.selected();
            }
            let y = 2 + row - panel.scroll_offset;
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            panel.add_hit(y, 1, row);
        }
    }
    /// The tabs as the client of a panel sees them.
    fn tabs_of(&self, client_id: Option<ClientId>) -> &[TabInfo] {
        client_id
            .and_then(|client_id| self.tabs.get(&client_id))
            .or_else(|| self.tabs.values().next())
            .map(|tabs| tabs.as_slice())
            .unwrap_or(&[])
    }
    fn picker_items(&self, picker: Picker, panel: &Panel) -> Vec<Item> {
        let tabs = self.tabs_of(panel.client_id);
        // the palette's panes (also those of another instance, eg. one opened with
        // `LaunchOrFocusPlugin "command-palette"`), no need to go there from the palette
        let is_hidden = |pane: &PaneInfo| {
            pane.is_plugin
                && (self.panels.contains_key(&pane.id)
                    || pane
                        .plugin_url
                        .as_deref()
                        .map_or(false, commands::is_palette_location))
        };
        match picker {
            Picker::Tabs => pickers::tab_items(tabs),
            Picker::Panes => pickers::pane_items(tabs, &self.pane_manifest, None, is_hidden),
            Picker::TabPanes => {
                let active = tabs.iter().find(|tab| tab.active).map(|tab| tab.position);
                match active {
                    Some(position) => {
                        pickers::pane_items(tabs, &self.pane_manifest, Some(position), is_hidden)
                    },
                    None => vec![],
                }
            },
            Picker::Sessions => {
                pickers::session_items(&self.sessions, &self.resurrectable_sessions)
            },
            Picker::Layouts => pickers::layout_items(&self.sessions),
            Picker::Tasks => self
                .ai_task_items()
                .into_iter()
                .filter(|(state, _)| panel.task_filter.map_or(true, |filter| filter == *state))
                .map(|(_, item)| item)
                .collect(),
            Picker::Projects => projects::items(&self.projects, panel.project_sort, tasks::now()),
            Picker::Agents => self.agent_items(panel),
            Picker::Changes => self
                .git_changes
                .as_ref()
                .map(|repo| {
                    changes::items(repo, &changes::matching(repo, &self.changes_words(panel)))
                })
                .unwrap_or_default(),
            Picker::Inbox => inbox::items(
                tabs,
                &self.pane_manifest,
                tasks::now().saturating_mul(1000),
                is_hidden,
            ),
            Picker::Status => {
                let now_ms = tasks::now().saturating_mul(1000);
                self.agent_status_rows(panel)
                    .iter()
                    .map(|row| row.item(now_ms))
                    .collect()
            },
        }
    }
    /// The items of a picker that match what was typed, best matches first.
    fn picker_matches(&self, picker: Picker, panel: &Panel) -> Vec<Item> {
        // (searched by Zellij, see `agent_entries`)
        if picker == Picker::Agents {
            return self.agent_items(panel);
        }
        // (in the order of its sections, see `agent_status_rows`; in `git status`'s order)
        if picker == Picker::Status || picker == Picker::Changes {
            return self.picker_items(picker, panel);
        }
        let mut items = self.picker_items(picker, panel);
        // compact: the first row under each one next to it instead
        if picker == Picker::Tasks && self.compact_lists {
            for item in items.iter_mut() {
                if item.detail.is_empty() && !item.more.is_empty() {
                    item.detail = item.more.remove(0);
                }
                item.more.clear();
            }
        }
        let words = query_words(&panel.input);
        let mut matches: Vec<Item> = items
            .iter()
            .filter(|item| {
                let haystack = item.haystack();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .cloned()
            .collect();
        matches.sort_by_key(|item| std::cmp::Reverse(match_score(&item.label, &panel.input)));
        if picker == Picker::Sessions {
            matches.extend(pickers::new_session_item(&panel.input, &items));
        }
        if picker == Picker::Tasks {
            matches.push(pickers::new_task_item(&panel.input));
        }
        matches
    }
    /// Tab on the tabs and panes pages: goes to the selected tab or pane but keeps the palette
    /// open (moving it along to that tab), so that one can look through them quickly.
    fn peek_selected(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let View::Pick(picker) = panel.view else {
            return;
        };
        let Some(item) = self
            .picker_matches(picker, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        let target_tab = match &item.target {
            Target::Tab { position, .. } => Some(*position),
            Target::Pane(pane_id) => self.tab_of_pane(*pane_id),
            _ => return,
        };
        let current_tab = self
            .tabs_of(panel.client_id)
            .iter()
            .find(|tab| tab.active)
            .map(|tab| tab.position);
        if let Some(target_tab) = target_tab.filter(|tab| Some(*tab) != current_tab) {
            // switches to the tab, taking the palette pane with it
            let should_change_focus_to_target_tab = true;
            break_panes_to_tab_with_index(
                &[PaneId::Plugin(slot_id)],
                target_tab,
                should_change_focus_to_target_tab,
            );
        }
        if let Target::Pane(pane_id) = item.target {
            let should_float_if_hidden = false;
            let should_be_in_place_if_hidden = false;
            focus_pane_with_id(
                pane_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
            );
        }
        // back to the palette (focusing a tiled pane hides the floating ones)
        focus_palette_pane(slot_id);
    }
    /// The position of the tab a pane is in.
    fn tab_of_pane(&self, pane_id: PaneId) -> Option<usize> {
        let (id, is_plugin) = match pane_id {
            PaneId::Terminal(id) => (id, false),
            PaneId::Plugin(id) => (id, true),
        };
        self.pane_manifest
            .panes
            .iter()
            .find(|(_, panes)| {
                panes
                    .iter()
                    .any(|pane| pane.id == id && pane.is_plugin == is_plugin)
            })
            .map(|(position, _)| *position)
    }
    /// Lists the sessions on the machine again (eg. after one was killed). The other plugins get
    /// the scan as a SessionUpdate.
    fn rescan_sessions(&mut self) {
        if let Ok(snapshot) = get_session_list() {
            self.sessions = snapshot.live_sessions;
            self.resurrectable_sessions = snapshot.resurrectable_sessions;
        }
    }
    /// The "Git changes" page's title: the repository, its branch and how many files changed.
    /// The rows of the "Agent status" page that match what was typed, folded sections included.
    fn agent_status_all_rows(&self, panel: &Panel) -> Vec<agent_status::Row> {
        let tabs = self.tabs_of(panel.client_id);
        let words = query_words(&panel.input);
        self.agent_status
            .rows(
                tabs,
                &self.pane_manifest,
                self.agent_status_grouping,
                |_| false,
            )
            .into_iter()
            .filter(|row| {
                let haystack = row.haystack();
                words.iter().all(|word| haystack.contains(word.as_str()))
            })
            .collect()
    }
    /// The rows of the "Agent status" page shown (and selectable): not in a folded section.
    fn agent_status_rows(&self, panel: &Panel) -> Vec<agent_status::Row> {
        let grouping = self.agent_status_grouping;
        self.agent_status_all_rows(panel)
            .into_iter()
            .filter(|row| !self.agent_status_folded.contains(&row.group_key(grouping)))
            .collect()
    }
    fn render_agent_status_header(&self, panel: &Panel, cols: usize) {
        let title = format!(" {} ", Picker::Status.title());
        let rows = self.agent_status_all_rows(panel);
        let counts = agent_status::counts(&rows);
        let mut line = format!("{} {} agents", title, rows.len());
        let needs_you = counts
            .get(&agent_status::Section::NeedsYou)
            .copied()
            .unwrap_or(0);
        let needs_you_start = line.chars().count() + 3;
        let needs_you_text = format!("{} need you", needs_you);
        if needs_you > 0 {
            line.push_str(&format!(" · {}", needs_you_text));
        }
        if self.agent_status_grouping == agent_status::Grouping::Tabs {
            line.push_str(" · by tab");
        }
        let line = truncate(&line, cols);
        let len = line.chars().count();
        let mut text = Text::from(line.as_str())
            .color_range(2, 0..title.len())
            .dim_range(title.len()..len);
        if needs_you > 0 && needs_you_start + needs_you_text.chars().count() <= len {
            text = text.error_color_range(
                needs_you_start..needs_you_start + needs_you_text.chars().count(),
            );
        }
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// The "Agent status" page: a header for each section (or tab), with its count, then its
    /// agents: their sign, title, what they are and do, and since when (see `agent_status`).
    /// Narrow (eg. docked), what an agent is and does goes on a row under its title.
    fn render_agent_status(&self, panel: &mut Panel, height: usize, cols: usize) {
        use agent_status::Section;
        let grouping = self.agent_status_grouping;
        let all = self.agent_status_all_rows(panel);
        if all.is_empty() {
            let message = if panel.input.is_empty() {
                " No AI agents in panes yet (they show here once they report their status)"
            } else {
                " No matches"
            };
            let text = Text::from(truncate(message, cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        }
        let narrow = cols < NARROW_AGENT_ROWS;
        // the headers before each row shown (and after the last one, the folded ones left)
        struct Header {
            key: String,
            title: String,
            count: usize,
            top: Section,
            folded: bool,
        }
        let mut entries: Vec<(Vec<Header>, Option<&agent_status::Row>)> = vec![];
        let mut pending: Vec<Header> = vec![];
        let mut last_key: Option<String> = None;
        for row in &all {
            let key = row.group_key(grouping);
            if last_key.as_ref() != Some(&key) {
                let group: Vec<&agent_status::Row> = all
                    .iter()
                    .filter(|other| other.group_key(grouping) == key)
                    .collect();
                pending.push(Header {
                    title: match grouping {
                        agent_status::Grouping::Priority => row.section.title().to_owned(),
                        agent_status::Grouping::Tabs => row.tab_name.clone(),
                    },
                    count: group.len(),
                    top: group
                        .iter()
                        .map(|row| row.section)
                        .min()
                        .unwrap_or(row.section),
                    folded: self.agent_status_folded.contains(&key),
                    key: key.clone(),
                });
                last_key = Some(key.clone());
            }
            if !self.agent_status_folded.contains(&key) {
                entries.push((std::mem::take(&mut pending), Some(row)));
            }
        }
        // (the folded ones after the last row shown, drawn after it)
        if !pending.is_empty() {
            entries.push((pending, None));
        }
        let row_height = if narrow { 2 } else { 1 };
        let mut heights: Vec<usize> = entries
            .iter()
            .map(|(headers, row)| headers.len() + row.map_or(0, |_| row_height))
            .collect();
        // (the folded headers at the end belong to the last row shown, for scrolling)
        if entries.len() > 1 && entries.last().map_or(false, |(_, row)| row.is_none()) {
            let trailing = heights.pop().unwrap_or(0);
            if let Some(last) = heights.last_mut() {
                *last += trailing;
            }
        }
        clamp_scroll_rows(panel, &heights, height);
        let now_ms = tasks::now().saturating_mul(1000);
        let frame = self.agent_status_frame;
        let mut y = 0;
        let mut index = 0;
        for (position, (headers, row)) in entries.iter().enumerate() {
            let selectable = row.is_some();
            if selectable && index < panel.scroll_offset {
                index += 1;
                continue;
            }
            if !selectable && position > 0 && panel.scroll_offset > index {
                continue;
            }
            for header in headers {
                if y >= height {
                    return;
                }
                let arrow = if header.folded { "▸" } else { "▾" };
                let mut line = format!(" {} {} {}", arrow, header.title, header.count);
                if header.folded {
                    line.push_str(&format!(" {}", header.top.mark(frame)));
                }
                let line = truncate(&line, cols);
                let len = line.chars().count();
                let mut text = Text::from(format!("{:<cols$}", line).as_str())
                    .color_range(2, 3..len.min(3 + header.title.chars().count()));
                if header.folded && len > 0 {
                    text = mark_color(text, header.top, len - 1..len);
                }
                print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
                panel.header_hits.push((2 + y, header.key.clone()));
                y += 1;
            }
            let Some(row) = row else {
                continue;
            };
            if y >= height {
                return;
            }
            let selected = index == panel.selected;
            let mark = row.section.mark(frame);
            let age = crate::inbox::ago(now_ms, row.since_ms);
            let badge = if row.section == Section::NeedsYou {
                format!("needs you {}", age)
            } else {
                age
            };
            let badge_len = badge.chars().count();
            let detail = row.detail();
            // (a space at least before the badge)
            let room = cols.saturating_sub(badge_len + 7);
            let left = if narrow || detail.is_empty() {
                truncate(&row.title, room)
            } else {
                truncate(&format!("{}  {}", row.title, detail), room)
            };
            let left_len = left.chars().count();
            let line = format!(
                "   {} {}{}{} ",
                mark,
                left,
                " ".repeat(cols.saturating_sub(left_len + badge_len + 6)),
                badge
            );
            let line_len = line.chars().count();
            let title_start = 5;
            let title_len = row.title.chars().count().min(left_len);
            let mut text = Text::from(line.as_str());
            text = mark_color(text, row.section, 3..4);
            if row.section == Section::Idle && !row.focused {
                text = text.dim_range(title_start..title_start + title_len);
            }
            if left_len > title_len {
                text = text.dim_range(title_start + title_len..title_start + left_len);
            }
            let badge_start = line_len.saturating_sub(badge_len + 1);
            text = if row.section == Section::NeedsYou {
                text.error_color_range(badge_start..badge_start + badge_len)
            } else {
                text.dim_range(badge_start..badge_start + badge_len)
            };
            if selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
            let first_row = y;
            y += 1;
            if narrow && y < height {
                let line = format!("{:<cols$}", truncate(&format!("     {}", detail), cols));
                let mut text = Text::from(line.as_str()).dim_all();
                if selected {
                    text = text.selected();
                }
                print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
                y += 1;
            }
            panel.add_hit(2 + first_row, y - first_row, index);
            index += 1;
        }
    }
    /// What the "Git changes" page searches with (nothing while a commit message is typed).
    fn changes_words(&self, panel: &Panel) -> Vec<String> {
        if panel.changes_commit.is_some() {
            vec![]
        } else {
            query_words(&panel.input)
        }
    }
    /// Shows the diff of the selected changed file, or no longer.
    fn toggle_inline_diff(&mut self, panel: &mut Panel) {
        self.open_selected_diff(panel, true);
    }
    /// Shows the diff of the selected changed file (no longer, if `toggle` and it is shown).
    fn open_selected_diff(&mut self, panel: &mut Panel, toggle: bool) {
        let words = self.changes_words(panel);
        let Some(repo) = self.git_changes.as_mut() else {
            return;
        };
        let Some(change) = changes::matching(repo, &words)
            .get(panel.selected)
            .map(|change| (*change).clone())
        else {
            return;
        };
        if repo.open.as_deref() == Some(change.path.as_str()) {
            if toggle {
                panel.diff_scroll = 0;
                repo.open = None;
                repo.diff = None;
            }
            return;
        }
        panel.diff_scroll = 0;
        repo.open = Some(change.path.clone());
        repo.diff = None;
        let root = repo.root_folder().to_owned();
        changes::start_diff(&repo.folder, &root, &change.path, change.is_untracked());
    }
    /// The "Git changes" page: a row for each changed file (its status letter, folder and name,
    /// lines added and removed), and the diff of the one open (with line numbers) beside them on
    /// a wide page, under them on a tall one (eg. docked).
    fn render_changes(&self, panel: &mut Panel, height: usize, page_cols: usize) {
        let cols = page_cols;
        let Some(repo) = self.git_changes.as_ref() else {
            let text = Text::from(truncate(" Reading the repository…", cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        };
        let shown = changes::matching(repo, &self.changes_words(panel));
        if shown.is_empty() {
            let message = if repo.error.is_some() {
                ""
            } else if panel.input.is_empty() || panel.changes_commit.is_some() {
                " No changes (the working tree is clean)"
            } else {
                " No matches"
            };
            let text = Text::from(truncate(message, cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        }
        let open = repo
            .open
            .as_deref()
            .filter(|path| shown.iter().any(|change| change.path == *path));
        let layout = ChangesLayout::of(page_cols, height, open.is_some());
        let (cols, height) = (layout.list_cols, layout.list_rows);
        clamp_scroll(panel, shown.len(), height);
        let mut y = 0;
        for (index, change) in shown.iter().enumerate().skip(panel.scroll_offset) {
            if y >= height {
                break;
            }
            let selected = index == panel.selected;
            let letter = changes::letter(change);
            let folder = changes::folder_of(&change.path);
            let name = changes::file_name(&change.path);
            let (added, removed) = repo.stats.get(&change.path).copied().unwrap_or((0, 0));
            let counts = if change.is_untracked() {
                "new".to_owned()
            } else if added + removed == 0 {
                String::new()
            } else {
                format!("+{} −{}", added, removed)
            };
            let counts_len = counts.chars().count();
            let folder_shown = if folder.is_empty() {
                String::new()
            } else {
                format!("{}/", folder)
            };
            let room = cols.saturating_sub(counts_len + 6);
            // (the name kept whole as long as it can be, the folder cut from its start)
            let name_len = name.chars().count();
            let folder_room = room.saturating_sub(name_len);
            let folder_shown = if folder_shown.chars().count() > folder_room {
                let keep = folder_room.saturating_sub(1);
                let skip = folder_shown.chars().count() - keep;
                if keep == 0 {
                    String::new()
                } else {
                    format!("…{}", folder_shown.chars().skip(skip).collect::<String>())
                }
            } else {
                folder_shown
            };
            let path = truncate(&format!("{}{}", folder_shown, name), room);
            let path_len = path.chars().count();
            let line = format!(
                " {} {}{}{} ",
                letter,
                path,
                " ".repeat(cols.saturating_sub(path_len + counts_len + 4)),
                counts
            );
            let line_len = line.chars().count();
            let mut text = Text::from(line.as_str());
            text = match letter {
                'A' => text.success_color_range(1..2),
                'D' | 'U' => text.error_color_range(1..2),
                _ => text.color_range(0, 1..2),
            };
            let folder_len = folder_shown.chars().count().min(path_len);
            text = text.dim_range(3..3 + folder_len);
            if counts_len > 0 {
                let start = line_len - counts_len - 1;
                if change.is_untracked() {
                    text = text.success_color_range(start..start + counts_len);
                } else {
                    let plus_len = format!("+{}", added).chars().count();
                    text = text
                        .success_color_range(start..start + plus_len)
                        .error_color_range(start + plus_len + 1..start + counts_len);
                }
            }
            if selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
            panel.add_hit(2 + y, 1, index);
            y += 1;
        }
        if let (Some(path), Some(diff)) = (open, layout.diff) {
            self.render_open_diff(panel, path, &diff);
        }
    }
    /// The diff of the open file of the "Git changes" page, in its part of the page: a line with
    /// its name (the border with the files), then the diff, scrolled.
    fn render_open_diff(&self, panel: &Panel, path: &str, area: &DiffArea) {
        let Some(repo) = self.git_changes.as_ref() else {
            return;
        };
        let (x, y, cols, rows) = (area.x, 2 + area.y, area.cols, area.rows);
        if area.beside {
            // (the border between the files and the diff)
            for row in 0..rows + 1 {
                let text = Text::from("│").dim_all();
                print_text_with_coordinates(text, x - 1, y + row, Some(1), None);
            }
        }
        let name = format!(" {} ", path);
        let rule = if area.beside {
            format!("{:<cols$}", truncate(&name, cols))
        } else {
            let name = truncate(&name, cols.saturating_sub(2));
            let fill = cols.saturating_sub(2 + name.chars().count());
            format!("──{}{}", name, "─".repeat(fill))
        };
        print_text_with_coordinates(Text::from(rule.as_str()).dim_all(), x, y, Some(cols), None);
        let Some(lines) = repo.diff.as_deref() else {
            let text = Text::from(truncate("     reading the diff…", cols)).dim_all();
            print_text_with_coordinates(text, x, y + 1, Some(cols), None);
            return;
        };
        let scroll = panel.diff_scroll.min(lines.len().saturating_sub(rows));
        for (row, line) in lines.iter().skip(scroll).take(rows).enumerate() {
            print_diff_line(line, x, y + 1 + row, cols);
        }
    }
    fn render_changes_header(&self, cols: usize) {
        let title = format!(" {} ", Picker::Changes.title());
        let line = match &self.git_changes {
            None => format!("{} reading…", title),
            Some(repo) => match &repo.error {
                Some(error) => format!("{} {} ({})", title, error, repo.folder),
                None => {
                    let root = repo.root.as_deref().unwrap_or(&repo.folder);
                    let name = std::path::Path::new(root)
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| root.to_owned());
                    let mut line = format!("{} {} · {} files", title, name, repo.changes.len());
                    let (added, removed) = repo.totals();
                    if added + removed > 0 {
                        line.push_str(&format!(" · +{} −{}", added, removed));
                    }
                    if let Some(branch) = &repo.branch {
                        line.push_str(&format!(" · {}", changes::branch_label(branch)));
                    }
                    match &repo.commit_status {
                        Some(Ok(status)) | Some(Err(status)) => {
                            line.push_str(&format!(" · {}", status))
                        },
                        None => {},
                    }
                    line
                },
            },
        };
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// Runs `git status` again for the "Git changes" page, in the folder of the terminal the user
    /// is in, at most every `changes::REFRESH_EVERY` seconds (unless that folder changed).
    fn refresh_git_changes(&mut self) {
        let folder = self.default_task_cwd(None);
        let now = tasks::now();
        let due = match &self.git_changes_started {
            Some((started, at)) => {
                *started != folder || now.saturating_sub(*at) >= changes::REFRESH_EVERY
            },
            None => true,
        };
        if due {
            self.git_changes_started = Some((folder.clone(), now));
            changes::start(&folder);
            // (the diff open under a file, again: an agent may be changing it)
            if let Some(repo) = self
                .git_changes
                .as_ref()
                .filter(|repo| repo.folder == folder)
            {
                if let Some(path) = repo.open.clone() {
                    let untracked = repo
                        .changes
                        .iter()
                        .any(|change| change.path == path && change.is_untracked());
                    changes::start_diff(&repo.folder, repo.root_folder(), &path, untracked);
                }
            }
        }
    }
    /// Whether one of the palette's panels shows this page.
    fn picker_open(&self, picker: Picker) -> bool {
        self.panels
            .values()
            .any(|panel| panel.view == View::Pick(picker))
    }
    /// Ctrl x on a picker page: closes the selected tab or pane, or kills the selected session.
    fn remove_selected(&mut self, panel: &mut Panel) {
        let View::Pick(picker) = panel.view else {
            return;
        };
        // (the inbox mutes the pane rather than closing it)
        if picker == Picker::Inbox || picker == Picker::Status {
            if let Some(Target::Pane(pane_id)) = self
                .picker_matches(picker, panel)
                .get(panel.selected)
                .map(|item| item.target.clone())
            {
                run_action(Action::MutePaneByPaneId { pane_id }, BTreeMap::new());
            }
            return;
        }
        let Some(item) = self
            .picker_matches(picker, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        let result = match item.target {
            Target::Tab { tab_id, .. } => {
                close_tab_with_id(tab_id as u64);
                Ok(())
            },
            Target::Pane(PaneId::Terminal(id)) => {
                close_terminal_pane(id);
                Ok(())
            },
            Target::Pane(PaneId::Plugin(id)) => {
                close_plugin_pane(id);
                Ok(())
            },
            Target::Session { current: true, .. } => {
                Err("cannot kill the current session (detach or quit instead)".to_owned())
            },
            // (the kill is done when this returns, so the scan no longer finds it)
            Target::Session { name, .. } => kill_sessions(&[name]).map(|()| self.rescan_sessions()),
            Target::DeadSession(name) => {
                delete_dead_session(&name).map(|()| self.rescan_sessions())
            },
            Target::Task(id) => tasks::delete(id).map(|tasks| self.tasks = tasks),
            // (it runs in a pane: close the pane to end it)
            Target::ClaudeSession(_) => return,
            Target::Project(path) => {
                projects::forget(&path).map(|projects| self.projects = projects)
            },
            Target::NewSession(_)
            | Target::Layout(_)
            | Target::NewTask(_)
            | Target::Agent { .. }
            | Target::Change { .. } => return,
        };
        if let Err(e) = result {
            self.status = Some(Status::Error(e));
        }
    }
    fn render_picker(&self, panel: &mut Panel, picker: Picker, height: usize, cols: usize) {
        let matches = self.picker_matches(picker, panel);
        if matches.is_empty() {
            render_no_matches(cols);
            return;
        }
        let heights: Vec<usize> = matches.iter().map(Item::height).collect();
        clamp_scroll_rows(panel, &heights, height);
        // (labels with details next to them line up; the others take the room there is)
        let label_width = matches
            .iter()
            .filter(|item| !item.detail.is_empty())
            .map(|item| item.label.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols / 2);
        let mut y = 0;
        for (index, item) in matches.iter().enumerate().skip(panel.scroll_offset) {
            if y >= height {
                break;
            }
            let selected = index == panel.selected;
            let left = if item.detail.is_empty() {
                let room = cols.saturating_sub(item.badge.chars().count() + 4);
                format!(" {}", truncate(&item.label, room))
            } else {
                let label = truncate(&item.label, label_width);
                let left = format!(" {:<label_width$}  {}", label, item.detail);
                // (the detail is cut rather than the badge left out)
                match item.badge.chars().count() {
                    0 => left,
                    badge_len => truncate(&left, cols.saturating_sub(badge_len + 3)),
                }
            };
            let left_len = left.chars().count();
            let badge_len = item.badge.chars().count();
            let line = if badge_len > 0 && left_len + badge_len + 2 <= cols {
                format!(
                    "{}{}{} ",
                    left,
                    " ".repeat(cols - left_len - badge_len - 1),
                    item.badge
                )
            } else {
                truncate(&left, cols)
            };
            let mut text = Text::from(line.as_str());
            if !item.detail.is_empty() {
                let detail_start = label_width + 3;
                text = text.dim_range(detail_start..left_len.min(cols));
            }
            if badge_len > 0 && line.chars().count() > left_len {
                let badge_start = line.chars().count() - badge_len - 1;
                text = text.color_range(1, badge_start..badge_start + badge_len);
            }
            if selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
            let first_row = y;
            y += 1;
            // the rows under it
            for more in item.more.iter() {
                if y >= height {
                    break;
                }
                let line = format!("{:<cols$}", truncate(&format!("   {}", more), cols));
                let mut text = Text::from(line.as_str()).dim_all();
                if selected {
                    text = text.selected();
                }
                print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
                y += 1;
            }
            panel.add_hit(2 + first_row, y - first_row, index);
        }
    }
    /// New floating panes are centered at half the size of the tab. We only resize when that is
    /// too small to be usable, since resizing after the pane appeared is visible as a jump.
    fn ensure_titles(&self, pane_manifest: &PaneManifest) {
        for pane in pane_manifest.panes.values().flatten() {
            if !pane.is_plugin {
                continue;
            }
            if let Some(panel) = self.panels.get(&pane.id) {
                if pane.title != title_of(&panel.view) {
                    update_title(pane.id, &panel.view);
                }
            }
        }
    }
    fn utc_offset(&self) -> i32 {
        self.utc_offset.unwrap_or(0)
    }
    /// The pane a client is focused on: in its active tab, the focused floating pane while the
    /// floating panes are shown, otherwise the focused tiled one.
    fn focused_pane(&self, client_id: Option<ClientId>) -> Option<&PaneInfo> {
        let tab = self.tabs_of(client_id).iter().find(|tab| tab.active)?;
        let panes = self.pane_manifest.panes.get(&tab.position)?;
        panes
            .iter()
            .filter(|pane| pane.is_focused && !pane.is_suppressed)
            .find(|pane| pane.is_floating == tab.are_floating_panes_visible)
    }
    /// Records the terminal pane each client is in, so that what is done from the palette (which
    /// takes the focus) can be about the pane the user was in, even a floating one.
    fn remember_focused_terminals(&mut self) {
        let clients: Vec<ClientId> = self.tabs.keys().copied().collect();
        for client_id in clients {
            if let Some(pane) = self
                .focused_pane(Some(client_id))
                .filter(|pane| !pane.is_plugin)
            {
                let id = pane.id;
                self.last_focused_terminals.insert(client_id, id);
            }
        }
    }
    /// The terminal pane the user was in before the palette opened: the one last focused if it
    /// is still there, otherwise a focused one.
    fn focused_terminal(&self, client_id: Option<ClientId>) -> Option<u32> {
        let exists = |id: u32| {
            self.pane_manifest
                .panes
                .values()
                .flatten()
                .any(|pane| !pane.is_plugin && pane.id == id)
        };
        let remembered = client_id
            .and_then(|client_id| self.last_focused_terminals.get(&client_id))
            .or_else(|| self.last_focused_terminals.values().next())
            .copied()
            .filter(|id| exists(*id));
        remembered.or_else(|| {
            let active_tab = self
                .tabs_of(client_id)
                .iter()
                .find(|tab| tab.active)
                .map(|tab| tab.position);
            let panes = self.pane_manifest.panes.get(&active_tab?)?;
            let is_focused_terminal = |pane: &&PaneInfo| pane.is_focused && !pane.is_plugin;
            // a floating palette is focused on top of the tiled pane the user was in
            panes
                .iter()
                .filter(is_focused_terminal)
                .find(|pane| !pane.is_floating)
                .or_else(|| panes.iter().find(is_focused_terminal))
                .map(|pane| pane.id)
        })
    }
    /// Where a new task runs unless changed: the working directory of the shell the user was in
    /// before the palette opened, or the one the session started in.
    fn default_task_cwd(&self, client_id: Option<ClientId>) -> String {
        self.focused_terminal(client_id)
            .and_then(|pane| get_pane_cwd(PaneId::Terminal(pane)).ok())
            .unwrap_or_else(|| get_plugin_ids().initial_cwd)
            .display()
            .to_string()
    }
    /// Runs the scheduled tasks that are due (on a timer).
    fn check_tasks(&mut self) -> RenderResponse {
        self.task_checks += 1;
        if self.task_checks % OFFSET_CHECK_EVERY == 0 {
            tasks::start_offset_detection();
        }
        self.flush_notifications();
        self.start_bridge_if_set_up();
        // other sessions may have added, changed or run tasks
        self.tasks = tasks::load();
        let now = tasks::now();
        self.refresh_usage(now);
        let due: Vec<Task> = self
            .tasks
            .iter()
            .filter(|task| task.is_due(now) && self.usage_allows(task, now))
            .cloned()
            .collect();
        for task in due {
            if tasks::claim(&task) {
                let should_change_focus_to_new_tab = false;
                self.launch_task(&task, should_change_focus_to_new_tab);
            }
        }
        self.send_ai_task_menu();
        // shows the times left
        self.render_task_views()
    }
    /// Sends the AI tasks open in this session to the plugin that asked for them (see
    /// `AI_TASK_MENU_MESSAGE`) while it shows them, if they changed since: the tasks whose last run and the Claude
    /// sessions whose pane is open here, the most recently active first - a line each, with the
    /// pane, the badge and the label separated by tabs.
    fn send_ai_task_menu(&mut self) {
        let Some((plugin_id, sent)) = &self.ai_task_menu else {
            return;
        };
        let plugin_id = *plugin_id;
        let mut open: Vec<(u64, u32, pickers::Item)> = vec![];
        for (_, item) in self.ai_task_items() {
            let found = match &item.target {
                Target::Task(id) => self.open_run_pane(*id).and_then(|pane| {
                    let task = self.tasks.iter().find(|task| task.id == *id)?;
                    Some((task.run_updated.or(task.last_run).unwrap_or(0), pane))
                }),
                Target::ClaudeSession(id) => self
                    .claude_sessions
                    .iter()
                    .find(|s| &s.id == id)
                    .filter(|s| s.is_live() && s.zellij_session == self.session_name)
                    .and_then(|s| Some((s.updated, s.pane?)))
                    .filter(|(_, pane)| self.terminal_pane(*pane).map_or(false, |p| !p.exited)),
                _ => None,
            };
            if let Some((updated, pane)) = found {
                open.push((updated, pane, item));
            }
        }
        open.sort_by_key(|(updated, _, _)| std::cmp::Reverse(*updated));
        let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines: Vec<String> = open
            .iter()
            .map(|(_, pane, item)| {
                format!(
                    "{}	{}	{}",
                    pane,
                    one_line(&item.badge),
                    one_line(&item.label)
                )
            })
            .collect();
        let payload = lines.join(
            "
",
        );
        if sent.as_deref() == Some(payload.as_str()) {
            return;
        }
        self.ai_task_menu = Some((plugin_id, Some(payload.clone())));
        pipe_message_to_plugin(
            MessageToPlugin::new(commands::AI_TASK_MENU_ITEMS_MESSAGE)
                .with_destination_plugin_id(plugin_id)
                .with_payload(payload),
        );
    }
    /// Renders the panels showing the tasks or a task, which show times left and usage.
    fn render_task_views(&self) -> RenderResponse {
        let slots: Vec<SlotId> = self
            .panels
            .iter()
            .filter(|(_, panel)| {
                matches!(panel.view, View::TaskForm(_) | View::Pick(Picker::Tasks))
            })
            .map(|(slot_id, _)| *slot_id)
            .collect();
        if slots.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(slots)
        }
    }
    /// Whether the usage lets a task run (always, if it does not wait for usage).
    fn usage_allows(&self, task: &Task, now: u64) -> bool {
        match task.usage_below {
            None => true,
            Some(below) => self
                .usage
                .as_ref()
                .map_or(false, |usage| usage.allows(below, now)),
        }
    }
    /// Reads the usage again when something needs it: every 10 seconds while a task waits for
    /// it (less often while it cannot change before a limit resets), every minute while it is
    /// only shown on a task page.
    fn refresh_usage(&mut self, now: u64) {
        let waiting: Vec<u8> = self
            .tasks
            .iter()
            .filter(|task| task.is_due(now))
            .filter_map(|task| task.usage_below)
            .collect();
        let shown = self
            .panels
            .values()
            .any(|panel| matches!(panel.view, View::TaskForm(_) | View::Pick(Picker::Tasks)));
        if waiting.is_empty() && !shown {
            return;
        }
        // another session may have read it more recently
        if let Some(shared) = usage::load() {
            if self
                .usage
                .as_ref()
                .map_or(true, |usage| shared.taken_at > usage.taken_at)
            {
                self.usage = Some(shared);
            }
        }
        let next_check = match &self.usage {
            None => 0,
            Some(usage) if waiting.is_empty() => {
                usage.taken_at + usage::SHOWN_CHECK_INTERVAL_SECONDS
            },
            Some(usage) => waiting
                .iter()
                .map(|below| usage.next_check(*below))
                .min()
                .unwrap_or(0),
        };
        let checking = self.usage_check_started.map_or(false, |started| {
            started + usage::CHECK_TIMEOUT_SECONDS > now
        });
        // a failed check is retried when its timeout is over
        if now >= next_check && !checking {
            self.usage_check_started = Some(now);
            usage::start_check();
        }
    }
    /// What the usage row and the task list say about the usage, eg. "now 65% · resets 04:09".
    fn usage_note(&self) -> String {
        let now = tasks::now();
        match (&self.usage, &self.usage_error) {
            (_, Some(error)) => error.clone(),
            (Some(usage), None) if !usage.is_outdated(now) => {
                let mut note = String::new();
                if let Some(session) = usage.session {
                    note.push_str(&format!("session {}%", session.percent.floor()));
                    if let Some(resets_at) = session.resets_at {
                        note.push_str(&format!(
                            ", resets {}",
                            tasks::format_time(resets_at, now, self.utc_offset())
                        ));
                    }
                }
                if let Some(weekly) = usage.weekly {
                    if !note.is_empty() {
                        note.push_str(" · ");
                    }
                    note.push_str(&format!("week {}%", weekly.percent.floor()));
                }
                note
            },
            _ => "checking usage…".to_owned(),
        }
    }
    /// Enter on a task: runs it right away, in a new tab we go to.
    fn run_task_now(&mut self, id: u64) {
        let Some(task) = self.tasks.iter().find(|task| task.id == id).cloned() else {
            return;
        };
        let should_change_focus_to_new_tab = true;
        self.launch_task(&task, should_change_focus_to_new_tab);
    }
    /// Runs the task's agent in a new tab, and records that it ran.
    fn launch_task(&mut self, task: &Task, should_change_focus_to_new_tab: bool) {
        // the time it starts identifies the run (eg. in what its hooks report)
        let run = tasks::now();
        let (program, args) = match task.command() {
            Ok(command) => command,
            Err(e) => {
                self.status = Some(Status::Error(e));
                return;
            },
        };
        run_in_new_tab(
            program,
            args,
            &task.cwd,
            task.tab_name(),
            should_change_focus_to_new_tab,
        );
        self.tracked_runs.insert(
            task.id,
            TrackedRun {
                run,
                tab_name: task.tab_name(),
                pane: None,
            },
        );
        let session = self.session_name.clone();
        let id = task.id;
        match tasks::update(|tasks| {
            if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
                task.last_run = Some(run);
                task.last_session = session;
                task.last_pane = None;
                task.run_status = Some(RunStatus::Running);
                task.run_updated = Some(run);
                task.finished_before = false;
            }
        }) {
            Ok(tasks) => self.tasks = tasks,
            Err(e) => self.status = Some(Status::Error(e)),
        }
    }
    /// Records how a run is going (saved for every session to see), and tells about it when it
    /// first finished.
    fn report_run(&mut self, task_id: u64, run: u64, status: RunStatus) {
        let now = tasks::now();
        let mut finished = None;
        let result = tasks::update(|tasks| {
            if let Some(task) = tasks.iter_mut().find(|task| task.id == task_id) {
                if task.report(run, status, now) {
                    finished = Some(task.clone());
                }
            }
        });
        match result {
            Ok(tasks) => self.tasks = tasks,
            Err(e) => self.status = Some(Status::Error(e)),
        }
        if let Some(task) = finished {
            let title = match status {
                RunStatus::Exited(Some(code)) if code != 0 => {
                    format!("AI task failed (exit code {})", code)
                },
                RunStatus::Exited(_) => "AI task finished".to_owned(),
                RunStatus::Failed => "AI task stopped (API error)".to_owned(),
                _ => "AI task done".to_owned(),
            };
            if self.is_in_focused_pane(task.last_session.as_deref(), task.last_pane) {
                return;
            }
            let prompt = task.prompt.split_whitespace().collect::<Vec<_>>().join(" ");
            let program = tasks::build_command(&task.agent, "")
                .ok()
                .map(|(program, _)| program);
            self.pending_notifications.push((title, prompt, program));
        }
    }
    /// Whether AI work in this pane should not be told about: it is the pane the user is in, and
    /// the `ai_notifications_focused_pane` option is off.
    fn is_in_focused_pane(&self, zellij_session: Option<&str>, pane: Option<u32>) -> bool {
        let setting = self.current_value("ai_notifications_focused_pane");
        if setting.as_deref() != Some("false") {
            return false;
        }
        let Some(pane) = pane else {
            return false;
        };
        if zellij_session.is_some() && zellij_session != self.session_name.as_deref() {
            return false;
        }
        self.tabs
            .keys()
            .any(|client_id| self.focused_terminal(Some(*client_id)) == Some(pane))
    }
    /// Tells (with a system notification) when an AI agent in a pane of this session finished its
    /// turn or waits for someone, as the status it reports says (see `agent_turn`): Claude Code,
    /// Antigravity and OpenCode alike, with no hooks. Not for the panes of AI tasks (`report_run`
    /// tells about those), nor when a Claude session the hooks track finished (their events tell
    /// about it), nor with `ai_notifications "tasks"`. Nothing is told about the status the panes
    /// already had when the palette started.
    fn notify_agent_turns(&mut self, manifest: &PaneManifest) {
        let panes: Vec<&PaneInfo> = manifest
            .panes
            .values()
            .flatten()
            .filter(|pane| !pane.is_plugin)
            .collect();
        let records: BTreeMap<u32, ProgramStatusRecord> = panes
            .iter()
            .filter_map(|pane| {
                let root = pane.program_status.iter().find(|r| r.is_root())?;
                Some((pane.id, root.clone()))
            })
            .collect();
        let Some(before) = self.agent_records.replace(records.clone()) else {
            return;
        };
        // how the AI tasks in these panes are going, from their agent's status: every agent's
        // run is known to be done this way (not only Claude's, whose hooks say so too)
        let mut runs = vec![];
        for (task_id, tracked) in &self.tracked_runs {
            let Some(pane) = tracked.pane else {
                continue;
            };
            let (before, after) = (before.get(&pane), records.get(&pane));
            let status = match agent_turn(before, after) {
                Some(AgentTurn::Finished(_)) => Some(RunStatus::Done),
                Some(AgentTurn::Failed(_)) => Some(RunStatus::Failed),
                // (working again on what was typed in it since)
                _ if after.map(|r| r.state()) == Some(ProgramState::Working)
                    && before.map(|r| r.state()) != Some(ProgramState::Working)
                    && after
                        .and_then(|r| r.app.as_deref())
                        .and_then(AiAgent::from_status_app)
                        .is_some() =>
                {
                    Some(RunStatus::Running)
                },
                _ => None,
            };
            if let Some(status) = status {
                runs.push((*task_id, tracked.run, status));
            }
        }
        for (task_id, run, status) in runs {
            self.report_run(task_id, run, status);
        }
        if self.ai_notifications.as_deref() == Some("tasks") {
            self.flush_notifications();
            return;
        }
        for pane in panes {
            let Some(turn) = agent_turn(before.get(&pane.id), records.get(&pane.id)) else {
                continue;
            };
            let is_task = self
                .tracked_runs
                .values()
                .any(|tracked| tracked.pane == Some(pane.id));
            let (agent, title) = match turn {
                AgentTurn::Finished(agent) => (agent, format!("{} finished", agent.label())),
                AgentTurn::Failed(agent) => (agent, format!("{} stopped (error)", agent.label())),
                AgentTurn::NeedsInput(agent) => (agent, format!("{} needs input", agent.label())),
            };
            if is_task || self.is_in_focused_pane(None, Some(pane.id)) {
                continue;
            }
            // what it says (eg. the permission it asks for, or agy's reply), else the pane's title
            let body = records
                .get(&pane.id)
                .and_then(|record| record.msg.clone())
                .unwrap_or_else(|| pane.title.clone());
            let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
            self.pending_notifications
                .push((title, body, Some(agent.program().to_owned())));
        }
        self.flush_notifications();
    }
    /// Shows the notifications queued by `report_run` (which can happen while handling a
    /// message, where starting a command would hold up its sender).
    fn flush_notifications(&mut self) {
        for (title, body, program) in self.pending_notifications.drain(..) {
            notify::notify(
                &title,
                &body,
                program.as_deref(),
                self.notification_duration.as_deref(),
            );
        }
    }
    /// Follows the panes of the runs started from this session: finds the pane of a run in the
    /// tab opened for it, and reports the run as exited once that pane exits (or is closed).
    /// Returns whether a run changed.
    fn track_runs(&mut self) -> bool {
        if self.tracked_runs.is_empty() {
            return false;
        }
        let claimed: Vec<u32> = self
            .tracked_runs
            .values()
            .filter_map(|tracked| tracked.pane)
            .collect();
        let tabs: Vec<TabInfo> = self.tabs.values().next().cloned().unwrap_or_default();
        let mut exited = vec![];
        let mut found = vec![];
        for (task_id, tracked) in self.tracked_runs.iter_mut() {
            match tracked.pane {
                None => {
                    // the newest terminal pane in a tab with its name, not taken by another run
                    tracked.pane = tabs
                        .iter()
                        .filter(|tab| tab.name == tracked.tab_name)
                        .filter_map(|tab| self.pane_manifest.panes.get(&tab.position))
                        .flatten()
                        .filter(|pane| !pane.is_plugin && !claimed.contains(&pane.id))
                        .map(|pane| pane.id)
                        .max();
                    if let Some(pane) = tracked.pane {
                        found.push((*task_id, tracked.run, pane));
                    }
                },
                Some(id) => {
                    let pane = self
                        .pane_manifest
                        .panes
                        .values()
                        .flatten()
                        .find(|pane| !pane.is_plugin && pane.id == id);
                    match pane {
                        Some(pane) if pane.exited => {
                            exited.push((*task_id, tracked.run, pane.exit_status))
                        },
                        // closed
                        None => exited.push((*task_id, tracked.run, None)),
                        Some(_) => {},
                    }
                },
            }
        }
        // (so that its Claude session can be told apart, and its pane found again)
        if !found.is_empty() {
            match tasks::update(|tasks| {
                for (task_id, run, pane) in &found {
                    if let Some(task) = tasks
                        .iter_mut()
                        .find(|task| task.id == *task_id && task.last_run == Some(*run))
                    {
                        task.last_pane = Some(*pane);
                    }
                }
            }) {
                Ok(tasks) => self.tasks = tasks,
                Err(e) => self.status = Some(Status::Error(e)),
            }
        }
        for (task_id, run, exit_status) in &exited {
            self.tracked_runs.remove(task_id);
            self.report_run(*task_id, *run, RunStatus::Exited(*exit_status));
        }
        !exited.is_empty()
    }
    /// The pane of the task's last run, if it is still open in this session.
    fn open_run_pane(&self, task_id: u64) -> Option<u32> {
        let pane = match self.tracked_runs.get(&task_id).and_then(|run| run.pane) {
            Some(pane) => pane,
            // (eg. started before the palette was reloaded)
            None => {
                let task = self.tasks.iter().find(|task| task.id == task_id)?;
                if task.last_session.is_none() || task.last_session != self.session_name {
                    return None;
                }
                task.last_pane?
            },
        };
        self.terminal_pane(pane).map(|_| pane)
    }
    /// A terminal pane of this session.
    fn terminal_pane(&self, id: u32) -> Option<&PaneInfo> {
        self.pane_manifest
            .panes
            .values()
            .flatten()
            .find(|pane| !pane.is_plugin && pane.id == id)
    }
    /// The AI tasks and Claude sessions, with where each is at (see `pickers::ai_task_items`).
    fn ai_task_items(&self) -> Vec<(TaskState, pickers::Item)> {
        let now = tasks::now();
        pickers::ai_task_items(
            &self.tasks,
            &self.claude_sessions,
            self.session_name.as_deref(),
            now,
            self.utc_offset(),
            |task: &Task| self.usage_allows(task, now),
        )
    }
    /// Tab (`1`) or Shift Tab (`-1`) on the task list: the next filter - all tasks, or the ones
    /// in a state (that some are in).
    fn cycle_task_filter(&self, panel: &mut Panel, step: isize) {
        let items = self.ai_task_items();
        let mut filters = vec![None];
        filters.extend(
            TaskState::ALL
                .iter()
                .filter(|state| {
                    panel.task_filter == Some(**state) || items.iter().any(|(s, _)| s == *state)
                })
                .map(|state| Some(*state)),
        );
        let index = filters
            .iter()
            .position(|filter| *filter == panel.task_filter)
            .unwrap_or(0) as isize;
        panel.task_filter = filters[(index + step).rem_euclid(filters.len() as isize) as usize];
        panel.selected = 0;
        panel.scroll_offset = 0;
    }
    /// Enter (or, with `new_tab`, Ctrl r) on a Claude session: goes to it if it runs in a pane we
    /// can reach (in this Zellij session or another one), and otherwise continues it in a new tab -
    /// as a fork if it may still be running somewhere.
    fn open_claude_session(&mut self, id: &str, new_tab: bool) {
        let Some(session) = self.claude_sessions.iter().find(|s| s.id == id).cloned() else {
            return;
        };
        if let (false, true, Some(name), Some(pane)) = (
            new_tab,
            session.is_live(),
            &session.zellij_session,
            session.pane,
        ) {
            if Some(name) == self.session_name.as_ref() {
                if self.terminal_pane(pane).map_or(false, |p| !p.exited) {
                    go_to(Target::Pane(PaneId::Terminal(pane)));
                    return;
                }
            } else if self.sessions.iter().any(|s| &s.name == name) {
                let is_plugin = false;
                switch_session_with_focus(name, None, Some((pane, is_plugin)));
                return;
            }
        }
        let fork = session.is_live();
        let (program, args) = claude_sessions::resume_command(&session, fork);
        let should_change_focus_to_new_tab = true;
        run_in_new_tab(
            program,
            args,
            &session.cwd,
            session.tab_name(),
            should_change_focus_to_new_tab,
        );
    }
    /// The Claude sessions running in this Zellij session's panes: the server tells which
    /// conversation each agent pane holds (`PaneInfo::agent_conversation`), and the pane's
    /// OSC 7501 status how it goes.
    fn update_claude_sessions(&mut self) {
        let now = tasks::now();
        let before = std::mem::take(&mut self.claude_sessions);
        let mut sessions = vec![];
        for pane in self.pane_manifest.panes.values().flatten() {
            let Some(conversation) = pane
                .agent_conversation
                .as_ref()
                .filter(|c| c.agent == "claude" && !pane.is_plugin && !pane.exited)
            else {
                continue;
            };
            let record = pane.program_status.iter().find(|r| r.is_root());
            let (state, activity) = match record.map(|r| r.state()) {
                Some(ProgramState::Working) => (
                    claude_sessions::SessionState::Working,
                    record.and_then(|r| r.msg.clone()),
                ),
                Some(ProgramState::Blocked) => (
                    claude_sessions::SessionState::NeedsInput,
                    record.and_then(|r| r.msg.clone()),
                ),
                _ => (claude_sessions::SessionState::Idle, None),
            };
            let earlier = before.iter().find(|s| s.id == conversation.id);
            let task_run = self
                .tracked_runs
                .iter()
                .find(|(_, tracked)| tracked.pane == Some(pane.id))
                .map(|(task_id, tracked)| (*task_id, tracked.run));
            let changed = earlier.map_or(true, |e| e.state != state || e.activity != activity);
            sessions.push(Session {
                id: conversation.id.clone(),
                cwd: conversation.cwd.clone().unwrap_or_default(),
                zellij_session: self.session_name.clone(),
                pane: Some(pane.id),
                state,
                activity,
                first_prompt: None,
                last_prompt: None,
                claude_title: conversation
                    .title
                    .clone()
                    .or_else(|| Some(pane.title.clone()).filter(|t| !t.trim().is_empty())),
                started: earlier.map_or(now, |e| e.started),
                updated: if changed {
                    now
                } else {
                    earlier.map_or(now, |e| e.updated)
                },
                last_event: 0,
                transcript: None,
                task_run,
                process: None,
            });
        }
        self.claude_sessions = sessions;
    }
    /// Ctrl r on the task list: run the selected task again (rather than go to its last run), or
    /// continue the selected Claude session in a new tab.
    fn rerun_selected_task(&mut self, slot_id: SlotId, panel: &mut Panel) {
        if panel.view != View::Pick(Picker::Tasks) {
            return;
        }
        let Some(item) = self
            .picker_matches(Picker::Tasks, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        match item.target {
            Target::Task(id) => {
                close(slot_id);
                self.run_task_now(id);
            },
            Target::ClaudeSession(id) => {
                close(slot_id);
                let new_tab = true;
                self.open_claude_session(&id, new_tab);
            },
            _ => {},
        }
    }
    /// Ctrl d on the task list: everything about the selected task or session, and what its Claude
    /// session used (added up from its transcript now).
    fn show_selected_details(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let View::Pick(picker @ (Picker::Tasks | Picker::Projects)) = panel.view else {
            return;
        };
        let Some(item) = self
            .picker_matches(picker, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        if !matches!(
            item.target,
            Target::Task(_) | Target::ClaudeSession(_) | Target::Project(_)
        ) {
            return;
        }
        self.add_up_stats(&item.target);
        let selected = panel.selected;
        set_view(
            slot_id,
            panel,
            View::Details {
                of: item.target,
                selected,
            },
        );
    }
    /// The Claude session of a task (its last run's) or a session.
    fn session_of(&self, target: &Target) -> Option<&Session> {
        match target {
            Target::Task(id) => {
                let task = self.tasks.iter().find(|task| task.id == *id)?;
                pickers::run_session(task, &self.claude_sessions)
            },
            Target::ClaudeSession(id) => self.claude_sessions.iter().find(|s| &s.id == id),
            _ => None,
        }
    }
    /// Starts adding up what the session of `target` used, from its transcript.
    fn add_up_stats(&mut self, target: &Target) {
        if let Target::Project(path) = target {
            self.project_stats.remove(path);
            projects::start_stats(path);
            return;
        }
        let Some(session) = self.session_of(target) else {
            return;
        };
        let (id, transcript) = (session.id.clone(), session.transcript.clone());
        let state = match &self.host_cache_dir {
            Some(cache_dir) => {
                claude_sessions::start_stats(&id, transcript.as_deref(), cache_dir.windows);
                StatsState::Adding
            },
            None => StatsState::Failed("the palette is still starting, try again".to_owned()),
        };
        self.session_stats.insert(id, state);
    }
    /// Renders the panels showing details (whose stats may have come in).
    fn render_details(&self) -> RenderResponse {
        let slots: Vec<SlotId> = self
            .panels
            .iter()
            .filter(|(_, panel)| matches!(panel.view, View::Details { .. }))
            .map(|(slot_id, _)| *slot_id)
            .collect();
        if slots.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(slots)
        }
    }
    fn render_details_view(&self, of: &Target, rows: usize, cols: usize) {
        if let Target::Project(path) = of {
            self.render_project_details(path, rows, cols);
            return;
        }
        let now = tasks::now();
        let offset = self.utc_offset();
        let time = |at: u64| {
            format!(
                "{} ({} ago)",
                tasks::format_time(at, now, offset),
                tasks::format_duration(now.saturating_sub(at))
            )
        };
        // where it is at, as the list says
        let listed = self
            .ai_task_items()
            .into_iter()
            .find(|(_, item)| &item.target == of);
        let (title, prompt) = match of {
            Target::Task(id) => (
                " AI task ",
                self.tasks
                    .iter()
                    .find(|t| t.id == *id)
                    .map(|t| t.prompt.clone()),
            ),
            _ => (
                " Claude session ",
                self.session_of(of)
                    .map(|s| s.first_prompt.clone().unwrap_or_default()),
            ),
        };
        let Some(prompt) = prompt else {
            let text = Text::from(truncate(" It is gone (deleted or forgotten)", cols)).dim_all();
            print_text_with_coordinates(text, 0, 0, Some(cols), None);
            return;
        };
        let header = match &listed {
            Some((state, item)) => format!("{} {} · {}", title, state.label(), item.badge),
            None => title.to_owned(),
        };
        let text = Text::from(truncate(&header, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);

        let mut lines: Vec<(&str, String)> = vec![];
        // the prompt, on a few rows
        let width = cols.saturating_sub(14).max(10);
        let words = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        let chars: Vec<char> = words.chars().collect();
        for (i, chunk) in chars.chunks(width).take(4).enumerate() {
            lines.push((if i == 0 { "Prompt" } else { "" }, chunk.iter().collect()));
        }
        if let Target::Task(id) = of {
            if let Some(task) = self.tasks.iter().find(|t| t.id == *id) {
                lines.push(("Agent", task.agent.clone()));
                lines.push(("Directory", task.cwd.clone()));
                if let Some(at) = task.at.filter(|_| task.usage_below.is_none()) {
                    lines.push(("Runs", tasks::format_time(at, now, offset)));
                }
                if let Some(below) = task.usage_below {
                    lines.push((
                        "Runs",
                        format!("when the session usage is below {}%", below),
                    ));
                }
                match task.last_run {
                    Some(run) => {
                        let mut ran = time(run);
                        if let Some(session) = &task.last_session {
                            ran.push_str(&format!(" in session {}", session));
                        }
                        lines.push(("Last run", ran));
                    },
                    None => lines.push(("Last run", "not run yet".to_owned())),
                }
            }
        }
        let session = self.session_of(of);
        match session {
            Some(session) => {
                lines.push(("Session", session.id.clone()));
                if let Target::ClaudeSession(_) = of {
                    lines.push(("Directory", session.cwd.clone()));
                }
                let place = match (&session.zellij_session, session.pane) {
                    (Some(name), Some(pane)) => format!("Zellij session {}, pane {}", name, pane),
                    (Some(name), None) => format!("Zellij session {}", name),
                    _ => "outside Zellij".to_owned(),
                };
                lines.push(("Runs in", place));
                lines.push(("Started", time(session.started)));
                lines.push(("Last event", time(session.updated)));
                if let Some(last) = &session.last_prompt {
                    let last = last.split_whitespace().collect::<Vec<_>>().join(" ");
                    lines.push(("Last prompt", last));
                }
            },
            None => lines.push((
                "Session",
                "no Claude session is known for it (only runs of claude since the session hooks \
                 are tracked)"
                    .to_owned(),
            )),
        }
        // what the session used
        if let Some(session) = session {
            let stats = self.session_stats.get(&session.id);
            let transcript = match stats {
                Some(StatsState::Done(stats)) => stats.transcript.clone(),
                _ => None,
            }
            .or_else(|| session.transcript.clone());
            if let Some(transcript) = transcript {
                lines.push(("Transcript", transcript));
            }
            match stats {
                None => {},
                Some(StatsState::Adding) => {
                    lines.push(("Usage", "adding up the transcript…".to_owned()))
                },
                Some(StatsState::Failed(e)) => lines.push(("Usage", format!("✗ {}", e))),
                Some(StatsState::Done(stats)) => {
                    lines.push((
                        "Tokens",
                        format!(
                            "{} in · {} out",
                            claude_sessions::format_count(stats.tokens_in()),
                            claude_sessions::format_count(stats.tokens_out())
                        ),
                    ));
                    for m in &stats.models {
                        let cost = m
                            .cost()
                            .map(|cost| format!(" · ${:.2}", cost))
                            .unwrap_or_else(|| " · price unknown".to_owned());
                        lines.push(("", format!("{}{}", m.model, cost)));
                        lines.push((
                            "",
                            format!(
                                "  {} new · {} cache writes · {} cache reads · {} out",
                                claude_sessions::format_count(m.input),
                                claude_sessions::format_count(m.cache_write_5m + m.cache_write_1h),
                                claude_sessions::format_count(m.cache_read),
                                claude_sessions::format_count(m.output)
                            ),
                        ));
                    }
                    let (cost, complete) = stats.cost();
                    lines.push((
                        "Cost",
                        format!(
                            "{}${:.2} at API prices",
                            if complete { "≈" } else { "≥" },
                            cost
                        ),
                    ));
                    lines.push((
                        "Lines",
                        format!(
                            "+{} -{} (by the Edit and Write tools)",
                            stats.lines_added, stats.lines_removed
                        ),
                    ));
                },
            }
        }
        let height = rows.saturating_sub(3);
        for (row, (label, value)) in lines.iter().take(height).enumerate() {
            let line = format!(" {:<12} {}", label, value);
            let line = if value.contains('/') || value.contains('\\') {
                // (paths: their end says more)
                let room = cols.saturating_sub(14);
                format!(" {:<12} {}", label, truncate_start(value, room))
            } else {
                truncate(&line, cols)
            };
            let text = Text::from(line.as_str()).dim_range(0..13.min(line.chars().count()));
            print_text_with_coordinates(text, 0, 2 + row, Some(cols), None);
        }
    }
    /// Ctrl e on the task list: edit the selected task.
    fn edit_selected_task(&mut self, slot_id: SlotId, panel: &mut Panel) {
        if panel.view != View::Pick(Picker::Tasks) {
            return;
        }
        let Some(item) = self
            .picker_matches(Picker::Tasks, panel)
            .get(panel.selected)
            .cloned()
        else {
            return;
        };
        let Target::Task(id) = item.target else {
            return;
        };
        if let Some(task) = self.tasks.iter().find(|task| task.id == id) {
            let form = TaskForm::edit(task, tasks::now(), self.utc_offset(), true);
            set_view(slot_id, panel, View::TaskForm(form));
        }
    }
    fn handle_task_form_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        key: &KeyWithModifier,
    ) -> bool {
        let View::TaskForm(form) = &mut panel.view else {
            return false;
        };
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let plain = key.has_no_modifiers();
        let now = tasks::now();
        let offset = self.utc_offset();
        match key.bare_key {
            BareKey::Esc => {
                if form.from_list {
                    set_view(slot_id, panel, View::Pick(Picker::Tasks));
                } else if panel.close_on_back {
                    close(slot_id);
                } else {
                    set_view(slot_id, panel, View::Palette);
                }
                return true;
            },
            BareKey::Char('c') if ctrl => {
                close(slot_id);
                return true;
            },
            BareKey::Char('s') if ctrl => {
                self.save_task_form(slot_id, panel, false);
                return true;
            },
            BareKey::Char('r') if ctrl => {
                self.save_task_form(slot_id, panel, true);
                return true;
            },
            BareKey::Tab if key.has_modifiers(&[KeyModifier::Shift]) => {
                form.move_field(-1, true);
                return true;
            },
            BareKey::Tab if plain => {
                form.move_field(1, true);
                return true;
            },
            _ => {},
        }
        // when to be told about the run: the arrows (or space) change it
        if form.field == Field::Notify {
            match key.bare_key {
                BareKey::Left | BareKey::Right | BareKey::Char(' ') if plain => {
                    form.notify_every_turn = !form.notify_every_turn
                },
                BareKey::Enter if plain => self.save_task_form(slot_id, panel, false),
                BareKey::Up if plain => form.move_field(-1, false),
                _ => return false,
            }
            return true;
        }
        // the day, hour, minute and usage: the arrows change them
        let on_usage = form.field == Field::Usage;
        if form.field.when_part().is_some() || on_usage {
            match key.bare_key {
                BareKey::Right if plain && on_usage => form.step_usage(1),
                BareKey::Left if plain && on_usage => form.step_usage(-1),
                BareKey::Up if plain && on_usage => form.move_field(-1, false),
                BareKey::Right if plain => form.step_when(1, now, offset),
                BareKey::Left if plain => form.step_when(-1, now, offset),
                BareKey::PageUp if plain => form.step_when(7, now, offset),
                BareKey::PageDown if plain => form.step_when(-7, now, offset),
                BareKey::Char(c) if plain && c.is_ascii_digit() => {
                    form.type_when_digit(c, now, offset)
                },
                BareKey::Backspace | BareKey::Delete if plain => form.clear_when(),
                BareKey::Enter if plain => self.save_task_form(slot_id, panel, false),
                // up to the field above the time
                BareKey::Up if plain => form.field = Field::Agent,
                _ => return false,
            }
            return true;
        }
        let is_prompt = form.field == Field::Prompt;
        let width = form.prompt_width;
        match key.bare_key {
            BareKey::Enter if plain && is_prompt => form.prompt.insert('\n'),
            BareKey::Enter if plain => form.move_field(1, false),
            BareKey::Up if plain => {
                if !(is_prompt && form.prompt.vertical(-1, width)) {
                    form.move_field(-1, false);
                }
            },
            BareKey::Down if plain => {
                if !(is_prompt && form.prompt.vertical(1, width)) {
                    form.move_field(1, false);
                }
            },
            _ => {
                // a word of the directory is one of its path components
                let is_path = form.field == Field::Directory;
                let Some(edit) = form.text_field() else {
                    return false;
                };
                let word = ctrl || key.has_modifiers(&[KeyModifier::Alt]);
                match key.bare_key {
                    BareKey::Left if word && is_path => edit.path_component_left(),
                    BareKey::Right if word && is_path => edit.path_component_right(),
                    BareKey::Char('w') | BareKey::Char('h') if ctrl && is_path => {
                        edit.delete_path_component()
                    },
                    BareKey::Backspace if word && is_path => edit.delete_path_component(),
                    BareKey::Left if word => edit.word_left(),
                    BareKey::Right if word => edit.word_right(),
                    BareKey::Left if plain => edit.left(),
                    BareKey::Right if plain => edit.right(),
                    BareKey::Home if plain => edit.home(),
                    BareKey::End if plain => edit.end(),
                    BareKey::Char('a') if ctrl => edit.home(),
                    BareKey::Char('e') if ctrl => edit.end(),
                    BareKey::Backspace if plain => edit.backspace(),
                    BareKey::Delete if plain => edit.delete(),
                    BareKey::Char('u') if ctrl => edit.delete_to_line_start(),
                    BareKey::Char('w') | BareKey::Char('h') if ctrl => edit.delete_word(),
                    BareKey::Backspace if word => edit.delete_word(),
                    BareKey::Char(c) if plain || key.has_modifiers(&[KeyModifier::Shift]) => {
                        edit.insert(c)
                    },
                    _ => return false,
                }
            },
        }
        true
    }
    fn handle_setting_editor_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        key: &KeyWithModifier,
    ) -> bool {
        let View::SettingEditor(editor) = &mut panel.view else {
            return false;
        };
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let plain = key.has_no_modifiers();
        let word = ctrl || key.has_modifiers(&[KeyModifier::Alt]);
        let width = editor.width;
        let index = editor.index;
        let edit = &mut editor.edit;
        match key.bare_key {
            BareKey::Esc => set_view(slot_id, panel, View::Palette),
            BareKey::Char('c') if ctrl => close(slot_id),
            BareKey::Char('s') if ctrl => {
                let value = edit.text();
                self.save_setting(slot_id, panel, index, &value);
            },
            BareKey::Char('r') if ctrl => {
                if let SettingKind::TextWithDefault(default) = SETTINGS[index].kind {
                    *edit = TextEdit::new(default);
                    edit.to_start();
                }
            },
            BareKey::Enter if plain => edit.insert('\n'),
            BareKey::Tab if plain => (0..4).for_each(|_| edit.insert(' ')),
            BareKey::Up if plain => {
                edit.vertical(-1, width);
            },
            BareKey::Down if plain => {
                edit.vertical(1, width);
            },
            BareKey::PageUp if plain => (0..10).for_each(|_| {
                edit.vertical(-1, width);
            }),
            BareKey::PageDown if plain => (0..10).for_each(|_| {
                edit.vertical(1, width);
            }),
            BareKey::Left if word => edit.word_left(),
            BareKey::Right if word => edit.word_right(),
            BareKey::Left if plain => edit.left(),
            BareKey::Right if plain => edit.right(),
            BareKey::Home if plain => edit.home(),
            BareKey::End if plain => edit.end(),
            BareKey::Char('a') if ctrl => edit.home(),
            BareKey::Char('e') if ctrl => edit.end(),
            BareKey::Backspace if plain => edit.backspace(),
            BareKey::Delete if plain => edit.delete(),
            BareKey::Char('u') if ctrl => edit.delete_to_line_start(),
            BareKey::Char('w') | BareKey::Char('h') if ctrl => edit.delete_word(),
            BareKey::Backspace if word => edit.delete_word(),
            BareKey::Char(c) if plain || key.has_modifiers(&[KeyModifier::Shift]) => edit.insert(c),
            _ => return false,
        }
        true
    }
    fn render_setting_editor(&self, editor: &mut SettingEditor, rows: usize, cols: usize) {
        let setting = &SETTINGS[editor.index];
        let title = format!(" {} ", setting.key);
        let is_default = matches!(
            setting.kind,
            SettingKind::TextWithDefault(default) if editor.edit.text() == default
        );
        let line = format!(
            "{} {}{}",
            title,
            setting.label.trim_start_matches("Set "),
            if is_default { " - the default" } else { "" }
        );
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        // the text, between the header and the footer, after a gutter ("│ ") and with room for
        // the cursor after the last character
        let height = rows.saturating_sub(3).max(1);
        let text_x = 2;
        let width = cols.saturating_sub(text_x + 1).max(1);
        editor.width = width;
        let edit = &editor.edit;
        let text_rows = edit.rows(width);
        let (cursor_row, cursor_column) = edit.cursor_position(&text_rows);
        let first_row = (cursor_row + 1).saturating_sub(height);
        for screen_row in 0..height {
            let y = 1 + screen_row;
            let index = first_row + screen_row;
            let gutter = if screen_row == 0 && first_row > 0 {
                "↑ "
            } else if screen_row == height - 1 && index + 1 < text_rows.len() {
                "↓ "
            } else if index < text_rows.len() {
                "│ "
            } else {
                "  "
            };
            print_text_with_coordinates(Text::from(gutter).dim_all(), 0, y, None, None);
            if let Some(row) = text_rows.get(index) {
                let line: String = edit.chars()[row.start..row.end].iter().collect();
                print_text_with_coordinates(Text::from(line), text_x, y, Some(width), None);
            }
            if index == cursor_row {
                let under = edit
                    .chars()
                    .get(edit.cursor())
                    .filter(|c| **c != '\n')
                    .copied()
                    .unwrap_or(' ');
                print_cursor(under, text_x + cursor_column, y);
            }
        }
    }
    /// Saves the task being edited, and runs it right away if `run_now`.
    fn save_task_form(&mut self, slot_id: SlotId, panel: &mut Panel, run_now: bool) {
        let View::TaskForm(form) = &panel.view else {
            return;
        };
        let now = tasks::now();
        let task = match form.to_task(now, self.utc_offset()) {
            Ok(task) => task,
            Err(e) => {
                self.status = Some(Status::Error(e));
                return;
            },
        };
        let saved = task.clone();
        match tasks::update(|tasks| tasks::upsert(tasks, saved)) {
            Ok(tasks) => self.tasks = tasks,
            Err(e) => {
                self.status = Some(Status::Error(e));
                return;
            },
        }
        if run_now {
            close(slot_id);
            self.run_task_now(task.id);
            return;
        }
        self.status = Some(Status::Done(match task.at {
            Some(at) => format!(
                "Scheduled for {} (in {})",
                tasks::format_time(at, now, self.utc_offset()),
                tasks::format_duration(at.saturating_sub(now))
            ),
            None => "Saved - pick it from the list to run it".to_owned(),
        }));
        set_view(slot_id, panel, View::Pick(Picker::Tasks));
        // on the saved task
        if let Some(position) = self
            .picker_matches(Picker::Tasks, panel)
            .iter()
            .position(|item| item.target == Target::Task(task.id))
        {
            panel.selected = position;
        }
    }
    fn render_task_form(&self, form: &mut TaskForm, rows: usize, cols: usize) {
        const LABEL_WIDTH: usize = 11;
        let title = match form.id {
            Some(_) => " Edit AI task ",
            None => " New AI task ",
        };
        let line = format!("{} runs the agent in a new tab", title);
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let focused_field = form.field;
        let label = |field: Field, first_row: bool| {
            let label = if first_row { field.label() } else { "" };
            let prefix = format!(" {:<LABEL_WIDTH$}", label);
            let text = Text::from(prefix.as_str());
            if field.label() == focused_field.label() {
                text.color_all(3)
            } else {
                text.dim_all()
            }
        };
        let text_x = 1 + LABEL_WIDTH;
        // the prompt: as many rows as fit (between the other fields and the summary)
        let prompt_height = rows.saturating_sub(11).clamp(1, 12);
        // the gutter ("│ ") and room for the cursor after the last character
        let prompt_x = text_x + 2;
        let prompt_width = cols.saturating_sub(prompt_x + 1).max(1);
        form.prompt_width = prompt_width;
        let prompt_focused = form.field == Field::Prompt;
        let prompt_rows = form.prompt.rows(prompt_width);
        let (cursor_row, cursor_column) = form.prompt.cursor_position(&prompt_rows);
        // keeps the cursor in view, showing the end of the text when it is not focused
        let focus_row = if prompt_focused {
            cursor_row
        } else {
            prompt_rows.len().saturating_sub(1)
        };
        let first_row = (focus_row + 1).saturating_sub(prompt_height);
        let first_row = if prompt_focused { first_row } else { 0 };
        for screen_row in 0..prompt_height {
            let y = 2 + screen_row;
            print_text_with_coordinates(label(Field::Prompt, screen_row == 0), 0, y, None, None);
            let index = first_row + screen_row;
            let gutter = if screen_row == 0 && first_row > 0 {
                "↑ "
            } else if screen_row == prompt_height - 1 && index + 1 < prompt_rows.len() {
                "↓ "
            } else {
                "│ "
            };
            print_text_with_coordinates(Text::from(gutter).dim_all(), text_x, y, None, None);
            if form.prompt.is_empty() && screen_row == 0 {
                let placeholder = Text::from(truncate(
                    "what the agent should do (<Enter> adds a line)",
                    prompt_width,
                ))
                .dim_all();
                print_text_with_coordinates(placeholder, prompt_x, y, Some(prompt_width), None);
            } else if let Some(row) = prompt_rows.get(index) {
                let line: String = form.prompt.chars()[row.start..row.end].iter().collect();
                print_text_with_coordinates(
                    Text::from(line),
                    prompt_x,
                    y,
                    Some(prompt_width),
                    None,
                );
            }
            if prompt_focused && index == cursor_row {
                let under = form
                    .prompt
                    .chars()
                    .get(form.prompt.cursor())
                    .filter(|c| **c != '\n')
                    .copied()
                    .unwrap_or(' ');
                print_cursor(under, prompt_x + cursor_column, y);
            }
        }
        let mut y = 2 + prompt_height;
        // one-line fields scroll sideways to keep the cursor in view
        for (field, placeholder) in [
            (Field::Directory, "where to run it"),
            (Field::Agent, tasks::DEFAULT_AGENT),
        ] {
            print_text_with_coordinates(label(field, true), 0, y, None, None);
            let edit = if field == Field::Directory {
                &form.cwd
            } else {
                &form.agent
            };
            let width = cols.saturating_sub(text_x + 1).max(1);
            let focused = form.field == field;
            if edit.is_empty() {
                let text = Text::from(truncate(placeholder, width)).dim_all();
                print_text_with_coordinates(text, text_x, y, Some(width), None);
            } else {
                let start = if focused {
                    (edit.cursor() + 1).saturating_sub(width)
                } else {
                    0
                };
                let visible: String = edit.chars()[start..].iter().take(width).collect();
                print_text_with_coordinates(Text::from(visible), text_x, y, Some(width), None);
            }
            if focused {
                let under = edit.chars().get(edit.cursor()).copied().unwrap_or(' ');
                let start = (edit.cursor() + 1).saturating_sub(width);
                print_cursor(under, text_x + edit.cursor() - start, y);
            }
            y += 1;
        }
        print_text_with_coordinates(label(Field::Day, true), 0, y, None, None);
        self.render_when(form, text_x, y, cols);
        y += 1;
        if form.when == When::Usage {
            print_text_with_coordinates(label(Field::Usage, true), 0, y, None, None);
            self.render_usage_field(form, text_x, y, cols);
        }
        y += 1;
        print_text_with_coordinates(label(Field::Notify, true), 0, y, None, None);
        render_notify_field(form, text_x, y, cols);
        // what saving would do
        let now = tasks::now();
        let summary = match form.to_task(now, self.utc_offset()) {
            Ok(task) => {
                let when = match (task.usage_below, task.at) {
                    (Some(100), _) => "when there is usage left".to_owned(),
                    (Some(below), _) => format!("when session usage is below {}%", below),
                    (None, Some(at)) => format!(
                        "{} (in {})",
                        tasks::format_time(at, now, self.utc_offset()),
                        tasks::format_duration(at.saturating_sub(now))
                    ),
                    (None, None) => "when run from the task list".to_owned(),
                };
                let command = task
                    .command()
                    .map(|(program, args)| {
                        let mut words = vec![program];
                        words.extend(args.into_iter().map(|arg| {
                            let arg = arg.replace('\n', "↵");
                            if arg.contains(' ') {
                                format!("\"{}\"", arg)
                            } else {
                                arg
                            }
                        }));
                        words.join(" ")
                    })
                    .unwrap_or_default();
                Text::from(truncate(&format!(" Runs {} · {}", when, command), cols))
                    .dim_range(0..5)
                    .color_range(2, 6..6 + when.chars().count())
            },
            Err(e) => Text::from(truncate(&format!(" {}", e), cols)).dim_all(),
        };
        print_text_with_coordinates(summary, 0, y + 2, Some(cols), None);
        if self.utc_offset.is_none() && matches!(form.when, When::At { .. }) {
            let text = Text::from(truncate(
                " (the time zone is not known yet: times are UTC)",
                cols,
            ))
            .dim_all();
            print_text_with_coordinates(text, 0, y + 3, Some(cols), None);
        }
    }
    /// The "When" row: `tomorrow  09:30   in 18h 5m`, or `manual`. The day, hour and minute are
    /// fields of their own, highlighted when focused.
    fn render_when(&self, form: &TaskForm, x: usize, y: usize, cols: usize) {
        let now = tasks::now();
        let offset = self.utc_offset();
        let width = cols.saturating_sub(x + 1);
        let focused = form.field.when_part().is_some();
        let (day, minute) = match form.when {
            When::Manual => {
                let note = if focused {
                    "runs by hand  (<→> waits for usage, then a time)"
                } else {
                    "runs by hand from the task list"
                };
                let line = format!("manual  {}", note);
                let text = Text::from(truncate(&line, width)).dim_range(6..);
                print_text_with_coordinates(text, x, y, Some(width), None);
                if focused {
                    print_text_with_coordinates(Text::from("manual").selected(), x, y, None, None);
                }
                return;
            },
            When::Usage => {
                let value = "when usage is available";
                let note = if focused { "  (<→> sets a time)" } else { "" };
                let line = format!("{}{}", value, note);
                let text = Text::from(truncate(&line, width)).dim_range(value.len()..);
                print_text_with_coordinates(text, x, y, Some(width), None);
                if focused {
                    print_text_with_coordinates(Text::from(value).selected(), x, y, None, None);
                }
                return;
            },
            When::At { day, minute } => (day, minute),
        };
        let day_label = tasks::format_day(day, tasks::today(now, offset));
        let hour = format!("{:02}", minute / 60);
        let minutes = format!("{:02}", minute % 60);
        let at = form.when.to_utc(now, offset).unwrap_or(now);
        let left = if at + 59 < now {
            "passed".to_owned()
        } else {
            format!("in {}", tasks::format_duration(at.saturating_sub(now)))
        };
        // positions (in characters) of the day, hour and minute
        let hour_start = day_label.chars().count() + 2;
        let minute_start = hour_start + 3;
        let value_end = minute_start + 2;
        let left_start = value_end + 3;
        let left_end = left_start + left.chars().count();
        let hint = if focused { "  (<←→> change)" } else { "" };
        let line = format!("{}  {}:{}   {}{}", day_label, hour, minutes, left, hint);
        let mut text = Text::from(truncate(&line, width));
        text = if left == "passed" {
            text.error_color_range(left_start..left_end)
        } else {
            text.dim_range(left_start..left_end)
        };
        text = text.dim_range(left_end..);
        print_text_with_coordinates(text, x, y, Some(width), None);
        let highlighted = match form.field {
            Field::Day => Some((0, day_label.as_str())),
            Field::Hour => Some((hour_start, hour.as_str())),
            Field::Minute => Some((minute_start, minutes.as_str())),
            _ => None,
        };
        if let Some((start, part)) = highlighted {
            if start + part.chars().count() <= width {
                print_text_with_coordinates(Text::from(part).selected(), x + start, y, None, None);
            }
        }
    }
    /// The "Usage" row of a task that waits for usage: how much it needs, and how much there is,
    /// eg. `any left   session 65%, resets today 04:09 · week 37%`.
    fn render_usage_field(&self, form: &TaskForm, x: usize, y: usize, cols: usize) {
        let width = cols.saturating_sub(x + 1);
        let focused = form.field == Field::Usage;
        let value = match form.usage_below {
            100 => "any left".to_owned(),
            below => format!("session below {}%", below),
        };
        let note = self.usage_note();
        let line = format!("{}   {}", value, note);
        let value_len = value.chars().count();
        let mut text = Text::from(truncate(&line, width));
        text = if self.usage_error.is_some() {
            text.error_color_range(value_len + 3..)
        } else {
            text.dim_range(value_len + 3..)
        };
        print_text_with_coordinates(text, x, y, Some(width), None);
        if focused {
            print_text_with_coordinates(Text::from(value).selected(), x, y, None, None);
        }
    }
    fn ensure_usable_size(&self, pane_manifest: &PaneManifest) {
        let Some((tab_columns, tab_rows)) = self.tab_size else {
            return;
        };
        let width = MIN_COLUMNS.min(tab_columns.saturating_sub(2)).max(10);
        let height = MIN_ROWS.min(tab_rows.saturating_sub(2)).max(6);
        let too_small = pane_manifest.panes.values().flatten().filter(|pane| {
            pane.is_plugin
                && self.panels.contains_key(&pane.id)
                && pane.is_floating
                && !pane.is_suppressed
                && (pane.pane_columns < width || pane.pane_rows < height)
        });
        let x = tab_columns.saturating_sub(width) / 2;
        let y = tab_rows.saturating_sub(height) / 2;
        let coordinates: Vec<_> = too_small
            .filter_map(|pane| {
                FloatingPaneCoordinates::new(
                    Some(x.to_string()),
                    Some(y.to_string()),
                    Some(width.to_string()),
                    Some(height.to_string()),
                    None,
                    Some(false),
                )
                .map(|coordinates| (PaneId::Plugin(pane.id), coordinates))
            })
            .collect();
        if !coordinates.is_empty() {
            change_floating_panes_coordinates(coordinates);
        }
    }
}

/// The "Notify" row: when to be told about a run (see `Task::notify_every_turn`).
// The Agents page (see `agents`)

/// What Enter (Ctrl Enter on the list) does with a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentAction {
    // it runs in a pane Zellij can reach
    GoTo,
    // it runs elsewhere: a fork of it in a new tab
    Fork,
    Resume,
}

impl AgentAction {
    fn label(self) -> &'static str {
        match self {
            AgentAction::GoTo => "go to",
            AgentAction::Fork => "fork",
            AgentAction::Resume => "resume",
        }
    }
}

/// A row of the preview of a conversation.
enum PreviewRow {
    // the start of a message: who said it, when, whether it matches
    Header {
        user: bool,
        time: u64,
        matches: bool,
    },
    // a row of text, and where the search's words are in it (byte ranges)
    Text(String, Vec<std::ops::Range<usize>>),
    Blank,
}

impl State {
    fn agents_page_open(&self) -> bool {
        self.panels.values().any(|panel| {
            matches!(
                panel.view,
                View::Pick(Picker::Agents)
                    | View::AgentPreview(_)
                    | View::AgentFilters { .. }
                    | View::AgentDetails { .. }
                    | View::AgentDelete { .. }
            )
        })
    }
    fn render_agent_views(&self) -> RenderResponse {
        let slots: Vec<SlotId> = self
            .panels
            .iter()
            .filter(|(_, panel)| {
                matches!(
                    panel.view,
                    View::Pick(Picker::Agents)
                        | View::AgentPreview(_)
                        | View::AgentFilters { .. }
                        | View::AgentDetails { .. }
                        | View::AgentDelete { .. }
                )
            })
            .map(|(slot_id, _)| *slot_id)
            .collect();
        if slots.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(slots)
        }
    }
    /// While the Agents page is open: brings the index up to date (every `INDEX_INTERVAL`) and
    /// reads which Claude Code processes run (on every check).
    fn refresh_agents(&mut self) {
        let Some(cache_dir) = self.host_cache_dir.clone() else {
            return;
        };
        if self.agent_conversations.is_empty() && self.agent_indexed_at.is_none() {
            // (what an earlier index read, until this one is done)
            self.agent_conversations = agents::load_conversations();
        }
        let now = tasks::now();
        let index_due = self
            .agent_indexed_at
            .map_or(true, |at| now >= at + agents::INDEX_INTERVAL);
        if !self.agent_indexing && index_due {
            self.agent_indexing = true;
            agents::start_index(&cache_dir, self.agent_settings.archive_after);
        }
        if self.yazi.is_none() && !self.yazi_probing {
            self.yazi_probing = true;
            agents::probe_yazi();
        }
        if !self.agent_live_reading && now >= self.agent_live_read_at + 5 {
            self.agent_live_reading = true;
            agents::start(
                &cache_dir,
                agents::Job::Live,
                &agents::Query::default(),
                false,
            );
        }
    }
    /// Searches what was said in the conversations for what was typed: right away, or once the
    /// search running is done (so that typing does not start a search per key). Titles are
    /// searched as the page is drawn, without this.
    fn request_agent_search(&mut self, input: &str) {
        let query = agents::Query::parse(input);
        if query.words.is_empty() || self.agent_settings.titles_only {
            self.agent_search_next = None;
            return;
        }
        if self.agent_search_running.is_some() {
            self.agent_search_next = Some(input.to_owned());
            return;
        }
        let fuzzy = self.agent_settings.fuzzy;
        let key = query.key(fuzzy);
        if self.agent_search.as_ref().map_or(false, |(k, _)| *k == key) {
            return;
        }
        let Some(cache_dir) = &self.host_cache_dir else {
            return;
        };
        agents::start(cache_dir, agents::Job::Search, &query, fuzzy);
        self.agent_search_running = Some(key);
        self.agent_search_input = input.to_owned();
    }
    fn handle_agents_outcome(&mut self, outcome: agents::Outcome) -> RenderResponse {
        let now = tasks::now();
        match outcome {
            agents::Outcome::Indexed(result) => {
                self.agent_indexing = false;
                self.agent_indexed_at = Some(now);
                match result {
                    Ok(()) => {
                        self.agent_index_error = None;
                        self.agent_conversations = agents::load_conversations();
                        // (what was added may match too)
                        if self.agent_search.take().is_some() {
                            let input = self.agent_search_input.clone();
                            self.request_agent_search(&input);
                        }
                    },
                    Err(e) => self.agent_index_error = Some(e),
                }
            },
            agents::Outcome::Live(processes) => {
                self.agent_live_reading = false;
                self.agent_live_read_at = now;
                if processes == self.agent_processes {
                    return RenderResponse::Nothing;
                }
                self.agent_processes = processes;
            },
            agents::Outcome::Restored(agent, id, result) => {
                let pending = self.agent_pending_resume.take();
                match (result, pending) {
                    (Ok(()), Some((entry, client_id)))
                        if entry.agent == agent && entry.id == id =>
                    {
                        self.status = None;
                        self.launch_resume(&entry, client_id);
                    },
                    (Err(e), _) => {
                        self.status = Some(Status::Error(format!(
                            "could not move it back from the archive: {}",
                            e
                        )))
                    },
                    _ => {},
                }
                // (the index has its transcript where it is now)
                self.agent_indexed_at = None;
                self.refresh_agents();
            },
            agents::Outcome::Deleted(result) => {
                self.status = Some(match result {
                    Ok(count) => Status::Done(format!(
                        "deleted {} conversation{}",
                        count,
                        if count == 1 { "" } else { "s" }
                    )),
                    Err(e) => Status::Error(format!("could not delete: {}", e)),
                });
                self.agent_conversations = agents::load_conversations();
                if self.agent_search.take().is_some() {
                    let input = self.agent_search_input.clone();
                    self.request_agent_search(&input);
                }
            },
            agents::Outcome::Yazi(installed) => {
                self.yazi_probing = false;
                self.yazi = Some(installed);
                return RenderResponse::Nothing;
            },
            agents::Outcome::Searched(query, results) => {
                self.agent_search_running = None;
                self.agent_search = Some((query, results));
                // (which does nothing if it is the search just done)
                if let Some(next) = self.agent_search_next.take() {
                    self.request_agent_search(&next);
                }
            },
        }
        self.render_agent_views()
    }
    /// Every conversation, the ones that run first.
    fn all_agent_entries(&self) -> Vec<agents::Entry> {
        agents::entries(
            &self.agent_conversations,
            &self.claude_sessions,
            &self.agent_processes,
        )
    }
    /// The conversations the Agents page shows: those in the folders typed (`in:<path>`) that
    /// match the words typed - by their title, or by what was said as the search found it (by
    /// their title until it is done) - and the filter.
    fn agent_entries(&self, panel: &Panel) -> Vec<agents::Entry> {
        let query = agents::Query::parse(&panel.input);
        let all: Vec<agents::Entry> = self
            .all_agent_entries()
            .into_iter()
            .filter(|e| agents::in_folders(e.cwd.as_deref(), &query.folders))
            .filter(|e| {
                panel
                    .agent_filters
                    .keeps(e, panel.agent_folder_here.as_deref())
            })
            .collect();
        let mut shown = self.matching_agent_entries(&query, all);
        panel.agent_filters.sort(&mut shown);
        shown
    }
    /// Of `all`, those that match the words of `query`, the best first if fuzzy or found by the
    /// search.
    fn matching_agent_entries(
        &self,
        query: &agents::Query,
        all: Vec<agents::Entry>,
    ) -> Vec<agents::Entry> {
        let settings = self.agent_settings;
        if query.words.is_empty() {
            return all;
        }
        // titles: those with the words (and the text in quotes), the ones with all that was typed
        // together first, then the best match if fuzzy
        let sentence = query.sentence();
        let phrases: Vec<String> = query
            .phrases
            .iter()
            .map(|p| agents::phrase_key(p))
            .collect();
        let by_title = |fuzzy: bool| {
            let mut scored: Vec<(bool, i64, agents::Entry)> = all
                .iter()
                .filter_map(|e| {
                    let key = agents::phrase_key(&e.title);
                    if !phrases.iter().all(|p| key.contains(p.as_str())) {
                        return None;
                    }
                    let whole = sentence
                        .as_ref()
                        .map_or(false, |s| key.contains(s.as_str()));
                    agents::title_match(&e.title, &query.words, fuzzy)
                        .map(|(score, _)| (whole, score, e.clone()))
                })
                .collect();
            scored.sort_by_key(|(whole, score, _)| {
                (
                    std::cmp::Reverse(*whole),
                    std::cmp::Reverse(if fuzzy { *score } else { 0 }),
                )
            });
            scored.into_iter().map(|(_, _, e)| e).collect::<Vec<_>>()
        };
        if settings.titles_only {
            return by_title(settings.fuzzy);
        }
        match &self.agent_search {
            Some((_, Ok(results))) => agents::search_entries(&all, results),
            _ => by_title(false),
        }
    }
    /// Changes how the Agents page searches, and searches again that way.
    fn change_agent_settings(
        &mut self,
        panel: &mut Panel,
        change: impl FnOnce(&mut agents::SearchSettings),
    ) {
        change(&mut self.agent_settings);
        self.agent_settings.save();
        panel.selected = 0;
        panel.scroll_offset = 0;
        let input = panel.input.clone();
        self.request_agent_search(&input);
    }
    fn agent_items(&self, panel: &Panel) -> Vec<Item> {
        let now = tasks::now();
        self.agent_entries(panel)
            .into_iter()
            .map(|entry| Item {
                label: entry.title.clone(),
                detail: String::new(),
                badge: entry.badge(now),
                target: Target::Agent {
                    agent: entry.agent.clone(),
                    id: entry.id.clone(),
                },
                more: vec![],
            })
            .collect()
    }
    fn selected_agent_entry(&self, panel: &Panel) -> Option<agents::Entry> {
        self.agent_entries(panel).into_iter().nth(panel.selected)
    }
    fn agent_entry(&self, agent: &str, id: &str) -> Option<agents::Entry> {
        self.all_agent_entries()
            .into_iter()
            .find(|e| e.agent == agent && e.id == id)
    }
    /// <Tab> on the Agents page: the filter view.
    fn open_agent_filters(&mut self, slot_id: SlotId, panel: &mut Panel) {
        let here = self.default_task_cwd(panel.client_id);
        let trimmed = here.trim_end_matches(['/', '\\']);
        // (but a root, eg. `C:\` or `/`, as it is)
        let here = if trimmed.is_empty() || trimmed.ends_with(':') {
            here.clone()
        } else {
            trimmed.to_owned()
        };
        panel.agent_folder_here = Some(here);
        let back_selected = panel.selected;
        set_view(
            slot_id,
            panel,
            View::AgentFilters {
                row: 0,
                back_selected,
                column: 0,
            },
        );
        panel.scroll_offset = 0;
    }
    /// The choices of a row of the filter view that has some (`<←→>`), and which is chosen.
    fn agent_filter_choices(
        &self,
        panel: &Panel,
        row: &agents::FilterRow,
        all: &[agents::Entry],
    ) -> (Vec<String>, usize) {
        use agents::FilterRow;
        let filters = &panel.agent_filters;
        let settings = self.agent_settings;
        match row {
            FilterRow::SearchIn => (
                vec!["Entire conversation".to_owned(), "Titles".to_owned()],
                usize::from(settings.titles_only),
            ),
            FilterRow::Fuzzy => (
                vec!["Off".to_owned(), "On".to_owned()],
                usize::from(settings.fuzzy),
            ),
            FilterRow::Sort => (
                agents::Sort::ALL
                    .iter()
                    .map(|s| s.label().to_owned())
                    .collect(),
                agents::Sort::ALL
                    .iter()
                    .position(|s| *s == filters.sort)
                    .unwrap_or(0),
            ),
            FilterRow::Agent => {
                let counts = agents::agent_counts(all);
                let mut choices = vec![format!("All {}", all.len())];
                choices.extend(
                    counts
                        .iter()
                        .map(|(agent, count)| format!("{} {}", agents::agent_label(agent), count)),
                );
                let chosen = filters
                    .agent
                    .as_ref()
                    .and_then(|a| counts.iter().position(|(agent, _)| agent == a))
                    .map_or(0, |i| i + 1);
                (choices, chosen)
            },
            FilterRow::Show => (
                vec![
                    format!("All {}", all.len()),
                    format!("Live {}", all.iter().filter(|e| e.live.is_some()).count()),
                ],
                usize::from(filters.live_only),
            ),
            FilterRow::Archive => (
                agents::ARCHIVE_AFTER
                    .iter()
                    .map(|days| match days {
                        0 => "Never".to_owned(),
                        7 => "After a week".to_owned(),
                        days => format!("After {} weeks", days / 7),
                    })
                    .collect(),
                agents::ARCHIVE_AFTER
                    .iter()
                    .position(|days| *days == settings.archive_after)
                    .unwrap_or(0),
            ),
            FilterRow::Columns => {
                let cursor = match panel.view {
                    View::AgentFilters { column, row, .. }
                        if agents::FILTER_ROWS.get(row) == Some(&FilterRow::Columns) =>
                    {
                        column
                    },
                    _ => usize::MAX,
                };
                (
                    agents::Columns::NAMES
                        .iter()
                        .enumerate()
                        .map(|(i, name)| {
                            let mark = if settings.columns.get(i) {
                                "■"
                            } else {
                                "□"
                            };
                            format!("{} {}", mark, name)
                        })
                        .collect(),
                    cursor,
                )
            },
            FilterRow::Folder => {
                let here = panel
                    .agent_folder_here
                    .as_deref()
                    .map(agents::home_as_tilde)
                    .unwrap_or_else(|| "?".to_owned());
                let (other, chosen) = match &filters.folder {
                    agents::FolderFilter::All => ("in: (type)".to_owned(), 0),
                    agents::FolderFilter::Current => ("in: (type)".to_owned(), 1),
                    agents::FolderFilter::Path(path) => (agents::home_as_tilde(path), 2),
                    agents::FolderFilter::Typed(text) => (format!("in: {}_", text), 2),
                };
                (
                    vec!["All folders".to_owned(), format!("Current {}", here), other],
                    chosen,
                )
            },
        }
    }
    /// Chooses the `choice`th choice of a row of the filter view (a folder row: that folder).
    fn choose_agent_filter(&mut self, panel: &mut Panel, row: &agents::FilterRow, choice: usize) {
        use agents::FilterRow;
        match row {
            FilterRow::SearchIn => {
                self.change_agent_settings(panel, |s| s.titles_only = choice == 1)
            },
            FilterRow::Fuzzy => self.change_agent_settings(panel, |s| s.fuzzy = choice == 1),
            FilterRow::Sort => {
                panel.agent_filters.sort = agents::Sort::ALL[choice % agents::Sort::ALL.len()]
            },
            FilterRow::Agent => {
                let counts = agents::agent_counts(&self.all_agent_entries());
                panel.agent_filters.agent = choice
                    .checked_sub(1)
                    .and_then(|i| counts.get(i))
                    .map(|(agent, _)| agent.clone());
            },
            FilterRow::Show => panel.agent_filters.live_only = choice == 1,
            FilterRow::Archive => {
                self.agent_settings.archive_after =
                    agents::ARCHIVE_AFTER[choice % agents::ARCHIVE_AFTER.len()];
                self.agent_settings.save();
                // (moved at the next index, soon)
                self.agent_indexed_at = None;
            },
            // (moves the cursor: <Space> turns the column on or off)
            FilterRow::Columns => {
                if let View::AgentFilters { column, .. } = &mut panel.view {
                    *column = choice % agents::Columns::NAMES.len();
                }
            },
            FilterRow::Folder => {
                let folder = &mut panel.agent_filters.folder;
                *folder = match choice {
                    0 => agents::FolderFilter::All,
                    1 => agents::FolderFilter::Current,
                    // (what was there, else something to type)
                    _ => match folder {
                        agents::FolderFilter::Path(_) | agents::FolderFilter::Typed(_) => {
                            folder.clone()
                        },
                        _ => agents::FolderFilter::Typed(String::new()),
                    },
                };
            },
        }
    }
    fn handle_agent_filters_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        row: usize,
        back_selected: usize,
        key: &KeyWithModifier,
    ) -> bool {
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let rows = agents::FILTER_ROWS;
        let row = row.min(rows.len() - 1);
        let current = rows[row];
        let back = |panel: &mut Panel| {
            set_view(slot_id, panel, View::Pick(Picker::Agents));
            panel.selected = back_selected;
            panel.scroll_offset = 0;
        };
        let last = rows.len().saturating_sub(1) as isize;
        let column = match panel.view {
            View::AgentFilters { column, .. } => column,
            _ => 0,
        };
        let go = |panel: &mut Panel, delta: isize| {
            panel.view = View::AgentFilters {
                row: (row as isize + delta).clamp(0, last) as usize,
                back_selected,
                column,
            };
        };
        let all = self.all_agent_entries();
        let (choices, chosen) = self.agent_filter_choices(panel, &current, &all);
        let plain = key.has_no_modifiers();
        // on the folder row, what is typed is a folder (part of its path)
        if current == agents::FilterRow::Folder {
            let typed = match &panel.agent_filters.folder {
                agents::FolderFilter::Typed(text) => Some(text.clone()),
                _ => None,
            };
            let shift = key.has_modifiers(&[KeyModifier::Shift]);
            let edited = match key.bare_key {
                BareKey::Char(c) if plain || shift => {
                    Some(format!("{}{}", typed.unwrap_or_default(), c))
                },
                BareKey::Backspace if plain => typed.map(|mut text| {
                    text.pop();
                    text
                }),
                BareKey::Char('u') if ctrl => Some(String::new()),
                _ => None,
            };
            if let Some(text) = edited {
                panel.agent_filters.folder = agents::FolderFilter::Typed(text);
                return true;
            }
        }
        if current == agents::FilterRow::Columns && key.bare_key == BareKey::Char(' ') && plain {
            self.agent_settings.columns.toggle(column);
            self.agent_settings.save();
            return true;
        }
        match key.bare_key {
            BareKey::Esc | BareKey::Tab if plain => back(panel),
            BareKey::Char('c') if ctrl => self.close_panel(slot_id, panel),
            BareKey::Up | BareKey::Char('k') if plain => go(panel, -1),
            BareKey::Char('p') if ctrl => go(panel, -1),
            BareKey::Down | BareKey::Char('j') if plain => go(panel, 1),
            BareKey::Char('n') if ctrl => go(panel, 1),
            BareKey::PageUp if plain => go(panel, -10),
            BareKey::PageDown if plain => go(panel, 10),
            BareKey::Home if plain => go(panel, -last - 1),
            BareKey::End if plain => go(panel, last + 1),
            BareKey::Char(c) if plain && c.is_ascii_digit() => {
                let n = c.to_digit(10).unwrap_or(0) as usize;
                if n >= 1 && n <= rows.len() {
                    go(panel, n as isize - 1 - row as isize);
                }
            },
            BareKey::Left | BareKey::Char('h') if plain && !choices.is_empty() => {
                let choice = (chosen + choices.len() - 1) % choices.len();
                self.choose_agent_filter(panel, &current, choice);
            },
            BareKey::Right | BareKey::Char('l') if plain && !choices.is_empty() => {
                self.choose_agent_filter(panel, &current, (chosen + 1) % choices.len());
            },
            BareKey::Char(' ') if plain && !choices.is_empty() => {
                self.choose_agent_filter(panel, &current, (chosen + 1) % choices.len());
            },
            BareKey::Enter if plain => back(panel),
            _ => return false,
        }
        true
    }
    /// The secondary menu (<Ctrl k>) of a conversation of the Agents page.
    fn agent_menu_entries(&self, agent: &str, id: &str) -> Vec<(String, &'static str, MenuAction)> {
        let Some(entry) = self.agent_entry(agent, id) else {
            return vec![];
        };
        let main = match self.agent_action(&entry) {
            AgentAction::GoTo => "Go to it",
            AgentAction::Fork => "Fork it in a new tab",
            AgentAction::Resume => "Continue it in a new tab",
        };
        let resume = if entry.live.is_some() {
            "Fork it in a new tab"
        } else {
            "Continue it in a new tab"
        };
        let mut entries = vec![
            ("Preview".to_owned(), "Enter", MenuAction::AgentPreview),
            (
                "Details: tokens, cost, dates".to_owned(),
                "Ctrl d",
                MenuAction::AgentDetails,
            ),
            (main.to_owned(), "Ctrl Enter", MenuAction::AgentMain),
        ];
        if main != resume {
            entries.push((resume.to_owned(), "Ctrl r", MenuAction::AgentResume));
        }
        entries.push((
            format!(
                "Show only {} conversations",
                agents::agent_label(&entry.agent)
            ),
            "Alt a",
            MenuAction::AgentOnlyAgent,
        ));
        if let Some(cwd) = &entry.cwd {
            entries.push((
                format!("Show only conversations in {}", agents::home_as_tilde(cwd)),
                "Alt w",
                MenuAction::AgentOnlyFolder,
            ));
        }
        let opener = if self.yazi == Some(true) {
            "yazi"
        } else {
            "a new pane"
        };
        if entry.cwd.is_some() {
            entries.push((
                format!("Open its folder in {}", opener),
                "",
                MenuAction::AgentOpenFolder,
            ));
        }
        if entry.transcript.is_some() && !entry.transcript_gone {
            entries.push((
                if entry.archived() {
                    format!("Open the archive (its transcript) in {}", opener)
                } else {
                    format!("Open its transcript's folder in {}", opener)
                },
                "",
                MenuAction::AgentOpenTranscriptFolder,
            ));
        }
        if entry.live.is_none() && entry.indexed && agents::can_delete(&entry.agent) {
            entries.push((
                "Delete this conversation".to_owned(),
                "",
                MenuAction::AgentDelete,
            ));
        }
        entries.push((
            "Delete all the conversations shown…".to_owned(),
            "",
            MenuAction::AgentDeleteShown,
        ));
        entries
    }
    /// Opens a folder of the host: in yazi, if it is installed, else in a new terminal pane.
    fn open_folder(&mut self, folder: &str) {
        if self.yazi == Some(true) {
            self.open_in_large_pane("yazi", vec![folder.to_owned()], PathBuf::from(folder));
        } else {
            open_terminal(PathBuf::from(folder));
        }
    }
    /// Asks whether to delete these conversations (but those that run, which are left out).
    fn ask_to_delete_agents(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        entries: &[agents::Entry],
    ) {
        let conversations: Vec<(String, String, String)> = entries
            .iter()
            .filter(|e| e.live.is_none() && e.indexed && agents::can_delete(&e.agent))
            .map(|e| (e.agent.clone(), e.id.clone(), e.title.clone()))
            .collect();
        if conversations.is_empty() {
            self.status = Some(Status::Error(
                "nothing to delete (those that run are not, nor Antigravity's and OpenCode's)"
                    .to_owned(),
            ));
            return;
        }
        let (back_input, back_selected) = (panel.input.clone(), panel.selected);
        set_view(
            slot_id,
            panel,
            View::AgentDelete {
                conversations,
                back_input,
                back_selected,
            },
        );
    }
    fn render_agent_delete(
        &self,
        conversations: &[(String, String, String)],
        rows: usize,
        cols: usize,
    ) {
        let count = conversations.len();
        let title = format!(
            " Delete {} conversation{}?",
            count,
            if count == 1 { "" } else { "s" }
        );
        let text = Text::from(truncate(&title, cols)).error_color_range(1..title.chars().count());
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let mut lines = vec![
            " Their transcripts are deleted from disk, for good.".to_owned(),
            " Those that run are left out.".to_owned(),
            String::new(),
        ];
        let room = rows.saturating_sub(7);
        for (agent, _, title) in conversations.iter().take(room) {
            lines.push(format!("   {}  {}", title, agents::agent_label(agent)));
        }
        if count > room {
            lines.push(format!("   … and {} more", count - room));
        }
        for (index, line) in lines.iter().enumerate() {
            let y = 2 + index;
            if y + 1 >= rows {
                break;
            }
            let text = Text::from(truncate(line, cols));
            let text = if index < 2 { text.dim_all() } else { text };
            print_text_with_coordinates(text, 0, y, Some(cols), None);
        }
    }
    /// Only the conversations of the agent (`AgentOnlyAgent`) or in the folder (`AgentOnlyFolder`)
    /// of `entry` - or all of them again, if they are the only ones shown already.
    fn toggle_agent_filter(
        &mut self,
        panel: &mut Panel,
        entry: &agents::Entry,
        action: MenuAction,
    ) {
        let filters = &mut panel.agent_filters;
        match action {
            MenuAction::AgentOnlyAgent => {
                filters.agent = if filters.agent.as_ref() == Some(&entry.agent) {
                    None
                } else {
                    Some(entry.agent.clone())
                };
            },
            MenuAction::AgentOnlyFolder => {
                let Some(cwd) = &entry.cwd else {
                    self.status = Some(Status::Error("its folder is not known".to_owned()));
                    return;
                };
                let same = match &filters.folder {
                    agents::FolderFilter::Path(path) => {
                        agents::under_folder(Some(cwd), path)
                            && agents::under_folder(Some(path), cwd)
                    },
                    _ => false,
                };
                filters.folder = if same {
                    agents::FolderFilter::All
                } else {
                    agents::FolderFilter::Path(cwd.clone())
                };
            },
            _ => return,
        }
        // (the same conversation stays selected, if it is still shown)
        let shown = self.agent_entries(panel);
        panel.selected = shown
            .iter()
            .position(|e| e.agent == entry.agent && e.id == entry.id)
            .unwrap_or(0);
        panel.scroll_offset = 0;
    }
    /// The filter view: how to search and what to show, a row each, then the folders to choose
    /// from.
    fn render_agent_filters(&self, panel: &mut Panel, row: usize, rows: usize, cols: usize) {
        use agents::FilterRow;
        let title = " Filters";
        let right = format!("{} shown ", self.agent_entries(panel).len());
        let line = format!(
            "{}{}{}",
            title,
            " ".repeat(cols.saturating_sub(title.len() + right.len())),
            right
        );
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        let all = self.all_agent_entries();
        let row = row.min(agents::FILTER_ROWS.len() - 1);
        const LABEL: usize = 12;
        for (index, filter_row) in agents::FILTER_ROWS.iter().enumerate() {
            let y = 2 + index;
            if y + 1 >= rows {
                break;
            }
            let label = match filter_row {
                FilterRow::SearchIn => "Search in",
                FilterRow::Fuzzy => "Fuzzy",
                FilterRow::Sort => "Sort",
                FilterRow::Agent => "Agent",
                FilterRow::Show => "Show",
                FilterRow::Folder => "Folder",
                FilterRow::Columns => "Columns",
                FilterRow::Archive => "Archive",
            };
            let mut line = format!(" {:<LABEL$}", label);
            // the choice chosen (colored) and the parts that are dim
            let mut chosen_range = None;
            let mut dim_ranges = vec![];
            match filter_row {
                _ => {
                    let (choices, chosen) = self.agent_filter_choices(panel, filter_row, &all);
                    for (n, choice) in choices.iter().enumerate() {
                        let start = line.chars().count();
                        let shown = if n == chosen {
                            format!("[{}]", choice)
                        } else {
                            format!(" {} ", choice)
                        };
                        let len = shown.chars().count();
                        line.push_str(&shown);
                        line.push(' ');
                        if n == chosen {
                            chosen_range = Some(start..start + len);
                        } else {
                            dim_ranges.push(start..start + len);
                        }
                    }
                },
            }
            let line = format!("{:<cols$}", truncate(&line, cols));
            let mut text = Text::from(line.as_str()).dim_range(0..(1 + LABEL).min(cols));
            for range in dim_ranges.into_iter().filter(|r| r.end <= cols) {
                text = text.dim_range(range);
            }
            if let Some(range) = chosen_range.filter(|r| r.end <= cols) {
                text = text.color_range(3, range);
            }
            if index == row {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, y, Some(cols), None);
            panel.add_hit(y, 1, index);
        }
    }
    /// What Enter does with a conversation: goes to it if it runs in a pane Zellij can reach,
    /// else continues it in a new tab (as a fork if it runs elsewhere).
    fn agent_action(&self, entry: &agents::Entry) -> AgentAction {
        if entry.live.is_none() {
            return AgentAction::Resume;
        }
        let reachable = match (&entry.zellij_session, entry.pane) {
            (Some(name), Some(pane)) if Some(name) == self.session_name.as_ref() => {
                self.terminal_pane(pane).map_or(false, |p| !p.exited)
            },
            (Some(name), Some(_)) => self.sessions.iter().any(|s| &s.name == name),
            _ => false,
        };
        if reachable {
            AgentAction::GoTo
        } else {
            AgentAction::Fork
        }
    }
    fn do_agent_action(&mut self, entry: &agents::Entry, client_id: Option<ClientId>) {
        match self.agent_action(entry) {
            // (which also goes to it in another Zellij session)
            AgentAction::GoTo => {
                let new_tab = false;
                self.open_claude_session(&entry.id, new_tab);
            },
            AgentAction::Fork | AgentAction::Resume => self.resume_agent(entry, client_id),
        }
    }
    /// Continues a conversation in a new tab (as a fork if it runs now).
    fn resume_agent(&mut self, entry: &agents::Entry, client_id: Option<ClientId>) {
        // (Claude Code finds the transcript only where it keeps them: moved back first)
        if entry.archived() && entry.live.is_none() {
            if let Some(cache_dir) = &self.host_cache_dir {
                agents::start_restore(cache_dir, &entry.agent, &entry.id);
                self.agent_pending_resume = Some((entry.clone(), client_id));
                self.status = Some(Status::Saving(
                    "moving it back from the archive…".to_owned(),
                ));
                return;
            }
        }
        self.launch_resume(entry, client_id);
    }
    fn launch_resume(&mut self, entry: &agents::Entry, client_id: Option<ClientId>) {
        let Some((program, args)) = agents::resume_command(entry) else {
            self.status = Some(Status::Error(if entry.transcript_gone {
                "its transcript was deleted, so it cannot be continued".to_owned()
            } else {
                format!("cannot continue {} conversations", entry.agent)
            }));
            return;
        };
        let cwd = entry
            .cwd
            .clone()
            .unwrap_or_else(|| self.default_task_cwd(client_id));
        let should_change_focus_to_new_tab = true;
        run_in_new_tab(
            program,
            args,
            &cwd,
            tasks::tab_name_for(&entry.title),
            should_change_focus_to_new_tab,
        );
    }
    /// The details of a conversation: when, where, its transcript, and the tokens it used and
    /// what they would cost.
    fn open_agent_details(&mut self, slot_id: SlotId, panel: &mut Panel, entry: &agents::Entry) {
        let (back_input, back_selected) = (panel.input.clone(), panel.selected);
        set_view(
            slot_id,
            panel,
            View::AgentDetails {
                agent: entry.agent.clone(),
                id: entry.id.clone(),
                back_input,
                back_selected,
            },
        );
    }
    fn handle_agent_details_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        agent: &str,
        id: &str,
        back_input: String,
        back_selected: usize,
        key: &KeyWithModifier,
    ) -> bool {
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let back = |panel: &mut Panel| {
            set_view(slot_id, panel, View::Pick(Picker::Agents));
            panel.input = back_input.clone();
            panel.input_after = 0;
            panel.selected = back_selected;
        };
        let entry = self.agent_entry(agent, id);
        match key.bare_key {
            BareKey::Esc | BareKey::Backspace if key.has_no_modifiers() => back(panel),
            BareKey::Char('c') if ctrl => close(slot_id),
            BareKey::Enter if key.has_no_modifiers() => {
                if let Some(entry) = entry {
                    // (the preview goes back to the list, as it was)
                    back(panel);
                    self.open_agent_preview(slot_id, panel, &entry);
                }
            },
            BareKey::Enter if ctrl => {
                if let Some(entry) = entry {
                    close(slot_id);
                    self.do_agent_action(&entry, panel.client_id);
                }
            },
            BareKey::Char('r') if ctrl => {
                if let Some(entry) = entry {
                    if agents::resume_command(&entry).is_some() {
                        close(slot_id);
                    }
                    self.resume_agent(&entry, panel.client_id);
                }
            },
            _ => return false,
        }
        true
    }
    fn render_agent_details(&self, agent: &str, id: &str, rows: usize, cols: usize) {
        let Some(entry) = self.agent_entry(agent, id) else {
            let text =
                Text::from(truncate(" This conversation is gone from the index", cols)).dim_all();
            print_text_with_coordinates(text, 0, 0, Some(cols), None);
            return;
        };
        let now = tasks::now();
        let offset = self.utc_offset();
        // its title and state
        let badge = entry.badge(now);
        let badge_len = badge.chars().count();
        let title = truncate(&entry.title, cols.saturating_sub(badge_len + 4));
        let title_len = title.chars().count();
        let line = format!(
            " {}{}{} ",
            title,
            " ".repeat(cols.saturating_sub(title_len + badge_len + 2)),
            badge
        );
        let text = Text::from(line.as_str())
            .color_range(2, 1..1 + title_len)
            .dim_range(1 + title_len..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        // (a time, and how long ago)
        let when = |at: u64| {
            if at == 0 {
                "not known".to_owned()
            } else {
                format!(
                    "{} ({} ago)",
                    tasks::format_time(at, now, offset),
                    tasks::format_duration(now.saturating_sub(at))
                )
            }
        };
        const LABEL: usize = 13;
        let mut lines: Vec<(String, String)> = vec![];
        let mut field = |label: &str, value: String| lines.push((label.to_owned(), value));
        field("Agent", entry.agent.clone());
        field(
            "State",
            match (&entry.live, &entry.zellij_session) {
                (Some(_), Some(session)) => format!("running in session {}", session),
                (Some(_), None) => "running".to_owned(),
                (None, _) => "not running".to_owned(),
            },
        );
        field(
            "Folder",
            entry
                .cwd
                .as_deref()
                .map(agents::home_as_tilde)
                .unwrap_or_else(|| "not known".to_owned()),
        );
        field("Created", when(entry.started));
        field("Last active", when(entry.updated));
        if entry.messages > 0 {
            field("Messages", entry.messages.to_string());
        }
        field("Id", entry.id.clone());
        field(
            "Transcript",
            match (&entry.transcript, entry.transcript_gone) {
                (_, true) => "deleted (by the agent) - the index keeps what it read".to_owned(),
                (Some(path), false) if entry.archived() => {
                    format!("archived: {}", agents::home_as_tilde(path))
                },
                (Some(path), false) => agents::home_as_tilde(path),
                (None, false) => "not indexed yet".to_owned(),
            },
        );
        lines.push((String::new(), String::new()));
        // the tokens, and what they would cost at API prices
        let stats = entry.stats();
        let count = claude_sessions::format_count;
        if stats.models.is_empty() {
            lines.push((
                "Tokens".to_owned(),
                if entry.indexed {
                    "none counted".to_owned()
                } else {
                    "not counted yet (the index has not read it)".to_owned()
                },
            ));
        } else {
            let read: u64 = stats.models.iter().map(|m| m.cache_read).sum();
            let written: u64 = stats
                .models
                .iter()
                .map(|m| m.cache_write_5m + m.cache_write_1h)
                .sum();
            lines.push((
                "Tokens".to_owned(),
                format!(
                    "{} in ({} read from the cache, {} written to it) · {} out",
                    count(stats.tokens_in()),
                    count(read),
                    count(written),
                    count(stats.tokens_out())
                ),
            ));
            let (cost, all_known) = entry.cost();
            let codex = stats.models.iter().any(|m| m.model.starts_with("gpt-"));
            lines.push((
                "Cost".to_owned(),
                format!(
                    "{}{}{}",
                    if entry.cost_is_counted() {
                        format!(
                            "${:.2}, as {} counted it",
                            cost,
                            agents::agent_label(&entry.agent)
                        )
                    } else {
                        format!("≈ ${:.2} at API prices", cost)
                    },
                    if codex { " (GPT-5's, an estimate)" } else { "" },
                    if all_known {
                        ""
                    } else {
                        " - without the models whose prices are not known"
                    }
                ),
            ));
            // by model
            lines.push((String::new(), String::new()));
            let width = stats
                .models
                .iter()
                .map(|m| m.model.chars().count())
                .max()
                .unwrap_or(0)
                .max(5);
            lines.push((
                "By model".to_owned(),
                format!(
                    "{:<width$}  {:>7}  {:>7}  {:>7}  {:>7}  {:>9}",
                    "", "input", "written", "read", "output", "cost"
                ),
            ));
            for model in &entry.usage {
                lines.push((
                    String::new(),
                    format!(
                        "{:<width$}  {:>7}  {:>7}  {:>7}  {:>7}  {:>9}",
                        model.model,
                        count(model.input),
                        count(model.cache_write_5m + model.cache_write_1h),
                        count(model.cache_read),
                        count(model.output),
                        model
                            .cost()
                            .map_or("?".to_owned(), |cost| format!("${:.2}", cost))
                    ),
                ));
            }
        }
        for (index, (label, value)) in lines.iter().enumerate() {
            let y = 2 + index;
            if y + 1 >= rows {
                break;
            }
            let line = format!(" {:<LABEL$}{}", label, value);
            let label_len = 1 + LABEL.max(label.chars().count());
            let text = Text::from(truncate(&line, cols)).dim_range(0..label_len.min(cols));
            print_text_with_coordinates(text, 0, y, Some(cols), None);
        }
    }
    fn open_agent_preview(&mut self, slot_id: SlotId, panel: &mut Panel, entry: &agents::Entry) {
        let preview = AgentPreview {
            agent: entry.agent.clone(),
            id: entry.id.clone(),
            scroll: None,
            start_at: entry.hits.first().map(|hit| hit.line),
            match_row: None,
            words: agents::highlight_words(&agents::Query::parse(&panel.input), entry),
            all_of: if entry.whole || !entry.terms.is_empty() {
                vec![]
            } else {
                agents::Query::parse(&panel.input).words
            },
            back_input: panel.input.clone(),
            back_selected: panel.selected,
            rows_shown: 0,
        };
        set_view(slot_id, panel, View::AgentPreview(preview));
    }
    /// Reads the messages of the conversation a preview shows, unless they were read already
    /// (and it did not change since).
    fn load_preview_messages(&mut self, preview: &AgentPreview) {
        let Some(conversation) = self
            .agent_conversations
            .iter()
            .find(|c| c.agent == preview.agent && c.id == preview.id)
        else {
            self.agent_messages = None;
            return;
        };
        let key = (
            conversation.agent.clone(),
            conversation.id.clone(),
            conversation.updated,
            conversation.messages,
        );
        if self.agent_messages.as_ref().map(|(k, _)| k) == Some(&key) {
            return;
        }
        let messages = agents::load_messages(conversation);
        self.agent_messages = Some((key, messages));
    }
    fn handle_agent_preview_key(
        &mut self,
        slot_id: SlotId,
        panel: &mut Panel,
        key: &KeyWithModifier,
    ) -> bool {
        let View::AgentPreview(preview) = &mut panel.view else {
            return false;
        };
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        let page = preview.rows_shown.saturating_sub(1).max(1);
        let scroll = preview.scroll.unwrap_or(0);
        match key.bare_key {
            BareKey::Up if key.has_no_modifiers() => {
                preview.scroll = Some(scroll.saturating_sub(1))
            },
            BareKey::Down if key.has_no_modifiers() => preview.scroll = Some(scroll + 1),
            BareKey::Char('k') if key.has_no_modifiers() => {
                preview.scroll = Some(scroll.saturating_sub(1))
            },
            BareKey::Char('j') if key.has_no_modifiers() => preview.scroll = Some(scroll + 1),
            BareKey::PageUp | BareKey::Char('b') if key.has_no_modifiers() => {
                preview.scroll = Some(scroll.saturating_sub(page))
            },
            BareKey::PageDown | BareKey::Char(' ') if key.has_no_modifiers() => {
                preview.scroll = Some(scroll + page)
            },
            BareKey::Home | BareKey::Char('g') if key.has_no_modifiers() => {
                preview.scroll = Some(0)
            },
            BareKey::End | BareKey::Char('G')
                if key.has_no_modifiers() || key.has_modifiers(&[KeyModifier::Shift]) =>
            {
                preview.scroll = Some(usize::MAX)
            },
            // the next or previous message that matches the search (found when it is shown)
            BareKey::Char('n') if key.has_no_modifiers() => preview.start_at = Some(usize::MAX),
            BareKey::Char('N') => preview.start_at = Some(usize::MAX - 1),
            BareKey::Char('n') if key.has_modifiers(&[KeyModifier::Shift]) => {
                preview.start_at = Some(usize::MAX - 1)
            },
            BareKey::Esc => {
                let (input, selected) = (preview.back_input.clone(), preview.back_selected);
                set_view(slot_id, panel, View::Pick(Picker::Agents));
                panel.input = input;
                panel.input_after = 0;
                panel.selected = selected;
            },
            BareKey::Char('c') if ctrl => close(slot_id),
            BareKey::Enter if key.has_no_modifiers() => {
                let (agent, id) = (preview.agent.clone(), preview.id.clone());
                if let Some(entry) = self.agent_entry(&agent, &id) {
                    close(slot_id);
                    self.do_agent_action(&entry, panel.client_id);
                }
            },
            BareKey::Char('r') if ctrl => {
                let (agent, id) = (preview.agent.clone(), preview.id.clone());
                if let Some(entry) = self.agent_entry(&agent, &id) {
                    close(slot_id);
                    self.resume_agent(&entry, panel.client_id);
                }
            },
            _ => return false,
        }
        true
    }
    /// The filters of the Agents page (<Tab> goes through them), and what it is doing. (The
    /// title is in the pane frame already.)
    fn render_agents_header(&self, panel: &Panel, cols: usize) {
        // what is shown: the filters that are on (or all), and <Tab> to change them
        let mut labels = panel
            .agent_filters
            .labels(panel.agent_folder_here.as_deref());
        if labels.is_empty() {
            labels.push("All conversations".to_owned());
        }
        let mut line = format!(" {}  ", labels.join(" · "));
        let filters_end = line.chars().count().saturating_sub(2);
        line.push_str("<Tab> filters");
        let selected = 1..filters_end;
        let query = agents::Query::parse(&panel.input);
        let settings = self.agent_settings;
        let searching_text = !query.words.is_empty() && !settings.titles_only;
        let found = if searching_text {
            if self.agent_search_running.is_some() {
                "searching…".to_owned()
            } else {
                match &self.agent_search {
                    Some((_, Err(e))) => format!("search failed: {}", e),
                    Some((_, Ok(results))) => {
                        let count = self.agent_entries(panel).len();
                        // (no conversation has all of it together: those with all the words)
                        if query.sentence().is_some() && !results.iter().any(|r| r.whole) {
                            format!("{} found (words apart)", count)
                        } else {
                            format!("{} found", count)
                        }
                    },
                    None => String::new(),
                }
            }
        } else if !query.is_empty() {
            format!("{} found", self.agent_entries(panel).len())
        } else if let Some(e) = &self.agent_index_error {
            format!("index failed: {}", e)
        } else if self.agent_indexing {
            "reading…".to_owned()
        } else {
            String::new()
        };
        // (how it searches, always: <Alt s> and <Alt z> change it)
        let status = if found.is_empty() {
            settings.label()
        } else {
            format!("{}  {}", found, settings.label())
        };
        let used = line.chars().count();
        // (what was found, without how it searches, if both do not fit)
        let status = if used + status.chars().count() + 2 > cols && !found.is_empty() {
            found.clone()
        } else {
            status
        };
        let status_len = status.chars().count();
        if used + status_len + 2 <= cols {
            line.push_str(&" ".repeat(cols - used - status_len - 1));
            line.push_str(&status);
        }
        let text = Text::from(truncate(&line, cols))
            .dim_range(0..selected.start)
            .dim_range(selected.end..)
            .color_range(3, selected);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
    }
    /// The conversations: a row each (compact), or with what it is and the messages that match
    /// under it (detailed).
    fn render_agents(&self, panel: &mut Panel, height: usize, cols: usize) {
        let entries = self.agent_entries(panel);
        if entries.is_empty() {
            let query = agents::Query::parse(&panel.input);
            let message = if query.is_empty() {
                if let Some(e) = &self.agent_index_error {
                    format!(" Could not read the conversations: {}", e)
                } else if self.agent_indexing || self.agent_indexed_at.is_none() {
                    " Reading the agents' conversations… (the first time takes a while)".to_owned()
                } else {
                    " No conversations".to_owned()
                }
            } else if query.words.is_empty() {
                " No conversations in this folder (<Alt w> or deleting in: shows them all)"
                    .to_owned()
            } else if self.agent_settings.titles_only {
                " No title has these words (<Alt s> searches what was said)".to_owned()
            } else if self.agent_search_running.is_some() {
                " Searching…".to_owned()
            } else if !self.agent_settings.fuzzy {
                " No conversation has all of these words (<Alt z> finds close words too)".to_owned()
            } else {
                " No conversation has all of these words".to_owned()
            };
            let text = Text::from(truncate(&message, cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        }
        let now = tasks::now();
        let offset = self.utc_offset();
        let columns = self.agent_settings.columns;
        let created: Vec<String> = entries
            .iter()
            .map(|e| tasks::format_date(e.started, now, offset))
            .collect();
        // (compact rows line the columns up: each as wide as its widest value, the folder's name
        // at most 16)
        let column_values: Vec<Vec<String>> = entries
            .iter()
            .zip(&created)
            .map(|(e, created)| e.column_values(&columns, created))
            .collect();
        let column_widths: Vec<usize> = (0..column_values.first().map_or(0, Vec::len))
            .map(|i| {
                column_values
                    .iter()
                    .map(|values| values[i].chars().count())
                    .max()
                    .unwrap_or(0)
                    .min(16)
            })
            .collect();
        // (the state is as wide as the widest, so that the columns line up)
        let badge_width = entries
            .iter()
            .filter(|e| e.live.is_some() || columns.updated)
            .map(|e| e.badge(now).chars().count())
            .max()
            .unwrap_or(0)
            .min(14);
        // (and when the title would have too little room the widest column is narrowed, to 8 at
        // least, then the last is not shown)
        let mut column_widths = column_widths;
        let right_width =
            |widths: &[usize]| widths.iter().map(|w| w + 2).sum::<usize>() + badge_width + 2;
        const MIN_TITLE: usize = 30;
        while !column_widths.is_empty() && cols < right_width(&column_widths) + MIN_TITLE {
            let over = right_width(&column_widths) + MIN_TITLE - cols;
            match column_widths.iter_mut().filter(|w| **w > 8).max() {
                Some(widest) => *widest = widest.saturating_sub(over).max(8),
                None => {
                    column_widths.pop();
                },
            }
        }
        let query = agents::Query::parse(&panel.input);
        let words = query.words.clone();
        let titles_only = self.agent_settings.titles_only;
        let fuzzy = self.agent_settings.fuzzy;
        // (the words to highlight in each: those searched for, and those a fuzzy search found)
        let entry_words: Vec<Vec<String>> = entries
            .iter()
            .map(|e| agents::highlight_words(&query, e))
            .collect();
        let current_session = self.session_name.as_deref();
        let compact = self.compact_lists;
        // a narrow page (eg. docked): what doesn't fit next to the title goes on rows under it,
        // wrapped
        let narrow = cols < NARROW_AGENT_ROWS;
        let columns_inline = compact && !narrow;
        // the rows under each entry (detailed)
        let details: Vec<Vec<(String, bool)>> = entries
            .iter()
            .enumerate()
            .zip(&entry_words)
            .map(|((index, entry), words)| {
                if compact {
                    if !narrow {
                        return vec![];
                    }
                    let mut rows = vec![];
                    // (the state too: the title has the first row to itself)
                    let state = if entry.live.is_some() || columns.updated {
                        entry.badge(now)
                    } else {
                        String::new()
                    };
                    let values: Vec<&str> = std::iter::once(state.as_str())
                        .chain(column_values[index].iter().map(|value| value.trim()))
                        .filter(|value| !value.is_empty())
                        .collect();
                    if !values.is_empty() {
                        rows.push((values.join("  "), false));
                    }
                    if let Some(hit) = entry.hits.first() {
                        rows.push((agents::focus_snippet(&hit.snippet, words, 6), true));
                    }
                    return rows;
                }
                let summary = entry.summary(current_session, &columns, &created[index]);
                let mut rows = vec![(summary, false)];
                if entry.hits.is_empty() {
                    if let Some(last) = &entry.last_prompt {
                        rows.push((format!("last: {}", last), false));
                    }
                } else {
                    for hit in entry.hits.iter().take(2) {
                        let who = if hit.role == "user" {
                            "you"
                        } else {
                            agents::agent_label(&entry.agent)
                        };
                        let snippet = agents::focus_snippet(&hit.snippet, words, 16);
                        rows.push((format!("{}: {}", who, snippet), true));
                    }
                }
                rows
            })
            .collect();
        // (each row wrapped on two at most, under the indent)
        let details: Vec<Vec<(String, bool)>> = if narrow {
            let width = cols.saturating_sub(5).max(10);
            details
                .into_iter()
                .map(|rows| {
                    rows.into_iter()
                        .flat_map(|(row, is_hit)| {
                            wrap_words(&row, width)
                                .into_iter()
                                .take(2)
                                .map(move |line| (line, is_hit))
                        })
                        .collect()
                })
                .collect()
        } else {
            details
        };
        // the title's rows: narrow, a long one goes on to a second row
        let title_rows: Vec<Vec<String>> = entries
            .iter()
            .map(|entry| {
                if narrow && compact {
                    let width = cols.saturating_sub(4).max(10);
                    let mut rows: Vec<String> = wrap_words(&entry.title, width);
                    rows.truncate(2);
                    if rows.is_empty() {
                        rows.push(String::new());
                    }
                    rows
                } else {
                    vec![entry.title.clone()]
                }
            })
            .collect();
        let heights: Vec<usize> = details
            .iter()
            .zip(&title_rows)
            .map(|(rows, title)| title.len() + rows.len())
            .collect();
        clamp_scroll_rows(panel, &heights, height);
        // (compact rows line their details up after the longest title, up to half the width - less
        // while searching, to leave room for what matched)
        let max_title_width = if words.is_empty() {
            cols / 2
        } else {
            cols * 2 / 5
        };
        let title_width = entries
            .iter()
            .map(|e| e.title.chars().count())
            .max()
            .unwrap_or(0)
            .min(max_title_width);
        let mut y = 0;
        for (index, entry) in entries.iter().enumerate().skip(panel.scroll_offset) {
            if y >= height {
                break;
            }
            let words = &entry_words[index];
            let selected = index == panel.selected;
            // (what it does if it runs, else how long ago it was active, if that column is on)
            let badge = if (entry.live.is_some() || columns.updated) && !(narrow && compact) {
                entry.badge(now)
            } else {
                String::new()
            };
            let mark = match entry.live {
                Some(_) => "● ",
                None => "  ",
            };
            // the columns, on the right before the state (compact)
            let columns_text = if columns_inline {
                column_values[index]
                    .iter()
                    .zip(&column_widths)
                    .map(|(value, width)| format!("{:<width$}", truncate(value, *width)))
                    .collect::<Vec<_>>()
                    .join("  ")
            } else {
                String::new()
            };
            // (right-aligned in its width)
            let badge = if columns_inline && badge_width > 0 {
                format!("{:>badge_width$}", truncate(&badge, badge_width))
            } else {
                badge
            };
            let badge_len = badge.chars().count();
            let columns_len = columns_text.chars().count();
            let columns_room = if columns_len > 0 { columns_len + 2 } else { 0 };
            let room = cols.saturating_sub(badge_len + 3 + mark.chars().count() + columns_room);
            let left = if columns_inline {
                match entry.hits.first() {
                    Some(hit) => format!(
                        "{}{:<title_width$}  {}",
                        mark,
                        truncate(&entry.title, title_width),
                        agents::focus_snippet(&hit.snippet, words, 6)
                    ),
                    // (the title has all the room)
                    None => format!("{}{}", mark, entry.title),
                }
            } else if narrow && compact {
                format!("{}{}", mark, title_rows[index][0])
            } else {
                format!("{}{}", mark, entry.title)
            };
            let left = truncate(&left, room);
            let left_len = left.chars().count();
            let right = match (columns_len, badge_len) {
                (0, _) => badge.clone(),
                (_, 0) => columns_text.clone(),
                _ => format!("{}  {}", columns_text, badge),
            };
            let right_len = right.chars().count();
            let line = format!(
                " {}{}{} ",
                left,
                " ".repeat(cols.saturating_sub(left_len + right_len + 2)),
                right
            );
            let badge_start = line.chars().count() - badge_len - 1;
            let mut text = Text::from(line.as_str());
            // the words in the title (its letters, if fuzzy)
            let title_start = 1 + mark.chars().count();
            let title_shown = if columns_inline {
                title_width
            } else {
                room.saturating_sub(mark.chars().count())
            };
            let title_shown = if entry.title.chars().count() > title_shown {
                title_shown.saturating_sub(1)
            } else {
                title_shown
            };
            let title_positions = if words.is_empty() {
                vec![]
            } else if titles_only {
                agents::title_match(&entry.title, words, fuzzy)
                    .map(|(_, positions)| positions)
                    .unwrap_or_default()
            } else {
                agents::word_ranges(&entry.title, words)
                    .into_iter()
                    .flat_map(|range| char_range(&entry.title, range))
                    .collect()
            };
            for position in title_positions.into_iter().filter(|p| *p < title_shown) {
                text = text.color_range(3, title_start + position..title_start + position + 1);
            }
            if columns_inline {
                // (where the title ends as shown: cut short, it ends before `title_width`, and the
                // columns after it must not be dimmed from the middle of one)
                let detail_start = 1 + left_len.min(mark.chars().count() + title_width + 2);
                if detail_start < badge_start {
                    text = text.dim_range(detail_start..badge_start);
                    for range in agents::word_ranges(&line, words) {
                        let range = char_range(&line, range);
                        if range.start >= detail_start && range.end <= badge_start {
                            text = text.color_range(3, range);
                        }
                    }
                }
            }
            text = match entry.live {
                Some((agents::LiveState::NeedsInput, _)) => text
                    .error_color_range(1..2)
                    .error_color_range(badge_start..badge_start + badge_len),
                Some((agents::LiveState::Running, _)) => text
                    .success_color_range(1..2)
                    .success_color_range(badge_start..badge_start + badge_len),
                Some((agents::LiveState::Idle, _)) => text
                    .color_range(1, 1..2)
                    .color_range(1, badge_start..badge_start + badge_len),
                None => text.dim_range(badge_start..badge_start + badge_len),
            };
            if selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
            let first_row = y;
            y += 1;
            // (the rest of a long title, under its start)
            for row in title_rows[index].iter().skip(1) {
                if y >= height {
                    break;
                }
                let indent = 1 + mark.chars().count();
                let line = format!(
                    "{:<cols$}",
                    truncate(&format!("{}{}", " ".repeat(indent), row), cols)
                );
                let mut text = Text::from(line.as_str());
                if selected {
                    text = text.selected();
                }
                print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
                y += 1;
            }
            for (row, is_hit) in &details[index] {
                if y >= height {
                    break;
                }
                let line = format!("{:<cols$}", truncate(&format!("    {}", row), cols));
                let mut text = Text::from(line.as_str()).dim_all();
                if *is_hit {
                    for range in agents::word_ranges(&line, words) {
                        text = text.color_range(3, char_range(&line, range));
                    }
                }
                if selected {
                    text = text.selected();
                }
                print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
                y += 1;
            }
            panel.add_hit(2 + first_row, y - first_row, index);
        }
    }
    /// A conversation, read-only: its title and state, what it is, then its messages (scrolled
    /// to the one that matched the search, or to the end).
    fn render_agent_preview(&self, panel: &mut Panel, rows: usize, cols: usize) {
        let View::AgentPreview(preview) = &mut panel.view else {
            return;
        };
        let now = tasks::now();
        let Some(entry) = self.agent_entry(&preview.agent, &preview.id) else {
            let text =
                Text::from(truncate(" This conversation is gone from the index", cols)).dim_all();
            print_text_with_coordinates(text, 0, 0, Some(cols), None);
            return;
        };
        // its title and state
        let badge = entry.badge(now);
        let badge_len = badge.chars().count();
        let title = truncate(&entry.title, cols.saturating_sub(badge_len + 4));
        let title_len = title.chars().count();
        let line = format!(
            " {}{}{} ",
            title,
            " ".repeat(cols.saturating_sub(title_len + badge_len + 2)),
            badge
        );
        let badge_start = line.chars().count().saturating_sub(badge_len + 1);
        let badge_range = badge_start..badge_start + badge_len;
        let mut text = Text::from(line.as_str()).color_range(2, 1..1 + title_len);
        text = match entry.live {
            Some((agents::LiveState::NeedsInput, _)) => text.error_color_range(badge_range),
            Some((agents::LiveState::Running, _)) => text.success_color_range(badge_range),
            Some(_) => text.color_range(1, badge_range),
            None => text.dim_range(badge_range),
        };
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
        // what it is
        let mut about = entry.summary(
            self.session_name.as_deref(),
            &agents::Columns::default(),
            "",
        );
        if entry.started > 0 {
            about.push_str(&format!(
                " · started {} ago",
                tasks::format_duration(now.saturating_sub(entry.started))
            ));
        }
        // (with how far down it is at the end, once known)
        let position_room = 6;
        let text = Text::from(truncate(
            &format!(" {}", about),
            cols.saturating_sub(position_room),
        ))
        .dim_all();
        print_text_with_coordinates(text, 0, 1, Some(cols), None);
        // its messages
        let height = rows.saturating_sub(3);
        preview.rows_shown = height;
        let messages: &[agents::Message] = match &self.agent_messages {
            Some(((agent, id, _, _), messages)) if *agent == entry.agent && *id == entry.id => {
                messages
            },
            _ => &[],
        };
        if messages.is_empty() {
            let message = if entry.indexed {
                " No messages"
            } else {
                " Not read yet: it shows up once the index has it (within a minute)"
            };
            let text = Text::from(truncate(message, cols)).dim_all();
            print_text_with_coordinates(text, 0, 2, Some(cols), None);
            return;
        }
        let width = cols.saturating_sub(4).max(10);
        let mut lines: Vec<PreviewRow> = vec![];
        // the row each message starts on, and which match the search
        let mut starts = vec![];
        let mut matching_rows = vec![];
        for message in messages {
            let matches = if preview.all_of.is_empty() {
                !preview.words.is_empty()
                    && !agents::word_ranges(&message.text, &preview.words).is_empty()
            } else {
                preview.all_of.iter().all(|word| {
                    !agents::word_ranges(&message.text, std::slice::from_ref(word)).is_empty()
                })
            };
            starts.push(lines.len());
            if matches {
                matching_rows.push(lines.len());
            }
            lines.push(PreviewRow::Header {
                user: message.user,
                time: message.time,
                matches,
            });
            for paragraph in message.text.lines() {
                if paragraph.trim().is_empty() {
                    lines.push(PreviewRow::Text(String::new(), vec![]));
                    continue;
                }
                for (row, ranges) in wrap_with_words(paragraph, width, &preview.words) {
                    lines.push(PreviewRow::Text(row, ranges));
                }
            }
            lines.push(PreviewRow::Blank);
        }
        let last_scroll = lines.len().saturating_sub(height);
        let current = preview.scroll.unwrap_or(0).min(last_scroll);
        // where to start: the message that matched the search, the next or previous one that
        // matches (`n`, `N`), or the end
        let scroll = match preview.start_at.take() {
            // (after the last, the first again; before the first, the last)
            Some(usize::MAX) => {
                let from = preview.match_row.unwrap_or(current);
                let row = matching_rows
                    .iter()
                    .copied()
                    .find(|row| *row > from)
                    .or_else(|| matching_rows.first().copied());
                preview.match_row = row.or(preview.match_row);
                row.unwrap_or(current)
            },
            Some(at) if at == usize::MAX - 1 => {
                let from = preview.match_row.unwrap_or(current);
                let row = matching_rows
                    .iter()
                    .copied()
                    .rev()
                    .find(|row| *row < from)
                    .or_else(|| matching_rows.last().copied());
                preview.match_row = row.or(preview.match_row);
                row.unwrap_or(current)
            },
            Some(line) => {
                let row = starts.get(line).copied();
                preview.match_row = row;
                row.unwrap_or(last_scroll)
            },
            None => preview.scroll.unwrap_or(last_scroll),
        }
        .min(last_scroll);
        preview.scroll = Some(scroll);
        let agent = agents::agent_label(&entry.agent);
        let match_row = preview.match_row;
        for (y, row) in lines.iter().skip(scroll).take(height).enumerate() {
            let text = match row {
                PreviewRow::Header {
                    user,
                    time,
                    matches,
                } => {
                    let who = if *user { "you" } else { agent };
                    let line = format!(
                        " {} · {} ago{}",
                        who,
                        tasks::format_duration(now.saturating_sub(*time)),
                        match (*matches, match_row == Some(scroll + y)) {
                            (true, true) => "  ◆ match ◀",
                            (true, false) => "  ◆ match",
                            _ => "",
                        }
                    );
                    let who_len = who.chars().count();
                    let mut text = Text::from(truncate(&line, cols))
                        .color_range(if *user { 2 } else { 1 }, 1..1 + who_len)
                        .dim_range(1 + who_len..);
                    if *matches {
                        text = text.color_substring(3, "◆ match").color_substring(3, "◀");
                    }
                    text
                },
                PreviewRow::Text(row, ranges) => {
                    let line = truncate(&format!("   {}", row), cols);
                    let mut text = Text::from(line.as_str());
                    for range in ranges {
                        let (start, end) = (range.start + 3, range.end + 3);
                        if end <= line.len()
                            && line.is_char_boundary(start)
                            && line.is_char_boundary(end)
                        {
                            text = text.color_range(3, char_range(&line, start..end));
                        }
                    }
                    text
                },
                PreviewRow::Blank => Text::from(""),
            };
            print_text_with_coordinates(text, 0, 2 + y, Some(cols), None);
        }
        // how far down it is
        if lines.len() > height {
            let position = format!(
                "{:>4}% ",
                (scroll + height).min(lines.len()) * 100 / lines.len()
            );
            let x = cols.saturating_sub(position.chars().count());
            print_text_with_coordinates(Text::from(position).dim_all(), x, 1, None, None);
        }
    }
}

/// A byte range of a line as a range of its characters (what `Text` ranges are in).
fn char_range(line: &str, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let start = line[..range.start].chars().count();
    start..start + line[range].chars().count()
}

/// Wraps a paragraph to `width` columns, with where the words are in each row - found in the
/// whole paragraph, so that a phrase wrapped on two rows is too.
fn wrap_with_words(
    paragraph: &str,
    width: usize,
    words: &[String],
) -> Vec<(String, Vec<std::ops::Range<usize>>)> {
    let found = agents::word_ranges(paragraph, words);
    let mut from = 0;
    wrap_words(paragraph, width)
        .into_iter()
        .map(|row| {
            let ranges = match paragraph[from..].find(row.as_str()) {
                Some(at) => {
                    let start = from + at;
                    let end = start + row.len();
                    from = end;
                    found
                        .iter()
                        .filter(|r| r.start < end && r.end > start)
                        .map(|r| r.start.max(start) - start..r.end.min(end) - start)
                        .collect()
                },
                // (not as it is in the paragraph: eg. a word cut)
                None => agents::word_ranges(&row, words),
            };
            (row, ranges)
        })
        .collect()
}

/// Wraps a paragraph to `width` columns at spaces (words longer than that are cut).
fn wrap_words(paragraph: &str, width: usize) -> Vec<String> {
    let mut rows = vec![];
    let mut row = String::new();
    let mut row_len = 0;
    for word in paragraph.split(' ') {
        let word_len = word.chars().count();
        if row_len > 0 && row_len + 1 + word_len > width {
            rows.push(std::mem::take(&mut row));
            row_len = 0;
        }
        if row_len > 0 {
            row.push(' ');
            row_len += 1;
        }
        if word_len > width {
            // (cut into pieces)
            let mut chars = word.chars().peekable();
            while chars.peek().is_some() {
                let room = width - row_len;
                let piece: String = chars.by_ref().take(room).collect();
                row_len += piece.chars().count();
                row.push_str(&piece);
                if row_len >= width {
                    rows.push(std::mem::take(&mut row));
                    row_len = 0;
                }
            }
            continue;
        }
        row.push_str(word);
        row_len += word_len;
    }
    if row_len > 0 || rows.is_empty() {
        rows.push(row);
    }
    rows
}

fn render_notify_field(form: &TaskForm, x: usize, y: usize, cols: usize) {
    let width = cols.saturating_sub(x + 1);
    let focused = form.field == Field::Notify;
    let value = if form.notify_every_turn {
        "every turn"
    } else {
        "first time it finishes"
    };
    let note = match (form.notify_every_turn, focused) {
        (true, _) => "whenever Claude finishes a turn in the session",
        (false, true) => "(<←→> every turn instead)",
        (false, false) => "when Claude first finishes (or the agent exits)",
    };
    let line = format!("{}   {}", value, note);
    let text = Text::from(truncate(&line, width)).dim_range(value.len() + 3..);
    print_text_with_coordinates(text, x, y, Some(width), None);
    if focused {
        print_text_with_coordinates(Text::from(value).selected(), x, y, None, None);
    }
}

/// Draws the text cursor over `under`, the character it is on.
fn print_cursor(under: char, x: usize, y: usize) {
    print_text_with_coordinates(Text::from(under.to_string()).selected(), x, y, None, None);
}

/// Pasted text goes where typed text would: into the field being edited, or the search.
fn paste(panel: &mut Panel, text: &str) -> bool {
    match &mut panel.view {
        View::TaskForm(form) => {
            let multiline = form.field == Field::Prompt;
            let Some(edit) = form.text_field() else {
                return false;
            };
            for c in text.chars().filter(|c| *c != '\r') {
                match c {
                    '\n' if !multiline => edit.insert(' '),
                    c => edit.insert(c),
                }
            }
        },
        View::SettingEditor(editor) => {
            for c in text.chars().filter(|c| *c != '\r') {
                editor.edit.insert(c);
            }
        },
        View::CaptureKey(_) | View::Meters => return false,
        _ => edit_input(panel, |edit| {
            for c in text.chars().filter(|c| !c.is_control()) {
                edit.insert(c);
            }
        }),
    }
    true
}

fn focus_palette_pane(slot_id: SlotId) {
    let should_float_if_hidden = true;
    let should_be_in_place_if_hidden = false;
    focus_plugin_pane(
        slot_id,
        should_float_if_hidden,
        should_be_in_place_if_hidden,
    );
}

/// Runs a command in a new tab (named `tab_name`), keeping its pane when it exits, to read what it
/// did.
fn run_in_new_tab(
    program: String,
    args: Vec<String>,
    cwd: &str,
    tab_name: String,
    should_change_focus_to_new_tab: bool,
) {
    let cwd = Some(std::path::PathBuf::from(cwd));
    let command = RunCommandAction {
        command: program.into(),
        args,
        cwd: cwd.clone(),
        hold_on_close: true,
        ..Default::default()
    };
    let action = Action::NewTab {
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: Some(tab_name),
        should_change_focus_to_new_tab,
        cwd,
        initial_panes: Some(vec![CommandOrPlugin::Command(command)]),
        first_pane_unblock_condition: None,
    };
    run_action(action, BTreeMap::new());
}

/// What a git project is opened with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectApp {
    // a new tab with the default shell
    Tab,
    Code,
    Nvim,
    Yazi,
}

impl ProjectApp {
    /// The app Ctrl `c` opens a project with.
    fn for_key(c: char) -> Option<ProjectApp> {
        match c {
            'r' => Some(ProjectApp::Code),
            'e' => Some(ProjectApp::Nvim),
            'y' => Some(ProjectApp::Yazi),
            _ => None,
        }
    }
}

fn open_project(path: &str, app: ProjectApp) {
    let project = zellij_utils::git_projects::GitProject {
        path: path.to_owned(),
        last_opened: 0,
        times_opened: 0,
    };
    let name = project.name();
    match app {
        ProjectApp::Tab => projects::open_in_tab(path, name),
        ProjectApp::Code => projects::open_in_code(path),
        ProjectApp::Nvim => projects::open_with("nvim", &["."], path, name),
        ProjectApp::Yazi => projects::open_with("yazi", &[], path, name),
    }
}

/// The keys that open a git project, on its list and its details.
fn project_keys() -> [(&'static str, String); 3] {
    [
        ("<Ctrl r>", "open in VS Code".to_owned()),
        ("<Ctrl e>", "open in nvim, in a new tab".to_owned()),
        ("<Ctrl y>", "open in yazi, in a new tab".to_owned()),
    ]
}

fn plural(count: u64, noun: &str) -> String {
    if count == 1 {
        format!("1 {}", noun)
    } else {
        format!("{} {}s", count, noun)
    }
}

/// Enter on an item of a picker page.
fn go_to(target: Target) {
    match target {
        // tabs are numbered from 1 here
        Target::Tab { position, .. } => switch_tab_to(position as u32 + 1),
        Target::Pane(pane_id) => {
            let should_float_if_hidden = false;
            let should_be_in_place_if_hidden = false;
            focus_pane_with_id(
                pane_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
            );
        },
        Target::Session { current: true, .. } => {},
        Target::Session { name, .. } => switch_session_with_focus(&name, None, None),
        // switching to an exited session resurrects it
        Target::DeadSession(name) | Target::NewSession(name) => switch_session(Some(&name)),
        Target::Layout(layout) => {
            new_tabs_with_layout_info(layout);
        },
        // handled by the palette, see `run_selected`
        Target::Task(_)
        | Target::NewTask(_)
        | Target::ClaudeSession(_)
        | Target::Agent { .. }
        | Target::Change { .. }
        | Target::Project(_) => {},
    }
}

thread_local! {
    /// The palette's panes that are docked along an edge of the screen (see `docs/DOCKS.md`),
    /// from the last `PaneUpdate`.
    static DOCKED_SLOTS: std::cell::RefCell<std::collections::HashSet<SlotId>> =
        std::cell::RefCell::new(std::collections::HashSet::new());
}

/// Whether the palette's pane `slot_id` is docked: it is no longer "the palette" (its key opens
/// another one), and it stays open after doing something (eg. going to an agent's pane), as it
/// is there to be kept in view. Undocking it or closing its pane closes it.
fn is_docked(slot_id: SlotId) -> bool {
    DOCKED_SLOTS.with(|docked| docked.borrow().contains(&slot_id))
}

/// Returns whether that changed (eg. a page docked shows other keys).
fn update_docked_slots(pane_manifest: &PaneManifest) -> bool {
    let docked: std::collections::HashSet<SlotId> = pane_manifest
        .panes
        .values()
        .flatten()
        .filter(|pane| pane.is_plugin && pane.dock.is_some())
        .map(|pane| pane.id)
        .collect();
    DOCKED_SLOTS.with(|slots| {
        let changed = *slots.borrow() != docked;
        *slots.borrow_mut() = docked;
        changed
    })
}

fn close(slot_id: SlotId) {
    if is_docked(slot_id) {
        return;
    }
    if let Err(e) = close_slot(slot_id) {
        eprintln!("Failed to close command palette pane {}: {}", slot_id, e);
    }
}

/// The keys of a page and what they do (all of them - the footer only has room for some).
fn page_keys(panel: &Panel) -> Vec<(&'static str, String)> {
    let back = if panel.close_on_back { "close" } else { "back" };
    let typing = |what: &str| ("<type>", format!("search {}", what));
    let select = [
        ("<↑↓> <Ctrl p/n>", "select".to_owned()),
        ("<PgUp> <PgDn>", "move by 10".to_owned()),
    ];
    let edit_search = [
        ("<Bksp>", "delete a character".to_owned()),
        ("<Ctrl w>", "delete a word".to_owned()),
        ("<Ctrl u>", "clear".to_owned()),
    ];
    let mut keys: Vec<(&'static str, String)> = vec![];
    match &panel.view {
        View::Palette => {
            keys.push(typing("commands"));
            keys.extend(select);
            keys.push(("<Enter>", "run the command".to_owned()));
            keys.push((
                "<Ctrl k>",
                "more for the command (run, bind to a key)".to_owned(),
            ));
            keys.push(("<Ctrl Alt k>", "bind the command to a key".to_owned()));
            keys.push(("<Tab>", "keybindings".to_owned()));
            keys.extend(edit_search);
            keys.push(("<Esc> <Ctrl c>", "close".to_owned()));
        },
        View::Help => {
            keys.push(typing("keybindings"));
            keys.extend(select);
            keys.push(("<Enter>", "run what the key does".to_owned()));
            keys.push(("<Tab>", "commands".to_owned()));
            keys.extend(edit_search);
            keys.push(("<Esc> <Ctrl c>", "close".to_owned()));
        },
        View::SettingValue(index) => {
            keys.push(("<type>", "a value, or search the suggestions".to_owned()));
            keys.extend(select);
            if SETTINGS[*index].accepts_free_text() {
                keys.push(("<Tab>", "edit the selected value".to_owned()));
            }
            keys.push(("<Enter>", "save to the config file".to_owned()));
            keys.extend(edit_search);
            keys.push(("<Esc>", "back".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::RenameSession => {
            keys.push(("<type>", "the new name".to_owned()));
            keys.push(("<Enter>", "rename".to_owned()));
            keys.extend(edit_search);
            keys.push(("<Esc>", "back".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        // (the panel draws its own keys)
        View::Bridge => {},
        View::Meters => {
            keys.push(("<↑↓>", "move".to_owned()));
            keys.push(("<Space>", "show or hide the meter".to_owned()));
            keys.push((
                "<Shift ↑↓>",
                "move the meter earlier or later in the bar (also <K> <J>)".to_owned(),
            ));
            keys.push(("<←→>", "change".to_owned()));
            keys.push(("<Esc>", "back".to_owned()));
        },
        View::Pick(picker) => {
            if *picker == Picker::Tasks {
                keys.push((
                    "<type>",
                    "search tasks, or the prompt of a new one".to_owned(),
                ));
            } else if *picker == Picker::Agents {
                keys.push((
                    "<type>",
                    "search what was said in every conversation (or their titles)".to_owned(),
                ));
                keys.push((
                    "in:<path>",
                    "only the conversations in a folder whose path has this (eg. in:repos/zellij)"
                        .to_owned(),
                ));
            } else {
                keys.push(typing(picker.noun()));
            }
            keys.extend(select);
            keys.push(("<Enter>", picker.enter_hint().to_owned()));
            if picker.can_peek() {
                keys.push(("<Tab>", "go there, keeping the palette open".to_owned()));
            }
            if *picker == Picker::Tasks {
                keys.push((
                    "<Ctrl d>",
                    "details, and what its Claude session used (tokens, cost, lines)".to_owned(),
                ));
                keys.push(("<Tab> <Shift Tab>", "filter by state".to_owned()));
                keys.push((
                    "<Ctrl r>",
                    "run the task again / continue the session in a new tab".to_owned(),
                ));
                keys.push(("<Ctrl e>", "edit the task".to_owned()));
                keys.push((
                    "<Ctrl x>",
                    "delete the task / forget the session".to_owned(),
                ));
                keys.push(("<Alt d>", "compact / detailed rows".to_owned()));
            } else if *picker == Picker::Agents {
                keys.push((
                    "<Ctrl Enter>",
                    "go to it if it runs in a pane, else continue it in a new tab".to_owned(),
                ));
                keys.push((
                    "<Ctrl r>",
                    "continue it in a new tab (a fork, if it runs now)".to_owned(),
                ));
                keys.push((
                    "<Tab>",
                    "filters: search in, fuzzy, sort, agent, live, folder".to_owned(),
                ));
                keys.push((
                    "<Ctrl d>",
                    "details: dates, folder, transcript, tokens and their cost".to_owned(),
                ));
                keys.push((
                    "<Ctrl k>",
                    "more: preview, details, go to, continue, show only ones like it".to_owned(),
                ));
                keys.push((
                    "<Alt a>",
                    "only the conversations of the selected one's agent (again: all)".to_owned(),
                ));
                keys.push((
                    "<Alt s>",
                    "search titles only / what was said (full text)".to_owned(),
                ));
                keys.push((
                    "<Alt z>",
                    "fuzzy: close words too (typos; in titles, the letters in order)".to_owned(),
                ));
                keys.push((
                    "<Alt w>",
                    "only the conversations in the selected one's folder (again: all)".to_owned(),
                ));
                keys.push(("<Alt d>", "compact / detailed rows".to_owned()));
            } else if *picker == Picker::Projects {
                keys.push(("<Tab>", "sort by recently opened / name".to_owned()));
                keys.push(("<Ctrl k>", "open with… (VS Code, nvim, yazi)".to_owned()));
                keys.extend(project_keys());
                keys.push((
                    "<Ctrl d>",
                    "details: branch, uncommitted changes, lines changed lately".to_owned(),
                ));
                keys.push((
                    "<Ctrl x>",
                    "forget the project (until a pane goes there again)".to_owned(),
                ));
            } else if let Some(hint) = picker.remove_hint() {
                keys.push(("<Ctrl x>", hint.to_owned()));
            }
            keys.extend(edit_search);
            keys.push(("<Esc>", back.to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::SettingEditor(_) => {
            keys.extend([
                ("<Ctrl s>", "save to the config file".to_owned()),
                ("<Ctrl r>", "start over from the default".to_owned()),
                ("<Enter>", "new line".to_owned()),
                ("<Tab>", "indent".to_owned()),
                ("<↑↓> <PgUp> <PgDn>", "move between lines".to_owned()),
                ("<←→> <Home> <End>", "move the cursor".to_owned()),
                ("<Ctrl ←→> <Alt ←→>", "move by word".to_owned()),
                ("<Ctrl a> <Ctrl e>", "start / end of the line".to_owned()),
                ("<Ctrl u>", "delete to the start of the line".to_owned()),
                ("<Ctrl w> <Alt Bksp>", "delete the word before".to_owned()),
                ("<Esc>", "back, without saving".to_owned()),
                ("<Ctrl c>", "close".to_owned()),
            ]);
        },
        View::TaskForm(_) => {
            keys.extend([
                ("<Tab> <Shift Tab>", "next / previous field".to_owned()),
                ("<↑↓>", "move between lines and fields".to_owned()),
                ("<Enter>", "new line (prompt), next field".to_owned()),
                ("<←→> <Home> <End>", "move the cursor".to_owned()),
                ("<Ctrl ←→> <Alt ←→>", "move by word".to_owned()),
                ("<Ctrl a> <Ctrl e>", "start / end of the line".to_owned()),
                ("<Ctrl u>", "delete to the start of the line".to_owned()),
                ("<Ctrl w> <Alt Bksp>", "delete the word before".to_owned()),
                ("<←→>", "when, usage, notify: change".to_owned()),
                ("<PgUp> <PgDn>", "when: a week later / earlier".to_owned()),
                ("<0-9>", "when: type the time, usage: the %".to_owned()),
                ("<Bksp>", "when: run by hand, usage: any left".to_owned()),
                ("<Space>", "notify: change".to_owned()),
                ("<Ctrl s>", "save".to_owned()),
                ("<Ctrl r>", "save and run now".to_owned()),
                ("<Esc>", back.to_owned()),
                ("<Ctrl c>", "close".to_owned()),
            ]);
        },
        View::Details {
            of: Target::Project(_),
            ..
        } => {
            keys.push(("<Enter>", "open in a new tab".to_owned()));
            keys.push(("<Ctrl k>", "open with… (VS Code, nvim, yazi)".to_owned()));
            keys.extend(project_keys());
            keys.push(("<r>", "read the stats again".to_owned()));
            keys.push(("<Esc>", "back to the list".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::AgentDelete { .. } => {
            keys.push(("<y>", "delete them, for good".to_owned()));
            keys.push(("<Esc>", "back to the list, without deleting".to_owned()));
        },
        View::AgentDetails { .. } => {
            keys.push(("<Enter>", "preview the conversation".to_owned()));
            keys.push((
                "<Ctrl Enter>",
                "go to it if it runs in a pane, else continue it in a new tab".to_owned(),
            ));
            keys.push((
                "<Ctrl r>",
                "continue it in a new tab (a fork, if it runs)".to_owned(),
            ));
            keys.push(("<Esc>", "back to the list".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::AgentFilters { .. } => {
            keys.push(("<↑↓>", "select a row".to_owned()));
            keys.push(("<←→> <Space>", "change it / choose the folder".to_owned()));
            keys.push(("<Enter>", "choose the folder, back to the list".to_owned()));
            keys.push(("<Esc> <Tab>", "back to the list".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::AgentPreview(_) => {
            keys.push(("<↑↓> <PgUp> <PgDn>", "scroll".to_owned()));
            keys.push(("<Home> <End>", "the start / the end".to_owned()));
            keys.push(("<n> <N>", "next / previous message that matches".to_owned()));
            keys.push((
                "<Enter>",
                "go to it if it runs in a pane, else continue it in a new tab".to_owned(),
            ));
            keys.push((
                "<Ctrl r>",
                "continue it in a new tab (a fork, if it runs now)".to_owned(),
            ));
            keys.push(("<Esc>", "back to the list".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::Details { .. } => {
            keys.push(("<Enter>", "go to it, or run / continue it".to_owned()));
            keys.push(("<r>", "add up the stats again".to_owned()));
            keys.push(("<Esc>", "back to the list".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::Menu(Menu {
            of: MenuOf::Path(_),
            ..
        }) => {
            keys.extend(select);
            keys.push(("<Enter>", "do it".to_owned()));
            keys.push(("<o g y l i 2…>", "do what the key is next to".to_owned()));
            keys.push(("<Esc> <Ctrl c>", "close".to_owned()));
        },
        View::Menu(_) => {
            keys.extend(select);
            keys.push(("<Enter>", "do it".to_owned()));
            keys.push(("<Esc>", "back".to_owned()));
            keys.push(("<Ctrl c>", "close".to_owned()));
        },
        View::CaptureKey(_) => {},
    }
    keys.push(("<F1>", "these keys (any key closes them)".to_owned()));
    keys
}

/// The keys of the page (F1), in place of the page.
fn render_page_keys(panel: &mut Panel, rows: usize, cols: usize) {
    let keys = page_keys(panel);
    let title = format!(" Keys: {} ", title_of(&panel.view));
    let text = Text::from(truncate(&title, cols)).color_range(2, 0..title.chars().count());
    print_text_with_coordinates(text, 0, 0, Some(cols), None);
    let height = rows.saturating_sub(3);
    let scroll = panel
        .keys_shown
        .unwrap_or(0)
        .min(keys.len().saturating_sub(height));
    panel.keys_shown = Some(scroll);
    let key_width = keys
        .iter()
        .map(|(key, _)| key.chars().count())
        .max()
        .unwrap_or(0)
        .min(cols / 2);
    for (row, (key, what)) in keys.iter().skip(scroll).take(height).enumerate() {
        let line = format!(" {:<key_width$}  {}", truncate(key, key_width), what);
        let text = Text::from(truncate(&line, cols)).color_range(3, 1..1 + key_width);
        print_text_with_coordinates(text, 0, 2 + row, Some(cols), None);
    }
    let footer = if keys.len() > height {
        "<↑↓> scroll  <any key> close"
    } else {
        "<any key> close"
    };
    let text = Text::from(truncate(footer, cols))
        .color_substring(3, "<↑↓>")
        .color_substring(3, "<any key>");
    print_text_with_coordinates(text, 0, rows.saturating_sub(1), Some(cols), None);
}

/// Edits what is typed into the palette at its cursor (moves the cursor, types, deletes): the
/// selection goes back to the first match if the text changed.
fn edit_input(panel: &mut Panel, edit: impl FnOnce(&mut TextEdit)) {
    let len = panel.input.chars().count();
    let mut text = TextEdit::with_cursor(&panel.input, len.saturating_sub(panel.input_after));
    edit(&mut text);
    let changed = text.chars().len() != len || text.text() != panel.input;
    panel.input_after = text.chars().len() - text.cursor();
    if changed {
        panel.input = text.text();
        panel.selected = 0;
    }
}

fn set_view(slot_id: SlotId, panel: &mut Panel, view: View) {
    scan_sessions_for(&view);
    let title_changed = title_of(&panel.view) != title_of(&view);
    let leaves_palette = panel.view == View::Palette && view != View::Palette;
    let back_to_palette = panel.view != View::Palette && view == View::Palette;
    if leaves_palette {
        panel.palette_back = Some((std::mem::take(&mut panel.input), panel.selected));
    }
    panel.view = view;
    panel.input.clear();
    panel.input_after = 0;
    panel.selected = 0;
    if back_to_palette {
        if let Some((input, selected)) = panel.palette_back.take() {
            panel.input = input;
            panel.input_after = 0;
            panel.selected = selected;
        }
    }
    panel.scroll_offset = 0;
    panel.captured_key = None;
    panel.keys_shown = None;
    panel.help_mode = None;
    if title_changed {
        update_title(slot_id, &panel.view);
    }
}

/// The server looks for the other sessions on the machine only when asked, so SessionUpdate
/// otherwise lists just the current one. The scan comes back to every plugin as a SessionUpdate.
fn scan_sessions_for(view: &View) {
    if *view == View::Pick(Picker::Sessions) {
        let _ = get_session_list();
    }
}

// reports are about one a second, so this gives a change a few seconds to reach the server
const MAX_STALE_METER_REPORTS: usize = 5;

type MeterSettings = (
    Vec<SystemMeter>,
    SystemMetersPosition,
    SystemMetersStyle,
    SystemMetersLabels,
    SystemMetersHideFrom,
);

fn meter_settings_of(stats: &SystemStats) -> MeterSettings {
    (
        stats.meters.clone(),
        stats.position,
        stats.style,
        stats.labels,
        stats.hide_from,
    )
}

/// A row of the "Configure system meters" screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MeterRow {
    Meter(SystemMeter),
    Position,
    Style,
    Labels,
    HideFrom,
}

impl MeterRow {
    const COUNT: usize = SystemMeter::ALL.len() + 4;
    /// The rows for `meters` (the ones shown): those first, in the order they are shown in, then
    /// the others, then the options.
    fn all(meters: &[SystemMeter]) -> Vec<MeterRow> {
        let hidden = SystemMeter::ALL.iter().filter(|m| !meters.contains(m));
        meters
            .iter()
            .chain(hidden)
            .map(|meter| MeterRow::Meter(*meter))
            .chain([
                MeterRow::Position,
                MeterRow::Style,
                MeterRow::Labels,
                MeterRow::HideFrom,
            ])
            .collect()
    }
}

fn meter_title(meter: SystemMeter) -> &'static str {
    match meter {
        SystemMeter::Cpu => "CPU",
        SystemMeter::Ram => "RAM",
        SystemMeter::Disk => "Disk (how busy the system drive is)",
        SystemMeter::Net => "Network (download + upload, of the fastest seen)",
        SystemMeter::Git => "Git: lines added and removed in the focused pane's repository",
        SystemMeter::ClaudeSession => "AI: Claude usage, current session (5-hour limit)",
        SystemMeter::ClaudeWeekly => "AI7: Claude usage, this week",
    }
}

/// The next (or previous) of `options` after `current`, wrapping around.
fn cycle<T: Copy + PartialEq>(options: &[T], current: T, step: isize) -> T {
    let index = options.iter().position(|o| *o == current).unwrap_or(0) as isize;
    let len = options.len() as isize;
    options[((index + step) % len + len) as usize % options.len()]
}

/// What the meters look like in the bar, with made up values (drawn by the same code as the
/// bars plugin).
fn meter_preview(settings: &MeterSettings) -> String {
    const MIB: u64 = 1024 * 1024;
    let (meters, position, style, labels, hide_from) = settings.clone();
    let stats = SystemStats {
        meters,
        position,
        style,
        labels,
        hide_from,
        cpu_percent: 45.0,
        memory_used_bytes: 7,
        memory_total_bytes: 10,
        disk_busy_percent: Some(20.0),
        network_received_bytes_per_second: 2 * MIB,
        network_transmitted_bytes_per_second: MIB,
        network_peak_bytes_per_second: 10 * MIB,
        claude_session_percent: Some(62.0),
        claude_weekly_percent: Some(37.0),
        git_changes: Some((128, 7)),
        ..Default::default()
    };
    let previous = [
        (SystemMeter::Cpu, 80.0),
        (SystemMeter::Ram, 70.0),
        (SystemMeter::Disk, 5.0),
        (SystemMeter::Net, 50.0),
        (SystemMeter::ClaudeSession, 50.0),
        (SystemMeter::ClaudeWeekly, 37.0),
    ];
    stats
        .system_meters_parts(&previous, 0.0)
        .into_iter()
        .map(|part| part.text)
        .collect()
}

fn title_of(view: &View) -> &'static str {
    match view {
        View::Help => "Keybindings",
        View::Menu(Menu {
            of: MenuOf::Path(_),
            ..
        }) => "Path",
        View::Pick(picker) => picker.title(),
        View::Details {
            of: Target::Project(_),
            ..
        } => "Git project",
        View::TaskForm(_) | View::Details { .. } => "AI task",
        View::Bridge => "Zellij Remote",
        View::AgentPreview(_)
        | View::AgentFilters { .. }
        | View::AgentDetails { .. }
        | View::AgentDelete { .. } => "Agent search",
        _ => "Command Palette",
    }
}

fn update_title(slot_id: SlotId, view: &View) {
    rename_plugin_pane(slot_id, title_of(view));
}

fn render_input(panel: &Panel, cols: usize) {
    let prompt = "> ";
    let placeholder = match panel.view {
        View::Help => "type to search keybindings",
        View::SettingValue(index) if SETTINGS[index].accepts_free_text() => {
            "type a value or pick a suggestion"
        },
        View::SettingValue(_) => "pick a value",
        View::RenameSession => "type the new session name",
        View::Pick(Picker::Sessions) => "type to search sessions, or a new session name",
        View::Pick(Picker::Tabs) => "type to search tabs",
        View::Pick(Picker::Layouts) => "type to search layouts",
        View::Pick(Picker::Tasks) => "type to search tasks, or the prompt of a new one",
        View::Pick(Picker::Agents) => "type to search conversations (in:<path> for a folder)",
        View::Pick(Picker::Projects) => "type to search projects",
        View::Pick(Picker::Changes) => "type to search changed files (Alt c: commit)",
        View::Pick(Picker::Inbox) => "type to search what is waiting",
        View::Pick(Picker::Status) => "type to search the agents",
        View::Pick(_) => "type to search panes",
        _ => "type to search commands",
    };
    let text = if panel.input.is_empty() {
        Text::from(truncate(&format!("{}{}", prompt, placeholder), cols))
            .color_range(3, 0..prompt.len())
            .dim_range(prompt.len()..)
    } else {
        // (scrolled sideways to keep the cursor in view, the end of the text shown if it can be)
        let line: Vec<char> = format!("{}{} ", prompt, panel.input).chars().collect();
        let len = line.len();
        let cursor = len - 1 - panel.input_after.min(len - 1 - prompt.len());
        let start = len.saturating_sub(cols).min(cursor);
        let shown: String = line[start..].iter().take(cols).collect();
        // (what was typed in the plain text color: the cursor is drawn on its own)
        let text = Text::from(shown);
        let text = if start < prompt.len() {
            text.color_range(3, 0..prompt.len() - start)
        } else {
            text
        };
        print_text_with_coordinates(text, 0, 1, Some(cols), None);
        print_cursor(line[cursor], cursor - start, 1);
        return;
    };
    print_text_with_coordinates(text, 0, 1, Some(cols), None);
}

/// The colour of an agent's sign on the "Agent status" page: red when it needs you, the
/// working and done ones in colours of their own, idle dimmed.
fn mark_color(text: Text, section: agent_status::Section, range: std::ops::Range<usize>) -> Text {
    match section {
        agent_status::Section::NeedsYou => text.error_color_range(range),
        agent_status::Section::Working => text.color_range(0, range),
        agent_status::Section::Done => text.color_range(1, range),
        agent_status::Section::Idle => text.dim_range(range),
    }
}

/// A line of a diff on the "Git changes" page: its line number (the new one, or the old one of
/// a removed line), its sign and its text, coloured.
fn print_diff_line(line: &changes::DiffLine, x: usize, y: usize, cols: usize) {
    use changes::DiffLine;
    let (number, sign, body) = match line {
        DiffLine::Hunk(text) => {
            let text = Text::from(
                format!("{:<cols$}", truncate(&format!("     {}", text), cols)).as_str(),
            )
            .color_range(1, 0..cols.min(5 + text.chars().count()))
            .dim_all();
            print_text_with_coordinates(text, x, y, Some(cols), None);
            return;
        },
        DiffLine::Note(text) => {
            let text = Text::from(
                format!("{:<cols$}", truncate(&format!("     {}", text), cols)).as_str(),
            )
            .dim_all();
            print_text_with_coordinates(text, x, y, Some(cols), None);
            return;
        },
        DiffLine::Added { new, text } => (*new, '+', text),
        DiffLine::Removed { old, text } => (*old, '-', text),
        DiffLine::Context { new, text } => (*new, ' ', text),
    };
    let gutter = format!("{:>4} {}", number, sign);
    let line = format!("{:<cols$}", truncate(&format!("{} {}", gutter, body), cols));
    let len = line.chars().count();
    let mut text = Text::from(line.as_str()).dim_range(0..4);
    text = match sign {
        '+' => text.success_color_range(5..len),
        '-' => text.error_color_range(5..len),
        _ => text,
    };
    print_text_with_coordinates(text, x, y, Some(cols), None);
}

/// Where the "Git changes" page puts the files, and the open diff: beside them when the page is
/// wide (a terminal cell is about twice as tall as wide), under them when it is tall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChangesLayout {
    list_cols: usize,
    list_rows: usize,
    diff: Option<DiffArea>,
}

/// The open diff's part of the "Git changes" page (its first row is the file's name), from the
/// page's top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DiffArea {
    x: usize,
    y: usize,
    cols: usize,
    /// the diff's rows (under its name)
    rows: usize,
    beside: bool,
}

impl ChangesLayout {
    fn of(cols: usize, rows: usize, open: bool) -> Self {
        let whole = ChangesLayout {
            list_cols: cols,
            list_rows: rows,
            diff: None,
        };
        if !open || rows < 4 {
            return whole;
        }
        if cols >= 2 * rows && cols >= 80 {
            // (the files get two fifths, at least what a path needs)
            let list_cols = (cols * 2 / 5).clamp(30, cols - 40);
            ChangesLayout {
                list_cols,
                list_rows: rows,
                diff: Some(DiffArea {
                    x: list_cols + 1,
                    y: 0,
                    cols: cols - list_cols - 1,
                    rows: rows - 1,
                    beside: true,
                }),
            }
        } else {
            let list_rows = (rows / 2).max(2);
            ChangesLayout {
                list_cols: cols,
                list_rows,
                diff: Some(DiffArea {
                    x: 0,
                    y: list_rows,
                    cols,
                    rows: rows - list_rows - 1,
                    beside: false,
                }),
            }
        }
    }
}

fn render_no_matches(cols: usize) {
    let text = Text::from(truncate(" No matches", cols)).dim_all();
    print_text_with_coordinates(text, 0, 2, Some(cols), None);
}

/// Like `clamp_scroll`, for items of several rows (`heights`): the selected one is shown whole if
/// it fits, and there are no empty rows at the end while scrolled.
fn clamp_scroll_rows(panel: &mut Panel, heights: &[usize], height: usize) {
    let rows = |range: &[usize]| range.iter().sum::<usize>();
    panel.selected = panel.selected.min(heights.len().saturating_sub(1));
    panel.scroll_offset = panel.scroll_offset.min(panel.selected);
    while panel.scroll_offset < panel.selected
        && rows(&heights[panel.scroll_offset..=panel.selected]) > height
    {
        panel.scroll_offset += 1;
    }
    while panel.scroll_offset > 0 && rows(&heights[panel.scroll_offset - 1..]) <= height {
        panel.scroll_offset -= 1;
    }
}

/// Splits `s` into lines of at most `width` characters.
fn wrap_chars(s: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    chars
        .chunks(width.max(1))
        .map(|chunk| chunk.iter().collect())
        .collect()
}

fn clamp_scroll(panel: &mut Panel, len: usize, height: usize) {
    panel.selected = panel.selected.min(len.saturating_sub(1));
    if panel.selected < panel.scroll_offset {
        panel.scroll_offset = panel.selected;
    } else if height > 0 && panel.selected >= panel.scroll_offset + height {
        panel.scroll_offset = panel.selected + 1 - height;
    }
    panel.scroll_offset = panel.scroll_offset.min(len.saturating_sub(height));
}

/// How well a command name matches what was typed: the whole phrase in the name beats the
/// name starting with the first word, which beats the words merely appearing somewhere.
fn match_score(name: &str, input: &str) -> u8 {
    let name = name.to_lowercase();
    let input = input.trim().to_lowercase();
    if input.is_empty() {
        return 0;
    }
    let first_word = input.split_whitespace().next().unwrap_or("");
    if name.contains(&input) {
        3
    } else if name
        .split_whitespace()
        .any(|word| word.starts_with(first_word))
    {
        2
    } else if input.split_whitespace().all(|word| name.contains(word)) {
        1
    } else {
        0
    }
}

/// Sorts keybindings (by mode, then key) so that the same keybindings always compare equal.
fn normalize_keybinds(keybinds: &mut [(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)]) {
    keybinds.sort_by_cached_key(|(mode, _)| format!("{:?}", mode));
    for (_, binds) in keybinds.iter_mut() {
        binds.sort_by_cached_key(|(key, _)| key.to_string());
    }
}

fn query_words(input: &str) -> Vec<String> {
    input
        .to_lowercase()
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_owned();
    }
    let mut truncated: String = s.chars().take(width.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn truncate_start(s: &str, width: usize) -> String {
    let len = s.chars().count();
    if len <= width {
        return s.to_owned();
    }
    s.chars().skip(len - width).collect()
}

/// Keybindings that run an action from a sub-mode usually end by switching back to the base
/// mode - that last step is not part of the action itself.
fn strip_mode_reset(actions: &[Action], base_mode: InputMode) -> Vec<Action> {
    let mut actions = actions.to_vec();
    if actions.len() > 1 {
        if let Some(Action::SwitchToMode { input_mode }) = actions.last() {
            if *input_mode == base_mode || *input_mode == InputMode::Normal {
                actions.pop();
            }
        }
    }
    actions
}

fn action_matches(a: &Action, b: &Action) -> bool {
    // messages to the palette match by name, whichever way the palette is referred to
    if let (Some(a), Some(b)) = (commands::palette_message(a), commands::palette_message(b)) {
        return a == b;
    }
    match (a, b) {
        (
            Action::LaunchOrFocusPlugin { plugin: a, .. },
            Action::LaunchOrFocusPlugin { plugin: b, .. },
        ) => plugin_name(&a.location_string()) == plugin_name(&b.location_string()),
        _ => a.shallow_eq(b),
    }
}

fn plugin_name(location: &str) -> &str {
    location.strip_prefix("zellij:").unwrap_or(location)
}

fn actions_match(a: &[Action], b: &[Action]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| action_matches(a, b))
}

/// Finds the keys that trigger `actions` starting from the base mode, either directly (eg.
/// "Alt n") or by first switching to another mode (eg. "Ctrl p, n").
fn find_key_sequence(
    keybinds: &Keybinds,
    base_mode: InputMode,
    actions: &[Action],
) -> Option<String> {
    let binds_for = |mode: InputMode| {
        keybinds
            .iter()
            .find(|(m, _)| *m == mode)
            .map(|(_, binds)| binds.as_slice())
            .unwrap_or(&[])
    };
    let shortest_key = |mode: InputMode| {
        binds_for(mode)
            .iter()
            .filter(|(_, bound)| actions_match(&strip_mode_reset(bound, base_mode), actions))
            .map(|(key, _)| key.to_string())
            .min_by_key(|key| key.len())
    };
    if let Some(key) = shortest_key(base_mode) {
        return Some(key);
    }
    binds_for(base_mode)
        .iter()
        .filter_map(|(mode_key, bound)| match bound.as_slice() {
            [Action::SwitchToMode { input_mode }] if *input_mode != base_mode => {
                shortest_key(*input_mode).map(|key| format!("{}, {}", mode_key, key))
            },
            _ => None,
        })
        .min_by_key(|sequence| sequence.len())
}

/// Moves every key that triggers `actions` to `new_key`, in each mode it is bound in. When the
/// actions are not bound anywhere yet, they are bound in the base mode.
fn plan_rebind(
    keybinds: &Keybinds,
    base_mode: InputMode,
    actions: &[Action],
    new_key: &KeyWithModifier,
) -> (
    Vec<(InputMode, KeyWithModifier)>,
    Vec<(InputMode, KeyWithModifier, Vec<Action>)>,
) {
    let mut keys_to_unbind = vec![];
    let mut keys_to_bind = vec![];
    for (mode, binds) in keybinds {
        let mut bound_in_mode = None;
        for (key, bound) in binds {
            if actions_match(&strip_mode_reset(bound, base_mode), actions) {
                if key != new_key {
                    keys_to_unbind.push((*mode, key.clone()));
                }
                bound_in_mode.get_or_insert_with(|| bound.clone());
            }
        }
        if let Some(bound) = bound_in_mode {
            keys_to_bind.push((*mode, new_key.clone(), bound));
        }
    }
    if keys_to_bind.is_empty() {
        keys_to_bind.push((base_mode, new_key.clone(), actions.to_vec()));
    }
    (keys_to_unbind, keys_to_bind)
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_typed_is_edited_at_the_cursor() {
        use super::{edit_input, Panel, TextEdit};
        let mut panel = Panel::default();
        for c in "ctrl entr".chars() {
            edit_input(&mut panel, |e| e.insert(c));
        }
        // back to the start of "entr", then on to fix the typo
        edit_input(&mut panel, TextEdit::word_left);
        edit_input(&mut panel, TextEdit::right);
        edit_input(&mut panel, TextEdit::right);
        edit_input(&mut panel, TextEdit::right);
        panel.selected = 3;
        edit_input(&mut panel, |e| e.insert('e'));
        assert_eq!(panel.input, "ctrl enter");
        assert_eq!(panel.input_after, 1);
        assert_eq!(panel.selected, 0);
        // moving does not change the selection; Home, Delete, End
        panel.selected = 2;
        edit_input(&mut panel, TextEdit::to_start);
        assert_eq!((panel.input_after, panel.selected), (10, 2));
        edit_input(&mut panel, TextEdit::delete);
        assert_eq!(panel.input, "trl enter");
        edit_input(&mut panel, |e| e.end());
        edit_input(&mut panel, TextEdit::delete_word);
        assert_eq!((panel.input.as_str(), panel.input_after), ("trl ", 0));
    }

    #[test]
    #[ignore]
    fn real_preview_rows() {
        let path = std::env::var("PREVIEW_TEXT").unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let words = vec!["ctrl enter repla".to_owned()];
        for line in text.lines() {
            let Some(message) = agents::parse_message(line) else {
                continue;
            };
            let _ = agents::word_ranges(&message.text, &words);
            for paragraph in message.text.lines() {
                for width in [40, 58, 90] {
                    for (row, ranges) in super::wrap_with_words(paragraph, width, &words) {
                        let line = format!("   {}", row);
                        for r in ranges {
                            let (a, b) = (r.start + 3, r.end + 3);
                            if b <= line.len()
                                && line.is_char_boundary(a)
                                && line.is_char_boundary(b)
                            {
                                let _ = super::char_range(&line, a..b);
                            }
                        }
                    }
                }
            }
        }
    }

    use super::*;

    #[test]
    fn clicks_find_the_entry_rendered_on_their_row() {
        let mut panel = Panel::default();
        // an entry of one row, then one of three (eg. a picker item with rows under it)
        panel.add_hit(2, 1, 4);
        panel.add_hit(3, 3, 5);
        assert_eq!(panel.entry_at(1), None);
        assert_eq!(panel.entry_at(2), Some(4));
        assert_eq!(panel.entry_at(3), Some(5));
        assert_eq!(panel.entry_at(5), Some(5));
        assert_eq!(panel.entry_at(6), None);
        assert_eq!(panel.entry_at(-1), None);
    }

    fn key(s: &str) -> KeyWithModifier {
        s.parse().unwrap()
    }

    #[test]
    fn rebind_moves_every_key_in_every_mode() {
        let move_mode = vec![Action::SwitchToMode {
            input_mode: InputMode::Move,
        }];
        let keybinds = vec![
            (
                InputMode::Normal,
                vec![(key("Ctrl h"), move_mode.clone()), (key("Alt n"), vec![])],
            ),
            (InputMode::Pane, vec![(key("Ctrl h"), move_mode.clone())]),
            (InputMode::Locked, vec![(key("Ctrl g"), vec![])]),
        ];
        let (unbind, bind) = plan_rebind(&keybinds, InputMode::Normal, &move_mode, &key("Alt m"));
        assert_eq!(
            unbind,
            vec![
                (InputMode::Normal, key("Ctrl h")),
                (InputMode::Pane, key("Ctrl h"))
            ]
        );
        assert_eq!(
            bind,
            vec![
                (InputMode::Normal, key("Alt m"), move_mode.clone()),
                (InputMode::Pane, key("Alt m"), move_mode.clone()),
            ]
        );
    }

    #[test]
    fn the_meters_preview_matches_the_bar() {
        let all = SystemMeter::ALL.to_vec();
        let settings = |style, labels| {
            (
                all.clone(),
                SystemMetersPosition::Bottom,
                style,
                labels,
                SystemMetersHideFrom::Right,
            )
        };
        assert_eq!(
            meter_preview(&settings(
                SystemMetersStyle::Bars,
                SystemMetersLabels::Letters
            )),
            "c ▄ m ▆ d ▂ n ▃ g +128 -7 AI ▅ AI7 ▃"
        );
        assert_eq!(
            meter_preview(&settings(
                SystemMetersStyle::Braille,
                SystemMetersLabels::Emoji
            )),
            "▣ ⣧ ▤ ⣶ ▮ ⣀ ⇅ ⣤ ± +128 -7 AI ⣴ AI7 ⣤"
        );
        assert_eq!(
            meter_preview(&settings(
                SystemMetersStyle::Text,
                SystemMetersLabels::Ascii
            )),
            "CPU  45% RAM  70% DSK  20% NET 3.0M GIT +128 -7 AI  62% AI7  37%"
        );
        assert_eq!(
            meter_preview(&settings(SystemMetersStyle::Bars, SystemMetersLabels::None)),
            "▄▆▂▃ +128 -7 ▅▃"
        );
        assert_eq!(
            cycle(&[1, 2, 3], 1, -1),
            3,
            "stepping back from the first option wraps around"
        );
    }

    #[test]
    fn whole_phrase_matches_rank_first() {
        let input = "cpu meter";
        let toggle = match_score("Toggle CPU meter", input);
        let setting = match_score("Set system meters list (cpu)", input);
        assert!(toggle > setting);
        assert!(match_score("New pane", "new") > match_score("Rename pane", "new"));
        assert_eq!(match_score("anything", ""), 0);
    }

    #[test]
    fn rebind_of_unbound_actions_binds_in_base_mode() {
        let quit = vec![Action::Quit];
        let (unbind, bind) = plan_rebind(&[], InputMode::Normal, &quit, &key("Alt q"));
        assert!(unbind.is_empty());
        assert_eq!(bind, vec![(InputMode::Normal, key("Alt q"), quit)]);
    }
}
