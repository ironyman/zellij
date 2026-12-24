//! The Zellij Remote panel: the bridge's control panel, laid out like the settings screen (its
//! sections on the left, what is in the one picked on the right, the keys at the bottom). It
//! starts, stops and restarts the bridge, shows how it and each paired device are connected and
//! what they forward, disconnects or unpairs a device, and turns the bridge's options on and off.
//!
//! What it shows comes from `zellij --remote <cache folder> status --json` (see `remote`), read
//! again every few seconds while it is open; the options are read from the bridge's file as it
//! renders. It only draws and says what was asked for: the palette runs it (`Action`).

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use zellij_tile::prelude::*;

use crate::remote::{self, RemoteSetting};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Status,
    Devices,
    Forwarding,
    Access,
    Notifications,
}

impl Section {
    const ALL: [Section; 5] = [
        Section::Status,
        Section::Devices,
        Section::Forwarding,
        Section::Access,
        Section::Notifications,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Status => "Bridge",
            Section::Devices => "Devices",
            Section::Forwarding => "Port forwarding",
            Section::Access => "What devices may do",
            Section::Notifications => "Notifications",
        }
    }

    /// The options shown in it, in order.
    fn settings(self) -> &'static [RemoteSetting] {
        match self {
            Section::Status => &[RemoteSetting::Autostart, RemoteSetting::KeepRunning],
            Section::Devices => &[],
            Section::Forwarding => &[
                RemoteSetting::AllowForwarding,
                RemoteSetting::ForwardAnyHost,
            ],
            Section::Access => &[
                RemoteSetting::AllowPaneInput,
                RemoteSetting::AllowTaskChanges,
                RemoteSetting::AllowFiles,
            ],
            Section::Notifications => &[RemoteSetting::NotifySessions, RemoteSetting::PushContent],
        }
    }
}

/// What the panel asks the palette to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Refresh,
    /// Opens the setup (not set up yet) or a pairing, in a pane.
    Setup,
    Pair,
    Disconnect(String),
    Unpair(String),
    Toggle(RemoteSetting),
    Close,
}

/// The buttons and toggles of the section shown.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Do(Action),
    Setting(RemoteSetting),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Menu,
    Content,
}

/// The panel of one palette pane.
#[derive(Debug)]
pub struct BridgePanel {
    menu: SideMenu,
    elements: FocusGroup<Key>,
    focus: Focus,
    /// the device whose Unpair was pressed once (pressed again, it is unpaired)
    unpairing: Option<String>,
}

impl Default for BridgePanel {
    fn default() -> Self {
        let items: Vec<&str> = Section::ALL.iter().map(|s| s.title()).collect();
        BridgePanel {
            menu: SideMenu::new(items),
            elements: FocusGroup::new().wrap(false),
            focus: Focus::Menu,
            unpairing: None,
        }
    }
}

/// What the palette knows of the bridge, shared by the panels.
#[derive(Debug, Default)]
pub struct BridgeInfo {
    /// The last `status --json`.
    pub status: Option<Value>,
    /// Why it could not be read.
    pub error: Option<String>,
    /// What is being done now ("Starting…"), until its result.
    pub busy: Option<String>,
    /// The last thing done, or why it failed.
    pub notice: Option<(String, bool)>,
    /// An option that a running bridge reads only when it starts was changed.
    pub restart_needed: bool,
}

impl BridgeInfo {
    fn set_up(&self) -> Option<bool> {
        self.status.as_ref().map(|s| s["set_up"] == true)
    }
    fn state(&self) -> &str {
        self.status
            .as_ref()
            .and_then(|s| s["bridge"]["state"].as_str())
            .unwrap_or("")
    }
    pub fn running(&self) -> bool {
        self.state() == "running" || self.state() == "not responding"
    }
    fn devices(&self) -> Vec<Value> {
        self.status
            .as_ref()
            .and_then(|s| s["devices"].as_array().cloned())
            .unwrap_or_default()
    }
}

const MENU_WIDTH: usize = 22;
/// The width of a switch ("[on ]")
const TOGGLE_WIDTH: usize = 5;
/// (the longest field label, "This machine", and a space)
const LABEL_WIDTH: usize = 13;

impl BridgePanel {
    fn section(&self) -> Section {
        Section::ALL[self.menu.selected_index().min(Section::ALL.len() - 1)]
    }

    /// The keys, as the settings screen has them: the arrows move (between the sections, or in
    /// the one open), Tab/→ goes into a section and ← back out, Enter or Space does.
    pub fn handle_key(&mut self, key: &KeyWithModifier, info: &BridgeInfo) -> Option<Action> {
        let plain = key.has_no_modifiers();
        if plain && key.bare_key == BareKey::Char('r') {
            return Some(Action::Refresh);
        }
        if plain && key.bare_key == BareKey::Esc {
            if self.focus == Focus::Content {
                self.focus = Focus::Menu;
                self.elements.blur();
                return None;
            }
            return Some(Action::Close);
        }
        match self.focus {
            Focus::Menu => {
                match key.bare_key {
                    BareKey::Tab | BareKey::Right | BareKey::Enter if plain => self.enter(info),
                    _ => {
                        let before = self.menu.selected_index();
                        self.menu.handle_key(key);
                        if self.menu.selected_index() != before {
                            self.unpairing = None;
                        }
                    },
                }
                None
            },
            Focus::Content => {
                match key.bare_key {
                    BareKey::Left if plain => {
                        self.focus = Focus::Menu;
                        self.elements.blur();
                        return None;
                    },
                    BareKey::Up if plain => {
                        self.elements.focus_prev();
                        return None;
                    },
                    BareKey::Down if plain => {
                        self.elements.focus_next();
                        return None;
                    },
                    _ => {},
                }
                match self.elements.handle_key(key) {
                    FocusEvent::Element { key, response } => self.respond(key, response),
                    _ => None,
                }
            },
        }
    }

    pub fn handle_mouse(&mut self, mouse: Mouse, info: &BridgeInfo) -> Option<Action> {
        // (the focus follows the mouse over the buttons and switches)
        if let Mouse::Hover(line, column) = mouse {
            if let Some(key) = self.elements.element_at(line, column).cloned() {
                if self.elements.focus(&key) {
                    self.focus = Focus::Content;
                }
            }
        }
        if let Mouse::LeftClick(line, column) = mouse {
            if let Some(index) = self.menu.item_at(line, column) {
                self.menu.set_selected(index);
                self.unpairing = None;
                self.focus = Focus::Menu;
                self.elements.blur();
                return None;
            }
        }
        match self.elements.handle_mouse(mouse) {
            FocusEvent::Element { key, response } => {
                self.focus = Focus::Content;
                self.respond(key, response)
            },
            FocusEvent::FocusChanged(key) => {
                self.focus = Focus::Content;
                // (a click on a button does it: one click, as a button)
                match key {
                    Key::Do(_) | Key::Setting(_) => {
                        let _ = info;
                        self.respond(key, UiResponse::Activated)
                    },
                }
            },
            FocusEvent::NotHandled => None,
        }
    }

    fn enter(&mut self, _info: &BridgeInfo) {
        self.focus = Focus::Content;
        self.elements.focus_first();
    }

    fn respond(&mut self, key: Key, response: UiResponse) -> Option<Action> {
        if !matches!(
            response,
            UiResponse::Activated | UiResponse::Changed(_) | UiResponse::Submitted(_)
        ) {
            return None;
        }
        match key {
            Key::Setting(setting) => Some(Action::Toggle(setting)),
            Key::Do(Action::Unpair(id)) => {
                if self.unpairing.as_deref() == Some(id.as_str()) {
                    self.unpairing = None;
                    Some(Action::Unpair(id))
                } else {
                    self.unpairing = Some(id);
                    None
                }
            },
            Key::Do(action) => {
                self.unpairing = None;
                Some(action)
            },
        }
    }

    pub fn render(&mut self, info: &BridgeInfo, rows: usize, cols: usize) {
        let focused = self.elements.focused_key().cloned();
        self.elements = FocusGroup::new().wrap(false);
        self.render_header(info, cols);
        let menu_width = MENU_WIDTH.min(cols / 3);
        let body_y = 3;
        let body_height = rows.saturating_sub(body_y + 2);
        if self.focus == Focus::Menu {
            self.menu.set_focused(true);
        } else {
            self.menu.set_focused(false);
        }
        self.menu.render(0, body_y, menu_width, body_height);
        let x = menu_width + 2;
        let width = cols.saturating_sub(x);
        let mut y = body_y;
        let bottom = body_y + body_height;
        match info.set_up() {
            None => {
                let text = match &info.error {
                    Some(error) => format!("Could not ask the bridge: {}", error),
                    None => "Asking the bridge…".to_owned(),
                };
                print_line(Text::from(fit(&text, width)).dim_all(), x, y, width);
            },
            Some(false) => {
                print_line(
                    Text::from(fit(
                        "Zellij Remote is not set up on this computer yet.",
                        width,
                    )),
                    x,
                    y,
                    width,
                );
                y += 2;
                self.button(Action::Setup, "Set up", x, y);
            },
            Some(true) => match self.section() {
                Section::Status => self.render_status(info, x, y, width),
                Section::Devices => self.render_devices(info, x, y, width, bottom),
                Section::Forwarding => self.render_forwarding(info, x, y, width, bottom),
                Section::Access | Section::Notifications => {
                    self.render_settings(info, self.section(), x, y, width)
                },
            },
        }
        // the focus stays on what it was on (the elements are made again each time)
        if self.focus == Focus::Content {
            let kept = focused.map_or(false, |key| self.elements.focus(&key));
            if !kept {
                self.elements.focus_first();
            }
            // (rendered again, to show the focus)
            if let Some(key) = self.elements.focused_key().cloned() {
                if let Some(area) = self.elements.area_of(&key) {
                    if let Some(element) = self.elements.get_mut(&key) {
                        render_element(element, area.x, area.y);
                    }
                }
            }
        }
        self.render_footer(info, rows, cols);
    }

    fn render_header(&self, info: &BridgeInfo, cols: usize) {
        // (the pane's frame already says "Zellij Remote")
        let (state, color) = match (info.set_up(), info.state()) {
            (Some(false), _) => ("not set up", 3),
            (_, "running") => {
                if info
                    .status
                    .as_ref()
                    .map_or(false, |s| s["bridge"]["status"]["connected"] == true)
                {
                    ("● running", 2)
                } else {
                    ("● running, not connected", 3)
                }
            },
            (_, "stopped") => ("○ stopped", 0),
            (_, "not responding") => ("▲ not responding", 3),
            _ => ("", 0),
        };
        let status = info
            .status
            .as_ref()
            .filter(|status| status["set_up"] == true);
        let name = status.and_then(|s| s["name"].as_str()).unwrap_or("");
        let state = format!(" {}", state);
        let line = if name.is_empty() {
            state.clone()
        } else {
            format!("{}  {}", state, name)
        };
        let state_end = state.chars().count().min(cols);
        let text = Text::from(fit(&line, cols))
            .color_range(color, 1.min(state_end)..state_end)
            .color_range(2, (state_end + 2).min(cols)..line.chars().count().min(cols));
        print_line(text, 0, 0, cols);
        let detail = match status.and_then(|s| s["summary"].as_str()) {
            Some(summary) => format!(" {}", summary),
            None => String::new(),
        };
        print_line(Text::from(fit(&detail, cols)).dim_all(), 0, 1, cols);
    }

    fn render_status(&mut self, info: &BridgeInfo, x: usize, mut y: usize, width: usize) {
        let status = info.status.clone().unwrap_or_default();
        let live = &status["bridge"]["status"];
        let state = match info.state() {
            "running" => match live["session"].as_str() {
                Some(session) => format!("running, owned by the session {}", session),
                None => "running".to_owned(),
            },
            "stopped" => "stopped".to_owned(),
            "not responding" => format!(
                "not responding ({})",
                status["bridge"]["why"]
                    .as_str()
                    .unwrap_or("it does not answer")
            ),
            other => other.to_owned(),
        };
        let server = if live["connected"] == true {
            let mut parts = vec!["connected".to_owned()];
            if let Some(ping) = live["ping_ms"].as_u64() {
                parts.push(format!("{} ms", ping));
            }
            if let Some(since) = live["connected_since"].as_u64() {
                parts.push(format!("for {}", ago(since)));
            }
            parts.join(", ")
        } else if info.state() == "running" {
            match live["error"].as_str() {
                Some(error) => format!("not connected: {}", error),
                None => "connecting…".to_owned(),
            }
        } else {
            "-".to_owned()
        };
        let devices = info.devices();
        let connected = devices.iter().filter(|d| !d["connected"].is_null()).count();
        for (label, value) in [
            ("Bridge", state),
            (
                "Server",
                format!("{}  {}", status["server"].as_str().unwrap_or(""), server),
            ),
            (
                "This machine",
                status["name"].as_str().unwrap_or("").to_owned(),
            ),
            (
                "Devices",
                format!("{} paired, {} connected", devices.len(), connected),
            ),
        ] {
            print_field(label, &value, x, y, width);
            y += 1;
        }
        y += 1;
        let running = info.running();
        let mut bx = x;
        for (action, label, enabled) in [
            // (one button: Stop while it runs, else Start)
            if running {
                (Action::Stop, "Stop", true)
            } else {
                (Action::Start, "Start", true)
            },
            (Action::Restart, "Restart", running),
            (Action::Refresh, "Refresh", true),
            (Action::Pair, "Pair a device", true),
        ] {
            // (onto the next line, when the button does not fit on this one)
            let needed = Button::new(label).natural_width();
            if bx > x && bx + needed > x + width {
                bx = x;
                y += 1;
            }
            let used = self.button_with(action, label, bx, y, !enabled || info.busy.is_some());
            bx += used + 1;
        }
        y += 2;
        for setting in Section::Status.settings() {
            y += self.setting(*setting, x, y, width);
        }
    }

    fn render_devices(
        &mut self,
        info: &BridgeInfo,
        x: usize,
        mut y: usize,
        width: usize,
        bottom: usize,
    ) {
        let devices = info.devices();
        if devices.is_empty() {
            print_line(
                Text::from(fit("No device is paired yet.", width)).dim_all(),
                x,
                y,
                width,
            );
            y += 2;
        }
        for device in devices {
            if y + 3 > bottom {
                break;
            }
            let id = device["id"].as_str().unwrap_or("").to_owned();
            let name = device["name"].as_str().unwrap_or("?");
            let platform = device["platform"].as_str().unwrap_or("");
            let connected = &device["connected"];
            let (mark, color, how) = if connected.is_null() {
                ("○", 0, "not connected".to_owned())
            } else {
                let path = if connected["path"] == "direct" {
                    "directly (peer to peer)"
                } else {
                    "relayed through the server"
                };
                let since = connected["since"]
                    .as_u64()
                    .map(|s| format!(", for {}", ago(s)))
                    .unwrap_or_default();
                ("●", 2, format!("connected {}{}", path, since))
            };
            let line = format!("{} {} ({})  {}", mark, name, platform, how);
            let name_end = 2 + name.chars().count();
            let text = Text::from(fit(&line, width))
                .color_range(color, 0..1)
                .color_range(0, 2..name_end.min(width))
                .dim_range((name_end + 1).min(width)..);
            print_line(text, x, y, width);
            y += 1;
            let forwards = connected["forwards"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if !forwards.is_empty() {
                let list: Vec<String> = forwards.iter().map(forward_text).collect();
                let line = format!("  forwards {}", list.join(", "));
                print_line(Text::from(fit(&line, width)).dim_all(), x, y, width);
                y += 1;
            }
            let mut bx = x + 2;
            if !connected.is_null() {
                bx += self.button(Action::Disconnect(id.clone()), "Disconnect", bx, y) + 1;
            }
            let label = if self.unpairing.as_deref() == Some(id.as_str()) {
                "Unpair: press again to confirm"
            } else {
                "Unpair"
            };
            self.button(Action::Unpair(id.clone()), label, bx, y);
            y += 2;
        }
        if y < bottom {
            self.button(Action::Pair, "Pair a device", x, y);
        }
    }

    fn render_forwarding(
        &mut self,
        info: &BridgeInfo,
        x: usize,
        mut y: usize,
        width: usize,
        bottom: usize,
    ) {
        for setting in Section::Forwarding.settings() {
            y += self.setting(*setting, x, y, width);
        }
        y += 1;
        print_line(
            Text::from(fit("Forwarded now", width)).color_all(2),
            x,
            y,
            width,
        );
        y += 1;
        let mut any = false;
        for device in info.devices() {
            let forwards = device["connected"]["forwards"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for forward in forwards {
                if y >= bottom.saturating_sub(3) {
                    break;
                }
                any = true;
                let line = format!(
                    "{} → {}",
                    device["name"].as_str().unwrap_or("?"),
                    forward_text(&forward)
                );
                print_line(
                    Text::from(fit(&line, width)),
                    x + 2,
                    y,
                    width.saturating_sub(2),
                );
                y += 1;
            }
        }
        if !any {
            print_line(Text::from(fit("nothing", width)).dim_all(), x + 2, y, width);
            y += 1;
        }
        y += 1;
        let note = "Which ports a phone forwards is set in its app (Settings, Forwarded ports): \
                    each opens there on localhost, and goes to this computer.";
        for line in wrap(note, width) {
            if y >= bottom {
                break;
            }
            print_line(Text::from(line).dim_all(), x, y, width);
            y += 1;
        }
        self.restart_note(info, x, y + 1, width);
    }

    fn render_settings(
        &mut self,
        info: &BridgeInfo,
        section: Section,
        x: usize,
        mut y: usize,
        width: usize,
    ) {
        for setting in section.settings() {
            y += self.setting(*setting, x, y, width);
        }
        self.restart_note(info, x, y + 1, width);
    }

    /// Says that a change waits for a restart, with the button that does it.
    fn restart_note(&mut self, info: &BridgeInfo, x: usize, y: usize, width: usize) {
        if !(info.restart_needed && info.running()) {
            return;
        }
        let note = "The running bridge sees this once restarted.";
        print_line(Text::from(fit(note, width)).color_all(3), x, y, width);
        self.button(Action::Restart, "Restart now", x, y + 1);
    }

    /// An option: a toggle (or, with more values than on and off, a button going through them).
    /// Renders a setting at `y`, onto more lines when its label doesn't fit on one (the start of
    /// the label above the control). Returns the lines it took.
    fn setting(&mut self, setting: RemoteSetting, x: usize, y: usize, width: usize) -> usize {
        let label = setting.name().trim_start_matches("Zellij Remote: ");
        let value = remote::setting(setting).unwrap_or_default();
        if setting == RemoteSetting::PushContent {
            // The button adds "[ " and " ]" around its label.
            let button_width = width.saturating_sub(4);
            let text = format!("{}: {} ▸", label, value);
            let (above, text) = if text.chars().count() <= button_width {
                (vec![], text)
            } else {
                (wrap(&format!("{}:", label), width), format!("{} ▸", value))
            };
            print_label_lines(&above, x, y, width);
            let mut button = Button::new(fit(&text, button_width)).left_aligned();
            button.render(x, y + above.len());
            self.elements.add(Key::Setting(setting), button);
            return above.len() + 1;
        }
        // (every switch at the right edge of the column, the label padded up to it)
        let label_width = width.saturating_sub(TOGGLE_WIDTH);
        let mut lines = wrap(label, label_width.saturating_sub(1));
        let last = lines.pop().unwrap_or_default();
        print_label_lines(&lines, x, y, width);
        let mut toggle = Toggle::new(fit(&last, label_width.saturating_sub(1)), value == "on")
            .label_width(label_width);
        toggle.render(x, y + lines.len());
        self.elements.add(Key::Setting(setting), toggle);
        lines.len() + 1
    }

    fn button(&mut self, action: Action, label: &str, x: usize, y: usize) -> usize {
        self.button_with(action, label, x, y, false)
    }

    fn button_with(
        &mut self,
        action: Action,
        label: &str,
        x: usize,
        y: usize,
        disabled: bool,
    ) -> usize {
        let mut button = Button::new(label);
        if disabled {
            button = button.disabled();
        }
        let width = button.natural_width();
        button.render(x, y);
        self.elements.add(Key::Do(action), button);
        width
    }

    fn render_footer(&self, info: &BridgeInfo, rows: usize, cols: usize) {
        let notice_y = rows.saturating_sub(2);
        if let Some(busy) = &info.busy {
            print_line(Text::from(fit(busy, cols)).color_all(3), 0, notice_y, cols);
        } else if let Some((notice, failed)) = &info.notice {
            let text = Text::from(fit(notice, cols));
            let text = if *failed {
                text.error_color_all()
            } else {
                text.color_all(2)
            };
            print_line(text, 0, notice_y, cols);
        } else if let Some(id) = &self.unpairing {
            let line = format!(
                "Unpair {}? It would have to pair again to connect. Press Unpair again to do it.",
                info.devices()
                    .iter()
                    .find(|d| d["id"] == id.as_str())
                    .and_then(|d| d["name"].as_str())
                    .unwrap_or(id)
            );
            print_line(Text::from(fit(&line, cols)).color_all(3), 0, notice_y, cols);
        }
        let hints: &[(&str, &str)] = match self.focus {
            Focus::Menu => &[
                ("<↓↑>", "section"),
                ("<Tab/→>", "open"),
                ("<r>", "refresh"),
                ("<Esc>", "close"),
            ],
            Focus::Content => &[
                ("<↓↑>", "move"),
                ("<Enter/Space>", "do"),
                ("<←>", "sections"),
                ("<r>", "refresh"),
                ("<Esc>", "back"),
            ],
        };
        let mut line = String::from(" Help: ");
        let mut keys = vec![];
        for (key, action) in hints {
            let start = line.chars().count();
            line.push_str(key);
            keys.push(start..line.chars().count());
            line.push(' ');
            line.push_str(action);
            line.push_str("  ");
        }
        let mut text = Text::from(fit(&line, cols)).dim_all();
        for range in keys {
            if range.end <= cols {
                text = text.color_range(3, range);
            }
        }
        print_line(text, 0, rows.saturating_sub(1), cols);
    }
}

fn render_element(element: &mut Element, x: usize, y: usize) {
    match element {
        Element::Button(button) => button.render(x, y),
        Element::Toggle(toggle) => toggle.render(x, y),
        _ => {},
    }
}

fn print_line(text: Text, x: usize, y: usize, width: usize) {
    print_text_with_coordinates(text, x, y, Some(width), None);
}

/// The lines of a setting's label above its control.
fn print_label_lines(lines: &[String], x: usize, y: usize, width: usize) {
    for (i, line) in lines.iter().enumerate() {
        print_line(Text::from(fit(line, width)), x, y + i, width);
    }
}

fn print_field(label: &str, value: &str, x: usize, y: usize, width: usize) {
    let line = format!("{:<w$}{}", label, value, w = LABEL_WIDTH);
    let text = Text::from(fit(&line, width)).dim_range(0..LABEL_WIDTH.min(width));
    print_line(text, x, y, width);
}

/// `localhost:3000 (2 connections)`.
fn forward_text(forward: &Value) -> String {
    let connections = forward["connections"].as_u64().unwrap_or(0);
    format!(
        "{} ({} connection{})",
        forward["target"].as_str().unwrap_or("?"),
        connections,
        if connections == 1 { "" } else { "s" }
    )
}

/// How long since a time (unix seconds): "3h 2m", "4m", "6s".
fn ago(since: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(since);
    duration(now.saturating_sub(since))
}

fn duration(seconds: u64) -> String {
    match seconds {
        s if s >= 86400 => format!("{}d {}h", s / 86400, s % 86400 / 3600),
        s if s >= 3600 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{}s", s),
    }
}

/// Cut to `width` characters, with an ellipsis.
fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut cut: String = text.chars().take(width - 1).collect();
    cut.push('…');
    cut
}

/// Words into lines of `width`.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_are_short() {
        assert_eq!(duration(5), "5s");
        assert_eq!(duration(125), "2m");
        assert_eq!(duration(3 * 3600 + 120), "3h 2m");
        assert_eq!(duration(2 * 86400 + 3600), "2d 1h");
    }

    #[test]
    fn text_is_cut_and_wrapped_to_the_width() {
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abc", 4), "abc");
        assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
    }

    #[test]
    fn forwards_say_where_and_how_many() {
        let forward = serde_json::json!({"target": "localhost:3000", "connections": 1});
        assert_eq!(forward_text(&forward), "localhost:3000 (1 connection)");
    }

    #[test]
    fn unpair_asks_to_be_pressed_twice() {
        let mut panel = BridgePanel::default();
        let unpair = Key::Do(Action::Unpair("d1".to_owned()));
        assert_eq!(panel.respond(unpair.clone(), UiResponse::Activated), None);
        assert_eq!(
            panel.respond(unpair, UiResponse::Activated),
            Some(Action::Unpair("d1".to_owned()))
        );
        // another button in between starts over
        let unpair = Key::Do(Action::Unpair("d1".to_owned()));
        panel.respond(unpair.clone(), UiResponse::Activated);
        panel.respond(Key::Do(Action::Refresh), UiResponse::Activated);
        assert_eq!(panel.respond(unpair, UiResponse::Activated), None);
    }

    #[test]
    fn the_state_comes_from_the_status() {
        let mut info = BridgeInfo::default();
        assert_eq!(info.set_up(), None);
        info.status = Some(serde_json::json!({"set_up": false}));
        assert_eq!(info.set_up(), Some(false));
        assert!(!info.running());
        info.status = Some(serde_json::json!({
            "set_up": true,
            "bridge": {"state": "running", "status": {"connected": true}},
            "devices": [{"id": "d1", "name": "Phone", "connected": null}],
        }));
        assert!(info.running());
        assert_eq!(info.devices().len(), 1);
    }
}
