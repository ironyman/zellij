mod commands;
mod settings;

use std::collections::BTreeMap;

use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;
use zellij_utils::input::layout::RunPluginOrAlias;

use commands::{Command, CommandKind};
use settings::{Detect, Suggestion, SETTINGS};

type Keybinds = [(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)];

// smallest size the palette is comfortable at
const MIN_COLUMNS: usize = 60;
const MIN_ROWS: usize = 14;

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
    selected: usize,
    scroll_offset: usize,
    // the key pressed while in `View::CaptureKey`, waiting to be confirmed
    captured_key: Option<KeyWithModifier>,
}

impl Default for Panel {
    fn default() -> Self {
        Panel {
            view: View::Palette,
            input: String::new(),
            selected: 0,
            scroll_offset: 0,
            captured_key: None,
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
    help_rows: Vec<HelpRow>,
    keybinds: Vec<(InputMode, Vec<(KeyWithModifier, Vec<Action>)>)>,
    base_mode: InputMode,
    // the panel that currently receives all key presses to capture a new keybinding
    capturing_slot: Option<SlotId>,
    tab_size: Option<(usize, usize)>,
    detected: BTreeMap<Detect, Vec<Suggestion>>,
    current_shell: Option<String>,
    status: Option<Status>,
}

impl Default for State {
    fn default() -> Self {
        let commands = commands::all();
        let command_keys = vec![None; commands.len()];
        State {
            panels: BTreeMap::new(),
            commands,
            command_keys,
            help_rows: vec![],
            keybinds: vec![],
            base_mode: InputMode::Normal,
            capturing_slot: None,
            tab_size: None,
            detected: BTreeMap::new(),
            current_shell: None,
            status: None,
        }
    }
}

register_shared_plugin!(State);

impl ZellijSharedPlugin for State {
    fn load(&mut self, _configuration: BTreeMap<String, String>) {
        subscribe(&[
            EventType::Key,
            EventType::InterceptedKeyPress,
            // delivered right away (and whenever they change) - unlike ModeUpdate, which only
            // arrives once something happens in the session, so the palette would first open
            // without them
            EventType::InitialKeybinds,
            EventType::ModeUpdate,
            EventType::TabUpdate,
            EventType::PaneUpdate,
            EventType::RunCommandResult,
            EventType::ConfigWasWrittenToDisk,
            EventType::FailedToWriteConfigToDisk,
        ]);
        settings::start_detection();
    }
    fn slot_added(&mut self, slot: Slot) {
        // the pane is created only after this returns, so its title is set by `ensure_titles`
        if slot.kind == SlotKind::Pane {
            set_selectable(true);
            self.panels.insert(slot.id, Panel::default());
        }
    }
    fn slot_removed(&mut self, slot_id: SlotId) {
        self.panels.remove(&slot_id);
        if self.capturing_slot == Some(slot_id) {
            self.stop_capturing();
        }
    }
    fn pipe(&mut self, pipe_message: PipeMessage, _context: EventContext) -> RenderResponse {
        if pipe_message.name == commands::OPEN_MESSAGE {
            self.open();
        }
        RenderResponse::Nothing
    }
    fn update(&mut self, event: Event, context: EventContext) -> RenderResponse {
        match event {
            Event::Key(key) => match context.slot_id {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    state.handle_key(slot_id, panel, key)
                }),
                None => RenderResponse::Nothing,
            },
            Event::InterceptedKeyPress(key) => match self.capturing_slot {
                Some(slot_id) => self.with_panel(slot_id, |state, panel| {
                    state.handle_captured_key(slot_id, panel, key)
                }),
                None => RenderResponse::Nothing,
            },
            Event::InitialKeybinds(keybinds) => {
                self.keybinds = keybinds;
                self.update_keybind_descriptions();
                self.render_panels()
            },
            Event::ModeUpdate(mode_info) => {
                // keybinds come with InitialKeybinds instead, since we subscribe to it
                let base_mode = mode_info.base_mode.unwrap_or(InputMode::Normal);
                let base_mode_changed = base_mode != self.base_mode;
                self.base_mode = base_mode;
                if base_mode_changed {
                    self.update_keybind_descriptions();
                }
                self.current_shell = mode_info.shell.map(|s| s.display().to_string());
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
            Event::ConfigWasWrittenToDisk => match self.status.take() {
                Some(Status::Saving(config)) => {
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
                if let Some(tab) = tab_info.first() {
                    self.tab_size = Some((tab.display_area_columns, tab.display_area_rows));
                }
                RenderResponse::Nothing
            },
            Event::PaneUpdate(pane_manifest) => {
                self.ensure_usable_size(&pane_manifest);
                self.ensure_titles(&pane_manifest);
                RenderResponse::Nothing
            },
            _ => RenderResponse::Nothing,
        }
    }
    fn render(&mut self, rows: usize, cols: usize, slot_id: SlotId, _client_id: ClientId) {
        if rows < 4 || cols < 10 {
            return;
        }
        let Some(mut panel) = self.panels.remove(&slot_id) else {
            return;
        };
        self.render_panel(&mut panel, rows, cols);
        self.panels.insert(slot_id, panel);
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
    fn open(&self) {
        if let Some(slot_id) = self.panels.keys().next() {
            let should_float_if_hidden = true;
            let should_be_in_place_if_hidden = false;
            focus_plugin_pane(
                *slot_id,
                should_float_if_hidden,
                should_be_in_place_if_hidden,
            );
            return;
        }
        let plugin = match RunPluginOrAlias::from_url(commands::PALETTE_URL, &None, None, None) {
            Ok(plugin) => plugin,
            Err(e) => {
                eprintln!("Failed to open the command palette: {}", e);
                return;
            },
        };
        let action = Action::NewFloatingPluginPane {
            plugin,
            pane_name: Some(title_of(&View::Palette).to_owned()),
            skip_cache: false,
            cwd: None,
            coordinates: self.palette_coordinates(),
            no_focus: false,
            tab_id: None,
        };
        run_action(action, BTreeMap::new());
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
    fn render_panels(&self) -> RenderResponse {
        if self.panels.is_empty() {
            RenderResponse::Nothing
        } else {
            RenderResponse::Slots(self.panels.keys().copied().collect())
        }
    }
    fn handle_key(&mut self, slot_id: SlotId, panel: &mut Panel, key: KeyWithModifier) -> bool {
        let ctrl = key.has_modifiers(&[KeyModifier::Ctrl]);
        if !matches!(self.status, Some(Status::Saving(_))) {
            self.status = None;
        }
        match key.bare_key {
            // any modifiers: eg. Esc pressed while Alt is still held arrives as Alt Esc
            BareKey::Esc => match panel.view {
                View::Palette | View::Help => close(slot_id),
                _ => set_view(slot_id, panel, View::Palette),
            },
            BareKey::Char('c') if ctrl => close(slot_id),
            BareKey::Enter if key.has_no_modifiers() => self.run_selected(slot_id, panel),
            BareKey::Tab if key.has_no_modifiers() => match panel.view {
                View::Palette => set_view(slot_id, panel, View::Help),
                View::Help => set_view(slot_id, panel, View::Palette),
                _ => {},
            },
            BareKey::Char('k') if ctrl => self.rebind_selected(slot_id, panel),
            BareKey::Up if key.has_no_modifiers() => self.move_selection(panel, -1),
            BareKey::Char('p') if ctrl => self.move_selection(panel, -1),
            BareKey::Down if key.has_no_modifiers() => self.move_selection(panel, 1),
            BareKey::Char('n') if ctrl => self.move_selection(panel, 1),
            BareKey::PageUp if key.has_no_modifiers() => self.move_selection(panel, -10),
            BareKey::PageDown if key.has_no_modifiers() => self.move_selection(panel, 10),
            BareKey::Backspace if key.has_no_modifiers() => {
                panel.input.pop();
                panel.selected = 0;
            },
            BareKey::Char('u') if ctrl => {
                panel.input.clear();
                panel.selected = 0;
            },
            BareKey::Char('w') if ctrl => {
                let trimmed = panel.input.trim_end().len();
                panel.input.truncate(trimmed);
                let word_start = panel.input.rfind(' ').map(|i| i + 1).unwrap_or(0);
                panel.input.truncate(word_start);
                panel.selected = 0;
            },
            BareKey::Char(c)
                if key.has_no_modifiers() || key.has_modifiers(&[KeyModifier::Shift]) =>
            {
                panel.input.push(c);
                panel.selected = 0;
            },
            _ => return false,
        }
        true
    }
    fn move_selection(&self, panel: &mut Panel, delta: isize) {
        let len = match &panel.view {
            View::Palette => self.palette_matches(&panel.input).len(),
            View::Help => self.help_matches(&panel.input).len(),
            View::SettingValue(index) => self.setting_value_matches(*index, &panel.input).len(),
            View::CaptureKey(_) => 0,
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
                        set_view(slot_id, panel, View::Help);
                        return;
                    },
                    CommandKind::EditSetting(setting_index) => {
                        let view = View::SettingValue(*setting_index);
                        set_view(slot_id, panel, view);
                        return;
                    },
                    CommandKind::ChangePaletteHotkey => {
                        let target = RebindTarget {
                            name: "Open command palette".to_owned(),
                            actions: commands::open_palette_actions(),
                        };
                        self.start_capturing(slot_id, panel, target);
                        return;
                    },
                    CommandKind::Actions(actions) => actions.clone(),
                }
            },
            View::Help => {
                let Some(&index) = self.help_matches(&panel.input).get(panel.selected) else {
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
            View::CaptureKey(_) => return,
        };
        // close first so that actions apply to the pane that was focused before we opened
        close(slot_id);
        for action in actions {
            run_action(action, BTreeMap::new());
        }
    }
    /// Ctrl k on a command in the palette: choose a new key for it.
    fn rebind_selected(&mut self, slot_id: SlotId, panel: &mut Panel) {
        if panel.view != View::Palette {
            return;
        }
        let Some(&index) = self.palette_matches(&panel.input).get(panel.selected) else {
            return;
        };
        let command = &self.commands[index];
        let target = match &command.kind {
            CommandKind::Actions(actions) => RebindTarget {
                name: command.name.to_owned(),
                actions: actions.clone(),
            },
            CommandKind::ChangePaletteHotkey => RebindTarget {
                name: "Open command palette".to_owned(),
                actions: commands::open_palette_actions(),
            },
            _ => {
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
    fn save_keybinding(&mut self, target: &RebindTarget, new_key: KeyWithModifier) {
        let (keys_to_unbind, keys_to_bind) =
            plan_rebind(&self.keybinds, self.base_mode, &target.actions, &new_key);
        let write_config_to_disk = true;
        rebind_keys(keys_to_unbind, keys_to_bind, write_config_to_disk);
        self.status = Some(Status::Saving(format!("{} = {}", target.name, new_key)));
    }
    fn save_setting(&mut self, slot_id: SlotId, panel: &mut Panel, index: usize, value: &str) {
        match SETTINGS[index].to_config(value) {
            Ok(config) => {
                // applies to the running session and rewrites the config file (the server keeps
                // a backup of the previous file)
                let save_configuration_file = true;
                reconfigure(config.clone(), save_configuration_file);
                set_view(slot_id, panel, View::Palette);
                self.status = Some(Status::Saving(config));
            },
            Err(e) => self.status = Some(Status::Error(e)),
        }
    }
    /// The values offered for a setting, filtered by what was typed. When the setting takes free
    /// text, what was typed is offered first so that any value can be used.
    fn setting_value_matches(&self, index: usize, input: &str) -> Vec<Suggestion> {
        let setting = &SETTINGS[index];
        let suggestions = setting.suggestions(&self.detected);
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
            .commands
            .iter()
            .map(|command| match &command.kind {
                CommandKind::Actions(actions) => find_key_sequence(keybinds, base_mode, actions),
                CommandKind::ChangePaletteHotkey => {
                    find_key_sequence(keybinds, base_mode, &commands::open_palette_actions())
                },
                CommandKind::ShowKeybindings | CommandKind::EditSetting(_) => None,
            })
            .collect();
        self.help_rows = self.build_help_rows();
    }
    fn build_help_rows(&self) -> Vec<HelpRow> {
        let base_mode = self.base_mode;
        let mut modes: Vec<InputMode> = vec![base_mode];
        modes.extend(MODE_ORDER.iter().copied().filter(|m| *m != base_mode));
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
        if actions_match(&without_mode_reset, &commands::open_palette_actions()) {
            return "Open command palette".to_owned();
        }
        for command in &self.commands {
            if let CommandKind::Actions(command_actions) = &command.kind {
                if actions_match(&without_mode_reset, command_actions) {
                    return command.name.to_owned();
                }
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
        self.commands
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
            .collect()
    }
    fn help_matches(&self, input: &str) -> Vec<usize> {
        let words = query_words(input);
        self.help_rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                let haystack =
                    format!("{:?} {} {}", row.mode, row.keys, row.description).to_lowercase();
                words.iter().all(|w| haystack.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect()
    }
    fn render_panel(&self, panel: &mut Panel, rows: usize, cols: usize) {
        if let View::CaptureKey(target) = &panel.view {
            self.render_capture(panel, target, rows, cols);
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
            View::CaptureKey(_) => {},
        }
        self.render_footer(panel, rows, cols);
    }
    fn render_header(&self, panel: &Panel, cols: usize) {
        if let View::SettingValue(index) = panel.view {
            self.render_setting_header(index, cols);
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
        let current = match setting.key {
            "default_shell" => self.current_shell.as_deref(),
            _ => None,
        };
        let line = match current {
            Some(current) => format!("{} current: {}", title, current),
            None => format!("{} will be saved to your config file", title),
        };
        let text = Text::from(truncate(&line, cols))
            .color_range(2, 0..title.len())
            .dim_range(title.len()..);
        print_text_with_coordinates(text, 0, 0, Some(cols), None);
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
            Some(Status::Error(error)) => {
                Some(Text::from(truncate(&format!("✗ {}", error), cols)).error_color_all())
            },
            None => None,
        };
        let text = match status {
            Some(status) => status,
            None => {
                let line = match panel.view {
                    View::SettingValue(_) => "<↑↓> select  <Enter> save to config  <Esc> back",
                    View::Help => "<↑↓> select  <Enter> run  <Tab> commands  <Esc> close",
                    _ => "<↑↓> select  <Enter> run  <Ctrl k> rebind  <Tab> keys  <Esc> close",
                };
                Text::from(truncate(line, cols))
                    .color_substring(3, "<↑↓>")
                    .color_substring(3, "<Enter>")
                    .color_substring(3, "<Ctrl k>")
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
            return;
        }
        clamp_scroll(panel, matches.len(), height);
        let value_width = matches
            .iter()
            .map(|s| s.value.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols / 2);
        for (row, suggestion) in matches
            .iter()
            .enumerate()
            .skip(panel.scroll_offset)
            .take(height)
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
            print_text_with_coordinates(text, 0, 2 + row - panel.scroll_offset, Some(cols), None);
        }
    }
    fn render_palette(&self, panel: &mut Panel, height: usize, cols: usize) {
        let matches = self.palette_matches(&panel.input);
        if matches.is_empty() {
            render_no_matches(cols);
            return;
        }
        clamp_scroll(panel, matches.len(), height);
        let name_width = self
            .commands
            .iter()
            .map(|c| c.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(cols / 2);
        for (row, &index) in matches
            .iter()
            .enumerate()
            .skip(panel.scroll_offset)
            .take(height)
        {
            let command = &self.commands[index];
            let key = self.command_keys[index].as_deref().unwrap_or("");
            let left = format!(" {:<name_width$}  {}", command.name, command.category);
            let left_len = left.chars().count();
            let key_len = key.chars().count();
            let line = if left_len + key_len + 2 <= cols {
                format!(
                    "{}{}{} ",
                    left,
                    " ".repeat(cols - left_len - key_len - 1),
                    key
                )
            } else {
                truncate(&left, cols)
            };
            let category_start = name_width + 3;
            let mut text = Text::from(line.as_str())
                .dim_range(category_start..category_start + command.category.len());
            if key_len > 0 && line.chars().count() > key_len {
                let key_start = line.chars().count() - key_len - 1;
                text = text.color_range(2, key_start..key_start + key_len);
            }
            if row == panel.selected {
                text = text.selected();
            }
            print_text_with_coordinates(text, 0, 2 + row - panel.scroll_offset, Some(cols), None);
        }
    }
    fn render_help(&self, panel: &mut Panel, height: usize, cols: usize) {
        let matches = self.help_matches(&panel.input);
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
            print_text_with_coordinates(text, 0, 2 + row - panel.scroll_offset, Some(cols), None);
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

fn close(slot_id: SlotId) {
    if let Err(e) = close_slot(slot_id) {
        eprintln!("Failed to close command palette pane {}: {}", slot_id, e);
    }
}

fn set_view(slot_id: SlotId, panel: &mut Panel, view: View) {
    let title_changed = matches!(panel.view, View::Help) != matches!(view, View::Help);
    panel.view = view;
    panel.input.clear();
    panel.selected = 0;
    panel.scroll_offset = 0;
    panel.captured_key = None;
    if title_changed {
        update_title(slot_id, &panel.view);
    }
}

fn title_of(view: &View) -> &'static str {
    match view {
        View::Help => "Keybindings",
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
        _ => "type to search commands",
    };
    let text = if panel.input.is_empty() {
        Text::from(truncate(&format!("{}{}", prompt, placeholder), cols))
            .color_range(3, 0..prompt.len())
            .dim_range(prompt.len()..)
    } else {
        let line = format!("{}{}_", prompt, panel.input);
        let len = line.chars().count();
        Text::from(truncate_start(&line, cols))
            .color_range(3, 0..prompt.len())
            .color_range(0, len.saturating_sub(1)..)
    };
    print_text_with_coordinates(text, 0, 1, Some(cols), None);
}

fn render_no_matches(cols: usize) {
    let text = Text::from(truncate(" No matches", cols)).dim_all();
    print_text_with_coordinates(text, 0, 2, Some(cols), None);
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
    if commands::opens_palette(a) && commands::opens_palette(b) {
        return true;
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
    use super::*;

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
    fn rebind_of_unbound_actions_binds_in_base_mode() {
        let quit = vec![Action::Quit];
        let (unbind, bind) = plan_rebind(&[], InputMode::Normal, &quit, &key("Alt q"));
        assert!(unbind.is_empty());
        assert_eq!(bind, vec![(InputMode::Normal, key("Alt q"), quit)]);
    }
}
