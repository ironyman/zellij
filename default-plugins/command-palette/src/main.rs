mod commands;
mod detected_paths;
mod pickers;
mod remote;
mod settings;
mod text_edit;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;
use zellij_utils::input::command::RunCommandAction;
use zellij_utils::input::layout::RunPluginOrAlias;

use commands::{Command, CommandKind};
use detected_paths::{PathAction, PathMenu};
use pickers::{Item, Picker, Target};
use settings::{Detect, SettingKind, Suggestion, SETTINGS};
use text_edit::TextEdit;

type Keybinds = [(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)];

// smallest size the palette is comfortable at
const MIN_COLUMNS: usize = 60;
const MIN_ROWS: usize = 14;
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
    // editing a long or multi-line setting as a whole
    SettingEditor(SettingEditor),
    // the secondary menu of an entry (Ctrl k): more that can be done with it
    Menu(Menu),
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
    Path(PathAction),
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
    // the keys of the page are shown (F1), scrolled this far
    keys_shown: Option<usize>,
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
    // what was typed into the commands and the one selected, while on another page, to go back
    // to them as they were (see `set_view`)
    palette_back: Option<(String, usize)>,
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
            keys_shown: None,
            help_mode: None,
            return_mode: None,
            hits: vec![],
            header_hits: vec![],
            changes_commit: None,
            palette_back: None,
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
            meters: None,
            saved_values: BTreeMap::new(),
            saving: None,
            unconfirmed_values: BTreeMap::new(),
            pending_meter_settings: None,
            status: None,
        }
    }
}

register_shared_plugin!(State);
impl ZellijSharedPlugin for State {
    fn load(&mut self, _configuration: BTreeMap<String, String>) {
        // (what panicked and where, in Zellij's log: its own hook does not get the message)
        std::panic::set_hook(Box::new(|info| eprintln!("command-palette: {}", info)));
        // the pages (a plugin of their own) loaded now, in the background, so that the first one
        // opened shows right away, where the palette was (rather than the pane the plugin would
        // be started in, empty until it is loaded) - also for a config that does not load them
        load_new_plugin(commands::PAGES_URL, BTreeMap::new(), true, false);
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
            EventType::PastedText,
        ]);
        settings::start_detection();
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
        response
    }
    fn render(&mut self, rows: usize, cols: usize, slot_id: SlotId, client_id: ClientId) {
        if rows < 4 || cols < 10 {
            return;
        }
        let Some(mut panel) = self.panels.remove(&slot_id) else {
            return;
        };
        panel.client_id = Some(client_id);
        panel.docked = is_docked(slot_id);
        self.render_panel(&mut panel, rows, cols);
        self.panels.insert(slot_id, panel);
    }
}

impl State {
    /// Locks the input mode while text is being edited (eg. a setting or an AI task), so that the
    /// keys zellij binds - like Ctrl s, which goes to scroll mode - reach the editor rather than
    /// running their actions. Back to the base mode once nothing is edited anymore.
    fn sync_editing_lock(&mut self) {
        let editing = self.capturing_slot.is_none()
            && self
                .panels
                .values()
                .any(|panel| matches!(panel.view, View::SettingEditor(_)));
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
        if commands::is_pages_message(&pipe_message.name) {
            // (bound to the palette by an earlier config: the pages are a plugin of their own)
            if pipe_message.args.contains_key(commands::TOGGLE_ARG) {
                // (a meter's click: the pages' plugin shows the pane it has open - docked or
                // not - or opens one, docked where the dock layout puts it, else floating; no
                // pane is started for the message)
                commands::send_to_running_pages(&pipe_message.name, pipe_message.args.clone());
            } else {
                commands::send_to_pages(
                    &pipe_message.name,
                    pipe_message.payload.as_deref(),
                    pipe_message.args.clone(),
                );
            }
        } else if pipe_message.name == commands::PAGE_SHOWN_MESSAGE {
            let slot_id = pipe_message
                .args
                .get("palette_slot")
                .and_then(|id| id.parse::<SlotId>().ok());
            if let Some(slot_id) = slot_id.filter(|id| self.panels.contains_key(id)) {
                close(slot_id);
            }
        } else if pipe_message.name == commands::OPEN_MESSAGE {
            self.open();
        } else if let Some(picker) = Picker::from_message(&pipe_message.name) {
            return self.open_from_mode(View::Pick(picker), None, Some(self.input_mode));
        } else if let Some(key) = commands::toggled_setting(&pipe_message.name) {
            self.toggle_setting(key);
        } else if pipe_message.name == commands::OPEN_YAZI_MESSAGE {
            self.open_yazi(None);
        } else if pipe_message.name == commands::OPEN_LAZYGIT_MESSAGE {
            self.open_lazygit(None);
        } else if pipe_message.name == commands::OPEN_NVIM_MESSAGE {
            self.open_nvim(None);
        } else if pipe_message.name == commands::OPEN_FILES_MESSAGE {
            if pipe_message.args.contains_key(commands::TOGGLE_ARG) {
                // (the pages' plugin shows or hides the file manager, or docks it where the dock
                // layout puts it)
                let mut args = pipe_message.args.clone();
                args.insert("cwd".to_owned(), self.default_task_cwd(None));
                commands::send_to_running_pages(&pipe_message.name, args);
            } else {
                self.open_files(None);
            }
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
        match event {
            Event::Key(key) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    state.handle_key(slot_id, panel, key)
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
            Event::RunCommandResult(_exit_code, stdout, _stderr, context) => {
                match settings::handle_detection_result(&stdout, &context) {
                    Some((detect, found)) => {
                        self.detected.insert(detect, found);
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
                self.render_picking(&[Picker::Tabs, Picker::Panes, Picker::TabPanes])
            },
            Event::PaneUpdate(pane_manifest) => {
                let docking_changed = update_docked_slots(&pane_manifest);
                self.ensure_usable_size(&pane_manifest);
                self.ensure_titles(&pane_manifest);
                self.pane_manifest = pane_manifest;
                self.remember_focused_terminals();
                if docking_changed {
                    return self.render_panels();
                }
                self.render_picking(&[Picker::Panes, Picker::TabPanes])
            },
            Event::PastedText(text) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |_state, panel| paste(panel, &text)),
                None => RenderResponse::Nothing,
            },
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
        if let View::Pick(picker) = view {
            if picker.in_pages() {
                commands::send_to_pages(picker.message(), None, BTreeMap::new());
                return RenderResponse::Nothing;
            }
        }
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
    /// Closes the palette for one of the pages (see `commands::send_to_pages`), which opens where
    /// the palette was, at its size.
    fn hand_over(&self, slot_id: SlotId, name: &str, payload: Option<&str>) {
        let mut args = BTreeMap::new();
        let pane = self
            .pane_manifest
            .panes
            .values()
            .flatten()
            .find(|pane| pane.is_plugin && pane.id == slot_id && pane.is_floating);
        let Some(pane) = pane else {
            close(slot_id);
            commands::send_to_pages(name, payload, args);
            return;
        };
        args.insert("x".to_owned(), pane.pane_x.to_string());
        args.insert("y".to_owned(), pane.pane_y.to_string());
        args.insert("width".to_owned(), pane.pane_columns.to_string());
        args.insert("height".to_owned(), pane.pane_rows.to_string());
        // (closed once the page is drawn over it, see `commands::PAGE_SHOWN_MESSAGE`)
        args.insert("palette_slot".to_owned(), slot_id.to_string());
        let coordinates = FloatingPaneCoordinates::new(
            Some(pane.pane_x.to_string()),
            Some(pane.pane_y.to_string()),
            Some(pane.pane_columns.to_string()),
            Some(pane.pane_rows.to_string()),
            None,
            Some(false),
        );
        commands::send_to_pages_at(name, payload, args, coordinates);
    }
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
        let is_list = !panel.hits.is_empty() || panel.keys_shown.is_some();
        match mouse {
            Mouse::LeftClick(line, _column) => match panel.entry_at(line) {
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
        if panel.view == View::Meters {
            if let Some(should_render) = self.handle_meters_key(panel, &key) {
                return should_render;
            }
        }
        if matches!(panel.view, View::SettingEditor(_)) {
            return self.handle_setting_editor_key(slot_id, panel, &key);
        }
        if let View::Menu(menu) = panel.view.clone() {
            return self.handle_menu_key(slot_id, panel, menu, &key);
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
            View::CaptureKey(_) | View::RenameSession | View::SettingEditor(_) | View::Menu(_) => 0,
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
                        self.hand_over(slot_id, commands::LAUNCH_TASK_MANAGER_MESSAGE, None);
                        return;
                    },
                    CommandKind::ShowClaudeUsage => {
                        self.hand_over(slot_id, commands::SHOW_CLAUDE_USAGE_MESSAGE, None);
                        return;
                    },
                    CommandKind::KeybindPreset(preset) => {
                        // (applied and saved in the config file, only that attribute)
                        let config = format!("keybinds preset=\"{}\"", preset);
                        let save_configuration_file = true;
                        reconfigure(config.clone(), save_configuration_file);
                        self.status = Some(Status::Saving(config));
                        close(slot_id);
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
                    CommandKind::OpenFiles => {
                        let client_id = panel.client_id;
                        close(slot_id);
                        self.open_files(client_id);
                        return;
                    },
                    CommandKind::ShowMonitor(message) => {
                        let message = *message;
                        self.hand_over(slot_id, message, None);
                        return;
                    },
                    // (the bridge's commands, and its panel, are the pages')
                    CommandKind::Remote(command) => {
                        let command = *command;
                        self.hand_over(slot_id, commands::REMOTE_MESSAGE, Some(command.name()));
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
                    CommandKind::Pick(picker) if picker.in_pages() => {
                        let picker = *picker;
                        self.hand_over(slot_id, picker.message(), None);
                        return;
                    },
                    CommandKind::Pick(picker) => {
                        let picker = *picker;
                        set_view(slot_id, panel, View::Pick(picker));
                        panel.close_on_back = false;
                        return;
                    },
                    CommandKind::NewTask => {
                        self.hand_over(slot_id, commands::NEW_TASK_MESSAGE, None);
                        return;
                    },
                    CommandKind::TaskBoard => {
                        self.hand_over(slot_id, commands::TASK_BOARD_MESSAGE, None);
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
                    target => {
                        // close first so that the palette does not stay behind in the tab we leave
                        close(slot_id);
                        go_to(target);
                    },
                }
                return;
            },
            View::CaptureKey(_) | View::Meters | View::SettingEditor(_) | View::Menu(_) => return,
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
        if let (MenuAction::Path(action), MenuOf::Path(path_menu)) = (action, &menu.of) {
            // (the mode stays the base mode, like after the keys of scroll mode that do these)
            close(slot_id);
            path_menu.run(action, self.large_pane_coordinates());
            return;
        }
        match action {
            // the command is selected again on the page it was on
            MenuAction::Run => {
                self.leave_menu(slot_id, panel, &menu);
                self.run_selected(slot_id, panel);
            },
            MenuAction::Rebind => {
                self.leave_menu(slot_id, panel, &menu);
                self.rebind_selected(slot_id, panel);
            },
            _ => {},
        }
    }
    fn render_menu(&self, panel: &mut Panel, menu: &Menu, rows: usize, cols: usize) {
        let name = match &menu.of {
            MenuOf::Command(index) => self.commands[*index].name.to_owned(),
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
    /// Where a new task runs unless changed: the working directory of the shell the user was in
    /// before the palette opened, or the one the session started in.
    fn default_task_cwd(&self, client_id: Option<ClientId>) -> String {
        self.focused_terminal(client_id)
            .and_then(|pane| get_pane_cwd(PaneId::Terminal(pane)).ok())
            .unwrap_or_else(|| get_plugin_ids().initial_cwd)
            .display()
            .to_string()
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
    /// Opens the file manager (Strider) in a large floating pane, in the working directory of the
    /// focused pane.
    fn open_files(&mut self, client_id: Option<ClientId>) {
        let cwd = PathBuf::from(self.default_task_cwd(client_id));
        let configuration = BTreeMap::from([("caller_cwd".to_owned(), cwd.display().to_string())]);
        let plugin = match RunPluginOrAlias::from_url(
            commands::FILES_URL,
            &Some(configuration),
            None,
            Some(cwd.clone()),
        ) {
            Ok(plugin) => plugin,
            Err(e) => {
                eprintln!("Failed to open the file manager: {}", e);
                return;
            },
        };
        let action = Action::NewFloatingPluginPane {
            plugin,
            pane_name: Some("Files".to_owned()),
            skip_cache: false,
            cwd: Some(cwd),
            coordinates: self.large_pane_coordinates(),
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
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
        if panel.view == View::Meters {
            self.render_meters(panel, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::SettingEditor(editor) = &mut panel.view {
            self.render_setting_editor(editor, rows, cols);
            self.render_footer(panel, rows, cols);
            return;
        }
        if let View::Menu(menu) = panel.view.clone() {
            self.render_menu(panel, &menu, rows, cols);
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
            View::Pick(picker) => self.render_picker(panel, picker, list_height, cols),
            View::CaptureKey(_) | View::Meters | View::SettingEditor(_) | View::Menu(_) => {},
        }
        self.render_footer(panel, rows, cols);
    }
    fn render_header(&self, panel: &Panel, cols: usize) {
        if let View::SettingValue(index) = panel.view {
            self.render_setting_header(index, cols);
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
                let line = match panel.view {
                    View::Pick(picker) => {
                        pick_hints = format!(
                            "<↑↓> select  <Enter> {}{}{}  <Esc> {}",
                            picker.enter_hint(),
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
                    View::SettingValue(index) if SETTINGS[index].accepts_free_text() => {
                        "<↑↓> select  <Tab> edit  <Enter> save to config  <Esc> back"
                    },
                    View::SettingValue(_) => "<↑↓> select  <Enter> save to config  <Esc> back",
                    View::RenameSession => "<Enter> rename  <Ctrl u> clear  <Esc> back",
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
            // (the pages' plugin's)
            Picker::Tasks
            | Picker::Projects
            | Picker::Agents
            | Picker::Changes
            | Picker::Repos
            | Picker::Inbox
            | Picker::Status => vec![],
        }
    }
    /// The items of a picker that match what was typed, best matches first.
    fn picker_matches(&self, picker: Picker, panel: &Panel) -> Vec<Item> {
        let items = self.picker_items(picker, panel);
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
            Target::NewSession(_) | Target::Layout(_) => return,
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
        // grown where it is (around its middle, kept in the tab), not moved: eg. a pane just
        // pulled off a dock is under the pointer, and dragged on from there
        let coordinates: Vec<_> = too_small
            .filter_map(|pane| {
                let new_width = pane.pane_columns.max(width);
                let new_height = pane.pane_rows.max(height);
                let x = (pane.pane_x + pane.pane_columns / 2)
                    .saturating_sub(new_width / 2)
                    .min(tab_columns.saturating_sub(new_width));
                let y = pane.pane_y.min(tab_rows.saturating_sub(new_height));
                FloatingPaneCoordinates::new(
                    Some(x.to_string()),
                    Some(y.to_string()),
                    Some(new_width.to_string()),
                    Some(new_height.to_string()),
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

impl State {}

/// Draws the text cursor over `under`, the character it is on.
fn print_cursor(under: char, x: usize, y: usize) {
    print_text_with_coordinates(Text::from(under.to_string()).selected(), x, y, None, None);
}

/// Pasted text goes where typed text would: into the field being edited, or the search.
fn paste(panel: &mut Panel, text: &str) -> bool {
    match &mut panel.view {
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

/// The keys that open a git project, on its list and its details.
fn project_keys() -> [(&'static str, String); 3] {
    [
        ("<Ctrl r>", "open in VS Code".to_owned()),
        ("<Ctrl e>", "open in nvim, in a new tab".to_owned()),
        ("<Ctrl y>", "open in yazi, in a new tab".to_owned()),
    ]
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
        View::Pick(Picker::Repos) => "type to search repos by name",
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
