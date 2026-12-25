//! What Zellij does when an AI agent in a pane changes status: it starts working, needs you, is
//! done, fails, is interrupted or exits. Each of these (a `Trigger`) has its `Actions`: a desktop
//! notification, a sound, the tab blinking, a notice in Zellij, going to the pane, a command...
//!
//! The rules are kept in `agent_notifications.kdl` in the config folder, for every agent and for
//! each kind of agent (eg. every Claude), and the server can also hold rules for one pane (until
//! it closes). A trigger takes its actions from the most specific rules that have it: the pane's,
//! then its kind of agent's, then every agent's, then the built in ones (`builtin_rules`).
//!
//! ```kdl
//! when_focused false   // act also when the pane is in view and focused (sounds, blinks...)
//! min_turn_secs 0      // "done" only for turns that took at least this long
//! volume 70            // of the sounds, 0 to 100
//! all {
//!     needs_you "desktop" "blink_tab" sound="knock"
//!     done "desktop" "blink_tab" sound="ding"
//! }
//! agent "claude" {
//!     done "notice" sound="chime"
//!     failed "desktop" command="notify-send failed"
//! }
//! ```
//!
//! A trigger written with no actions (`done`) does nothing: it hides the broader rules' actions.

use kdl::{KdlDocument, KdlEntry, KdlNode, KdlValue};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FILE_NAME: &str = "agent_notifications.kdl";
pub const DEFAULT_VOLUME: u8 = 70;

/// A change of an agent's status that can be acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Trigger {
    /// It started working (on a prompt)
    Started,
    /// It waits for you: a permission, a question, a sign in
    NeedsYou,
    /// It finished its turn
    Done,
    /// Its turn ended on an error
    Failed,
    /// Its turn stopped before it finished (eg. Esc)
    Interrupted,
    /// It exited
    Exited,
}

impl Trigger {
    pub const ALL: [Trigger; 6] = [
        Trigger::Started,
        Trigger::NeedsYou,
        Trigger::Done,
        Trigger::Failed,
        Trigger::Interrupted,
        Trigger::Exited,
    ];
    pub fn as_str(&self) -> &'static str {
        match self {
            Trigger::Started => "started",
            Trigger::NeedsYou => "needs_you",
            Trigger::Done => "done",
            Trigger::Failed => "failed",
            Trigger::Interrupted => "interrupted",
            Trigger::Exited => "exited",
        }
    }
    pub fn from_str(name: &str) -> Option<Trigger> {
        Trigger::ALL.into_iter().find(|t| t.as_str() == name)
    }
    pub fn label(&self) -> &'static str {
        match self {
            Trigger::Started => "Starts working",
            Trigger::NeedsYou => "Needs you",
            Trigger::Done => "Done",
            Trigger::Failed => "Failed",
            Trigger::Interrupted => "Interrupted",
            Trigger::Exited => "Exits",
        }
    }
    /// How a notification says it, after the agent's name (eg. "Claude needs you").
    pub fn verb(&self) -> &'static str {
        match self {
            Trigger::Started => "started working",
            Trigger::NeedsYou => "needs you",
            Trigger::Done => "is done",
            Trigger::Failed => "failed",
            Trigger::Interrupted => "was interrupted",
            Trigger::Exited => "exited",
        }
    }
    /// The status the desktop notifications know it by, for those that are about one.
    pub fn attention_status(&self) -> Option<crate::attention::AttentionStatus> {
        use crate::attention::AttentionStatus;
        match self {
            Trigger::NeedsYou => Some(AttentionStatus::NeedsYou),
            Trigger::Done => Some(AttentionStatus::Done),
            Trigger::Failed => Some(AttentionStatus::Failed),
            _ => None,
        }
    }
}

/// The sounds Zellij makes itself (see `synthesize`): no sound files to ship or find.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Sound {
    Ding,
    Chime,
    Pop,
    Knock,
    Bell,
    Success,
    Error,
    Alert,
    Tick,
    Soft,
}

impl Sound {
    pub const ALL: [Sound; 10] = [
        Sound::Ding,
        Sound::Chime,
        Sound::Pop,
        Sound::Knock,
        Sound::Bell,
        Sound::Success,
        Sound::Error,
        Sound::Alert,
        Sound::Tick,
        Sound::Soft,
    ];
    pub fn as_str(&self) -> &'static str {
        match self {
            Sound::Ding => "ding",
            Sound::Chime => "chime",
            Sound::Pop => "pop",
            Sound::Knock => "knock",
            Sound::Bell => "bell",
            Sound::Success => "success",
            Sound::Error => "error",
            Sound::Alert => "alert",
            Sound::Tick => "tick",
            Sound::Soft => "soft",
        }
    }
    pub fn from_str(name: &str) -> Option<Sound> {
        Sound::ALL
            .into_iter()
            .find(|s| s.as_str().eq_ignore_ascii_case(name.trim()))
    }
    /// The next one (`forward`) or the one before, None being "no sound" before the first.
    pub fn cycle(current: Option<Sound>, forward: bool) -> Option<Sound> {
        let mut options: Vec<Option<Sound>> = vec![None];
        options.extend(Sound::ALL.into_iter().map(Some));
        let index = options.iter().position(|s| *s == current).unwrap_or(0);
        let len = options.len();
        let next = if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        };
        options[next]
    }
}

/// What to do on a trigger.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Actions {
    /// A desktop (OS) notification, shown by the Zellij app or by a client in a terminal
    pub desktop: bool,
    pub sound: Option<Sound>,
    /// The tab blinks until someone looks at it
    pub blink_tab: bool,
    /// The tab flashes once, as for a bell
    pub flash_tab: bool,
    /// The pane's frame flashes once
    pub flash_pane: bool,
    /// A bell (BEL) to the terminal Zellij runs in
    pub bell: bool,
    /// A notification through the terminal Zellij runs in (OSC 9): it works over SSH
    pub terminal: bool,
    /// A notice in the corner of Zellij
    pub notice: bool,
    /// Go to the pane
    pub focus: bool,
    /// Say it aloud
    pub speak: bool,
    /// A command to run, with the agent's details in its environment (see `command_env`)
    pub command: Option<String>,
}

/// The actions' names as the rules file writes them, in the order they are shown.
pub const FLAG_NAMES: [&str; 9] = [
    "desktop",
    "blink_tab",
    "flash_tab",
    "flash_pane",
    "bell",
    "terminal",
    "notice",
    "focus",
    "speak",
];

impl Actions {
    pub fn flag(&self, name: &str) -> bool {
        match name {
            "desktop" => self.desktop,
            "blink_tab" => self.blink_tab,
            "flash_tab" => self.flash_tab,
            "flash_pane" => self.flash_pane,
            "bell" => self.bell,
            "terminal" => self.terminal,
            "notice" => self.notice,
            "focus" => self.focus,
            "speak" => self.speak,
            _ => false,
        }
    }
    pub fn set_flag(&mut self, name: &str, on: bool) {
        match name {
            "desktop" => self.desktop = on,
            "blink_tab" => self.blink_tab = on,
            "flash_tab" => self.flash_tab = on,
            "flash_pane" => self.flash_pane = on,
            "bell" => self.bell = on,
            "terminal" => self.terminal = on,
            "notice" => self.notice = on,
            "focus" => self.focus = on,
            "speak" => self.speak = on,
            _ => {},
        }
    }
    pub fn is_empty(&self) -> bool {
        self == &Actions::default()
    }
    /// Whether any of them shows or sounds something to someone at the screen (all but the
    /// command and the desktop notification, which has rules of its own about that).
    pub fn has_presence_actions(&self) -> bool {
        let mut without = self.clone();
        without.command = None;
        without.desktop = false;
        !without.is_empty()
    }
    /// What they are, short: "desktop, ding, blink tab".
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = vec![];
        for name in FLAG_NAMES {
            if self.flag(name) {
                parts.push(flag_label(name).to_lowercase());
            }
            if name == "desktop" {
                if let Some(sound) = self.sound {
                    parts.push(sound.as_str().to_owned());
                }
            }
        }
        if self.command.is_some() {
            parts.push("command".to_owned());
        }
        if parts.is_empty() {
            "nothing".to_owned()
        } else {
            parts.join(", ")
        }
    }
    fn from_node(node: &KdlNode) -> Result<Actions, String> {
        let mut actions = Actions::default();
        for entry in node.entries() {
            match entry.name().map(|n| n.value()) {
                None => {
                    let name = entry.value().as_string().ok_or_else(|| {
                        format!("{}: actions are names in quotes", node_name(node))
                    })?;
                    if !FLAG_NAMES.contains(&name) {
                        return Err(format!(
                            "{}: unknown action \"{}\" (one of {}, sound=, command=)",
                            node_name(node),
                            name,
                            FLAG_NAMES.join(", ")
                        ));
                    }
                    actions.set_flag(name, true);
                },
                Some("sound") => {
                    let value = entry.value().as_string().unwrap_or_default();
                    if value.is_empty() || value == "none" {
                        actions.sound = None;
                    } else {
                        actions.sound = Some(Sound::from_str(value).ok_or_else(|| {
                            format!(
                                "{}: unknown sound \"{}\" (one of {})",
                                node_name(node),
                                value,
                                Sound::ALL.map(|s| s.as_str()).join(", ")
                            )
                        })?);
                    }
                },
                Some("command") => {
                    let value = entry.value().as_string().unwrap_or_default().trim();
                    actions.command = (!value.is_empty()).then(|| value.to_owned());
                },
                Some(other) => {
                    return Err(format!(
                        "{}: unknown property \"{}\"",
                        node_name(node),
                        other
                    ));
                },
            }
        }
        Ok(actions)
    }
    fn to_node(&self, trigger: Trigger) -> KdlNode {
        let mut node = KdlNode::new(trigger.as_str());
        for name in FLAG_NAMES {
            if self.flag(name) {
                node.push(KdlValue::String(name.to_owned()));
            }
        }
        if let Some(sound) = self.sound {
            node.push(KdlEntry::new_prop(
                "sound",
                KdlValue::String(sound.as_str().to_owned()),
            ));
        }
        if let Some(command) = &self.command {
            node.push(KdlEntry::new_prop(
                "command",
                KdlValue::String(command.clone()),
            ));
        }
        node
    }
}

pub fn flag_label(name: &str) -> &'static str {
    match name {
        "desktop" => "Desktop",
        "blink_tab" => "Blink tab",
        "flash_tab" => "Flash tab",
        "flash_pane" => "Flash pane",
        "bell" => "Bell",
        "terminal" => "Terminal",
        "notice" => "Notice",
        "focus" => "Go to it",
        "speak" => "Speak",
        _ => "",
    }
}

/// What each action does, for the page's help line.
pub fn flag_help(name: &str) -> &'static str {
    match name {
        "desktop" => "a desktop notification; clicking it brings up Zellij, at the pane",
        "blink_tab" => "the tab blinks until you look at it",
        "flash_tab" => "the tab flashes once, as for a bell",
        "flash_pane" => "the pane's frame flashes once",
        "bell" => "a bell to the terminal Zellij runs in",
        "terminal" => "a notification through the terminal Zellij runs in (OSC 9, works over SSH)",
        "notice" => "a notice in the corner of Zellij, naming the pane and its tab",
        "focus" => "go to the pane (in the client used last)",
        "speak" => "say it aloud: \"Claude is done\"",
        _ => "",
    }
}

fn node_name(node: &KdlNode) -> &str {
    node.name().value()
}

/// The actions of some triggers: those it doesn't have come from broader rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Rules {
    pub triggers: BTreeMap<Trigger, Actions>,
}

impl Rules {
    pub fn get(&self, trigger: Trigger) -> Option<&Actions> {
        self.triggers.get(&trigger)
    }
    pub fn is_empty(&self) -> bool {
        self.triggers.is_empty()
    }
    /// Reads the children of a rules block (`done "desktop" sound="ding"`...).
    pub fn from_document(document: &KdlDocument) -> Result<Rules, String> {
        let mut rules = Rules::default();
        for node in document.nodes() {
            let trigger = Trigger::from_str(node_name(node)).ok_or_else(|| {
                format!(
                    "unknown trigger \"{}\" (one of {})",
                    node_name(node),
                    Trigger::ALL.map(|t| t.as_str()).join(", ")
                )
            })?;
            rules.triggers.insert(trigger, Actions::from_node(node)?);
        }
        Ok(rules)
    }
    pub fn from_text(text: &str) -> Result<Rules, String> {
        if text.trim().is_empty() {
            return Ok(Rules::default());
        }
        let document: KdlDocument = text.parse().map_err(|e| format!("{}", e))?;
        Rules::from_document(&document)
    }
    pub fn to_document(&self) -> KdlDocument {
        let mut document = KdlDocument::new();
        for (trigger, actions) in &self.triggers {
            document.nodes_mut().push(actions.to_node(*trigger));
        }
        document
    }
    pub fn to_text(&self) -> String {
        let mut document = self.to_document();
        document.fmt();
        document.to_string()
    }
}

/// Where a trigger's actions came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Zellij's own (`builtin_rules`)
    Builtin,
    /// Every agent's
    All,
    /// Its kind of agent's (eg. every Claude)
    Agent,
    /// This pane's
    Pane,
}

impl Scope {
    pub fn label(&self, agent: &str) -> String {
        match self {
            Scope::Builtin => "Zellij's default".to_owned(),
            Scope::All => "every agent".to_owned(),
            Scope::Agent => format!("every {}", agent_label(agent)),
            Scope::Pane => "this pane".to_owned(),
        }
    }
}

/// An agent's name as people know it ("claude" is Claude).
pub fn agent_label(agent: &str) -> String {
    match crate::ai_agents::AiAgent::from_name(agent) {
        Some(known) => known.label().to_owned(),
        None => {
            let mut chars = agent.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => "agent".to_owned(),
            }
        },
    }
}

/// What Zellij does when nothing says otherwise: what it did before there were rules (a desktop
/// notification when an agent needs you, is done or failed, and its tab blinking when it is done
/// or failed). The desktop notifications then follow `attention.desktop_notifications`.
pub fn builtin_rules() -> Rules {
    let mut rules = Rules::default();
    rules.triggers.insert(
        Trigger::NeedsYou,
        Actions {
            desktop: true,
            ..Default::default()
        },
    );
    for trigger in [Trigger::Done, Trigger::Failed] {
        rules.triggers.insert(
            trigger,
            Actions {
                desktop: true,
                blink_tab: true,
                ..Default::default()
            },
        );
    }
    rules
}

/// The rules file: every agent's rules, each kind of agent's, and how they apply.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct NotifySettings {
    /// Act also when the pane is in view and focused
    pub when_focused: bool,
    /// "done" only for turns that took at least this long
    pub min_turn_secs: u64,
    /// The sounds' volume, 0 to 100 (None: `DEFAULT_VOLUME`)
    pub volume: Option<u8>,
    pub all: Rules,
    /// By the agent's name (`AiAgent::name`, eg. "claude")
    pub agents: BTreeMap<String, Rules>,
}

impl NotifySettings {
    pub fn volume(&self) -> u8 {
        self.volume.unwrap_or(DEFAULT_VOLUME).min(100)
    }
    pub fn from_text(text: &str) -> Result<NotifySettings, String> {
        let document: KdlDocument = text.parse().map_err(|e| format!("{}", e))?;
        let mut settings = NotifySettings::default();
        for node in document.nodes() {
            let first = node
                .entries()
                .iter()
                .find(|e| e.name().is_none())
                .map(|e| e.value());
            match node_name(node) {
                "when_focused" => {
                    settings.when_focused = first
                        .and_then(|v| v.as_bool())
                        .ok_or("when_focused must be true or false")?;
                },
                "min_turn_secs" => {
                    settings.min_turn_secs = first
                        .and_then(|v| v.as_i64())
                        .filter(|v| *v >= 0)
                        .ok_or("min_turn_secs must be a whole number of seconds")?
                        as u64;
                },
                "volume" => {
                    settings.volume = Some(
                        first
                            .and_then(|v| v.as_i64())
                            .filter(|v| (0..=100).contains(v))
                            .ok_or("volume must be a number from 0 to 100")?
                            as u8,
                    );
                },
                "all" => {
                    settings.all = match node.children() {
                        Some(children) => Rules::from_document(children)?,
                        None => Rules::default(),
                    };
                },
                "agent" => {
                    let agent = first
                        .and_then(|v| v.as_string())
                        .map(|a| a.trim().to_lowercase())
                        .filter(|a| !a.is_empty())
                        .ok_or("agent takes the agent's name, eg. agent \"claude\" { ... }")?;
                    let rules = match node.children() {
                        Some(children) => Rules::from_document(children)?,
                        None => Rules::default(),
                    };
                    settings.agents.insert(agent, rules);
                },
                other => return Err(format!("unknown setting \"{}\"", other)),
            }
        }
        Ok(settings)
    }
    pub fn to_text(&self) -> String {
        let mut document = KdlDocument::new();
        let setting = |name: &str, value: KdlValue| {
            let mut node = KdlNode::new(name);
            node.push(value);
            node
        };
        let mut nodes = vec![];
        if self.when_focused {
            nodes.push(setting("when_focused", KdlValue::Bool(true)));
        }
        if self.min_turn_secs > 0 {
            nodes.push(setting(
                "min_turn_secs",
                KdlValue::Base10(self.min_turn_secs as i64),
            ));
        }
        if let Some(volume) = self.volume {
            nodes.push(setting("volume", KdlValue::Base10(volume as i64)));
        }
        if !self.all.is_empty() {
            let mut node = KdlNode::new("all");
            node.set_children(self.all.to_document());
            nodes.push(node);
        }
        for (agent, rules) in &self.agents {
            if rules.is_empty() {
                continue;
            }
            let mut node = KdlNode::new("agent");
            node.push(KdlValue::String(agent.clone()));
            node.set_children(rules.to_document());
            nodes.push(node);
        }
        document.nodes_mut().extend(nodes);
        document.fmt();
        document.to_string()
    }
    /// The rules of `scope` (Pane and Builtin: none here).
    pub fn rules(&self, scope: Scope, agent: &str) -> Option<&Rules> {
        match scope {
            Scope::All => Some(&self.all),
            Scope::Agent => self.agents.get(agent),
            Scope::Pane | Scope::Builtin => None,
        }
    }
    /// Replaces the rules of `scope` (All or Agent).
    pub fn set_rules(&mut self, scope: Scope, agent: &str, rules: Rules) {
        match scope {
            Scope::All => self.all = rules,
            Scope::Agent => {
                if rules.is_empty() {
                    self.agents.remove(agent);
                } else {
                    self.agents.insert(agent.to_owned(), rules);
                }
            },
            Scope::Pane | Scope::Builtin => {},
        }
    }
    /// What to do on `trigger` for an `agent` (eg. "claude") with the rules of its pane, and
    /// whose rules say so.
    pub fn resolve(&self, agent: &str, pane: Option<&Rules>, trigger: Trigger) -> (Actions, Scope) {
        if let Some(actions) = pane.and_then(|rules| rules.get(trigger)) {
            return (actions.clone(), Scope::Pane);
        }
        if let Some(actions) = self.agents.get(agent).and_then(|rules| rules.get(trigger)) {
            return (actions.clone(), Scope::Agent);
        }
        if let Some(actions) = self.all.get(trigger) {
            return (actions.clone(), Scope::All);
        }
        (
            builtin_rules().get(trigger).cloned().unwrap_or_default(),
            Scope::Builtin,
        )
    }
}

/// What a plugin is told about a pane's agent (in `PaneInfo::agent_notifications`): the rules of
/// each scope that applies to it, so it can show them and where each comes from. A KDL document:
/// ```kdl
/// agent "claude"
/// pane { done "notice" }
/// kind { done "desktop" }
/// all { needs_you "desktop" }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaneNotifications {
    pub agent: String,
    pub pane: Rules,
    pub kind: Rules,
    pub all: Rules,
}

impl PaneNotifications {
    pub fn new(settings: &NotifySettings, agent: &str, pane: Option<&Rules>) -> Self {
        PaneNotifications {
            agent: agent.to_owned(),
            pane: pane.cloned().unwrap_or_default(),
            kind: settings.agents.get(agent).cloned().unwrap_or_default(),
            all: settings.all.clone(),
        }
    }
    pub fn rules(&self, scope: Scope) -> Option<&Rules> {
        match scope {
            Scope::Pane => Some(&self.pane),
            Scope::Agent => Some(&self.kind),
            Scope::All => Some(&self.all),
            Scope::Builtin => None,
        }
    }
    pub fn rules_mut(&mut self, scope: Scope) -> Option<&mut Rules> {
        match scope {
            Scope::Pane => Some(&mut self.pane),
            Scope::Agent => Some(&mut self.kind),
            Scope::All => Some(&mut self.all),
            Scope::Builtin => None,
        }
    }
    /// What `trigger` does with the rules of `scope` and the broader ones, and where it comes
    /// from.
    pub fn resolve_from(&self, scope: Scope, trigger: Trigger) -> (Actions, Scope) {
        for candidate in [Scope::Pane, Scope::Agent, Scope::All] {
            if candidate > scope {
                continue;
            }
            if let Some(actions) = self.rules(candidate).and_then(|r| r.get(trigger)) {
                return (actions.clone(), candidate);
            }
        }
        (
            builtin_rules().get(trigger).cloned().unwrap_or_default(),
            Scope::Builtin,
        )
    }
    pub fn to_text(&self) -> String {
        let mut document = KdlDocument::new();
        let mut agent = KdlNode::new("agent");
        agent.push(KdlValue::String(self.agent.clone()));
        document.nodes_mut().push(agent);
        for (name, rules) in [
            ("pane", &self.pane),
            ("kind", &self.kind),
            ("all", &self.all),
        ] {
            let mut node = KdlNode::new(name);
            node.set_children(rules.to_document());
            document.nodes_mut().push(node);
        }
        document.to_string()
    }
    pub fn from_text(text: &str) -> Option<Self> {
        let document: KdlDocument = text.parse().ok()?;
        let mut notifications = PaneNotifications::default();
        for node in document.nodes() {
            let rules = || {
                node.children()
                    .and_then(|children| Rules::from_document(children).ok())
                    .unwrap_or_default()
            };
            match node_name(node) {
                "agent" => {
                    notifications.agent = node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                        .unwrap_or_default()
                        .to_owned()
                },
                "pane" => notifications.pane = rules(),
                "kind" => notifications.kind = rules(),
                "all" => notifications.all = rules(),
                _ => {},
            }
        }
        Some(notifications)
    }
}

/// What the AI agent in a pane did, if its status (the root record of the program status it
/// reports, OSC 7501) going from `before` to `after` is one of the `Trigger`s. None for a program
/// that isn't an AI agent, and for changes that are none of them (eg. idle to idle).
pub fn agent_trigger(
    before: Option<&crate::attention::ProgramStatusRecord>,
    after: Option<&crate::attention::ProgramStatusRecord>,
) -> Option<(crate::ai_agents::AiAgent, Trigger)> {
    use crate::ai_agents::AiAgent;
    use crate::attention::{agent_turn, AgentTurn, ProgramState};
    let app = after
        .and_then(|record| record.app.as_deref())
        .or(before.and_then(|record| record.app.as_deref()))?;
    let agent = AiAgent::from_status_app(app)?;
    let Some(after) = after else {
        return Some((agent, Trigger::Exited));
    };
    let before_state = before.map(|record| record.state());
    if before_state == Some(after.state()) {
        return None;
    }
    let was_busy = matches!(
        before_state,
        Some(ProgramState::Working | ProgramState::Blocked)
    );
    match agent_turn(before, Some(after)) {
        Some(AgentTurn::Finished(_)) => return Some((agent, Trigger::Done)),
        Some(AgentTurn::Failed(_)) => return Some((agent, Trigger::Failed)),
        Some(AgentTurn::NeedsInput(_)) => return Some((agent, Trigger::NeedsYou)),
        None => {},
    }
    match after.state() {
        // (out of a question or permission back to work is the same turn going on)
        ProgramState::Working if before_state != Some(ProgramState::Blocked) => {
            Some((agent, Trigger::Started))
        },
        ProgramState::Idle if was_busy => Some((agent, Trigger::Interrupted)),
        _ => None,
    }
}

/// How the `SetAgentNotifications` action names the rules it changes: "all", "agent:<name>" or
/// "pane:<terminal id>".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    All,
    Agent(String),
    Pane(u32),
}

impl Target {
    pub fn parse(text: &str) -> Option<Target> {
        let text = text.trim();
        if text == "all" {
            return Some(Target::All);
        }
        if let Some(agent) = text.strip_prefix("agent:") {
            let agent = agent.trim().to_lowercase();
            return (!agent.is_empty()).then_some(Target::Agent(agent));
        }
        text.strip_prefix("pane:")
            .and_then(|id| id.trim().parse().ok())
            .map(Target::Pane)
    }
    pub fn to_text(&self) -> String {
        match self {
            Target::All => "all".to_owned(),
            Target::Agent(agent) => format!("agent:{}", agent),
            Target::Pane(id) => format!("pane:{}", id),
        }
    }
}

/// The environment of a rule's command: who and what it is about.
pub fn command_env(
    agent: &str,
    trigger: Trigger,
    pane_id: u32,
    session: &str,
    tab: &str,
    title: &str,
    text: &str,
) -> Vec<(String, String)> {
    vec![
        ("ZELLIJ_AGENT".to_owned(), agent.to_owned()),
        ("ZELLIJ_AGENT_EVENT".to_owned(), trigger.as_str().to_owned()),
        ("ZELLIJ_AGENT_PANE_ID".to_owned(), pane_id.to_string()),
        ("ZELLIJ_AGENT_SESSION".to_owned(), session.to_owned()),
        ("ZELLIJ_AGENT_TAB".to_owned(), tab.to_owned()),
        ("ZELLIJ_AGENT_TITLE".to_owned(), title.to_owned()),
        ("ZELLIJ_AGENT_TEXT".to_owned(), text.to_owned()),
    ]
}

#[cfg(not(target_family = "wasm"))]
pub fn file_path() -> std::path::PathBuf {
    let dir = std::env::var_os(crate::consts::ZELLIJ_CONFIG_DIR_ENV)
        .map(std::path::PathBuf::from)
        .or_else(crate::home::find_default_config_dir)
        .unwrap_or_else(crate::home::xdg_config_dir);
    dir.join(FILE_NAME)
}

/// The rules file, if there is one (an unreadable one is reported and taken as none).
#[cfg(not(target_family = "wasm"))]
pub fn load(path: &std::path::Path) -> NotifySettings {
    match std::fs::read_to_string(path) {
        Ok(text) => NotifySettings::from_text(&text).unwrap_or_else(|e| {
            log::error!("{}: {}", path.display(), e);
            NotifySettings::default()
        }),
        Err(_) => NotifySettings::default(),
    }
}

/// Writes the rules file (through a file beside it, so that it is never left half written).
#[cfg(not(target_family = "wasm"))]
pub fn save(path: &std::path::Path, settings: &NotifySettings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("kdl.tmp");
    std::fs::write(&temp, settings.to_text())?;
    std::fs::rename(&temp, path)
}

// --- the sounds ---

pub const SAMPLE_RATE: u32 = 22_050;

/// One tone of a sound: from `start` seconds, `freq` Hz (gliding to `end_freq`), lasting
/// `length` seconds and fading with `decay` (the seconds it takes to fall to about a third).
struct Tone {
    start: f32,
    freq: f32,
    end_freq: f32,
    length: f32,
    decay: f32,
    gain: f32,
    /// Partials: (multiple of the frequency, gain)
    partials: &'static [(f32, f32)],
    noise: f32,
}

const PURE: &[(f32, f32)] = &[(1.0, 1.0)];
const WARM: &[(f32, f32)] = &[(1.0, 1.0), (2.0, 0.25), (3.0, 0.08)];
const BELL: &[(f32, f32)] = &[(1.0, 1.0), (2.76, 0.45), (5.4, 0.22), (8.93, 0.1)];
const BUZZ: &[(f32, f32)] = &[(1.0, 1.0), (3.0, 0.3), (5.0, 0.12)];

fn tone(start: f32, freq: f32, length: f32, decay: f32, partials: &'static [(f32, f32)]) -> Tone {
    Tone {
        start,
        freq,
        end_freq: freq,
        length,
        decay,
        gain: 1.0,
        partials,
        noise: 0.0,
    }
}

fn tones(sound: Sound) -> Vec<Tone> {
    match sound {
        Sound::Ding => vec![tone(0.0, 1568.0, 0.9, 0.28, WARM)],
        Sound::Chime => vec![
            tone(0.0, 1046.5, 0.6, 0.22, WARM),
            tone(0.13, 1568.0, 0.8, 0.3, WARM),
        ],
        Sound::Pop => vec![Tone {
            end_freq: 280.0,
            ..tone(0.0, 900.0, 0.09, 0.03, PURE)
        }],
        Sound::Knock => vec![
            Tone {
                end_freq: 120.0,
                noise: 0.35,
                ..tone(0.0, 200.0, 0.08, 0.025, WARM)
            },
            Tone {
                end_freq: 120.0,
                noise: 0.35,
                ..tone(0.16, 200.0, 0.08, 0.025, WARM)
            },
        ],
        Sound::Bell => vec![tone(0.0, 880.0, 1.6, 0.5, BELL)],
        Sound::Success => vec![
            tone(0.0, 523.25, 0.4, 0.15, WARM),
            tone(0.09, 659.25, 0.4, 0.15, WARM),
            tone(0.18, 783.99, 0.4, 0.15, WARM),
            tone(0.27, 1046.5, 0.7, 0.25, WARM),
        ],
        Sound::Error => vec![
            Tone {
                gain: 0.8,
                ..tone(0.0, 440.0, 0.18, 0.4, BUZZ)
            },
            Tone {
                gain: 0.8,
                ..tone(0.2, 311.1, 0.3, 0.4, BUZZ)
            },
        ],
        Sound::Alert => (0..3)
            .map(|i| Tone {
                gain: 0.7,
                ..tone(i as f32 * 0.15, 1000.0, 0.09, 1.0, BUZZ)
            })
            .collect(),
        Sound::Tick => vec![tone(0.0, 2000.0, 0.025, 0.008, PURE)],
        Sound::Soft => vec![Tone {
            gain: 0.6,
            ..tone(0.0, 523.25, 0.7, 0.25, PURE)
        }],
    }
}

/// The samples of `sound` (mono, `SAMPLE_RATE`, -1 to 1) at `volume` (0 to 100).
pub fn samples(sound: Sound, volume: u8) -> Vec<f32> {
    const ATTACK: f32 = 0.004;
    const RELEASE: f32 = 0.01;
    let tones = tones(sound);
    let total = tones
        .iter()
        .map(|t| t.start + t.length)
        .fold(0.0f32, f32::max);
    let len = (total * SAMPLE_RATE as f32) as usize + 1;
    let mut out = vec![0.0f32; len];
    // (a fixed noise, so that a sound is the same each time)
    let mut seed: u32 = 0x2545_f491;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    for t in &tones {
        let first = (t.start * SAMPLE_RATE as f32) as usize;
        let count = (t.length * SAMPLE_RATE as f32) as usize;
        let mut phases = vec![0.0f32; t.partials.len()];
        for i in 0..count {
            let at = i as f32 / SAMPLE_RATE as f32;
            let progress = at / t.length;
            let freq = t.freq + (t.end_freq - t.freq) * progress;
            let envelope = (at / ATTACK).min(1.0)
                * (-at / t.decay).exp()
                * ((t.length - at) / RELEASE).clamp(0.0, 1.0);
            let mut value = 0.0;
            for (phase, (multiple, gain)) in phases.iter_mut().zip(t.partials) {
                *phase += std::f32::consts::TAU * freq * multiple / SAMPLE_RATE as f32;
                if *phase > std::f32::consts::TAU {
                    *phase -= std::f32::consts::TAU;
                }
                value += phase.sin() * gain;
            }
            if t.noise > 0.0 {
                value = value * (1.0 - t.noise) + noise() * t.noise;
            }
            if let Some(sample) = out.get_mut(first + i) {
                *sample += value * envelope * t.gain;
            }
        }
    }
    let peak = out.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    let scale = if peak > 0.0 {
        0.8 / peak * (volume.min(100) as f32 / 100.0)
    } else {
        0.0
    };
    out.iter_mut().for_each(|s| *s *= scale);
    out
}

/// `sound` as a WAV file (16 bit PCM, mono).
pub fn wav(sound: Sound, volume: u8) -> Vec<u8> {
    let samples = samples(sound, volume);
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_file_round_trips() {
        let text = r#"
            when_focused true
            min_turn_secs 30
            volume 40
            all {
                needs_you "desktop" "blink_tab" sound="knock"
                done "desktop" sound="ding"
                exited
            }
            agent "Claude" {
                done "notice" "speak" sound="chime" command="echo $ZELLIJ_AGENT"
            }
        "#;
        let settings = NotifySettings::from_text(text).unwrap();
        assert!(settings.when_focused);
        assert_eq!(settings.min_turn_secs, 30);
        assert_eq!(settings.volume(), 40);
        let needs_you = settings.all.get(Trigger::NeedsYou).unwrap();
        assert!(needs_you.desktop && needs_you.blink_tab && !needs_you.bell);
        assert_eq!(needs_you.sound, Some(Sound::Knock));
        assert!(settings.all.get(Trigger::Exited).unwrap().is_empty());
        let claude = settings.agents.get("claude").unwrap();
        let done = claude.get(Trigger::Done).unwrap();
        assert!(done.notice && done.speak && !done.desktop);
        assert_eq!(done.command.as_deref(), Some("echo $ZELLIJ_AGENT"));
        let again = NotifySettings::from_text(&settings.to_text()).unwrap();
        assert_eq!(settings, again);
    }

    #[test]
    fn bad_rules_are_refused() {
        assert!(NotifySettings::from_text("all {\n done \"dance\"\n}").is_err());
        assert!(NotifySettings::from_text("all {\n sleeping \"desktop\"\n}").is_err());
        assert!(NotifySettings::from_text("all {\n done sound=\"moo\"\n}").is_err());
        assert!(NotifySettings::from_text("volume 300").is_err());
        assert!(NotifySettings::from_text("agent {\n done\n}").is_err());
        assert!(NotifySettings::from_text("loud true").is_err());
    }

    #[test]
    fn the_most_specific_rules_win_trigger_by_trigger() {
        let settings = NotifySettings::from_text(
            "all {\n done \"bell\"\n failed \"notice\"\n}\nagent \"claude\" {\n done \"speak\"\n}",
        )
        .unwrap();
        let pane = Rules::from_text("failed \"focus\"").unwrap();
        let (done, scope) = settings.resolve("claude", Some(&pane), Trigger::Done);
        assert!(done.speak && !done.bell);
        assert_eq!(scope, Scope::Agent);
        let (failed, scope) = settings.resolve("claude", Some(&pane), Trigger::Failed);
        assert!(failed.focus && !failed.notice);
        assert_eq!(scope, Scope::Pane);
        let (done, scope) = settings.resolve("codex", None, Trigger::Done);
        assert!(done.bell);
        assert_eq!(scope, Scope::All);
        let (needs_you, scope) = settings.resolve("codex", None, Trigger::NeedsYou);
        assert!(needs_you.desktop);
        assert_eq!(scope, Scope::Builtin);
        let (started, _) = settings.resolve("codex", None, Trigger::Started);
        assert!(started.is_empty());
    }

    #[test]
    fn what_a_plugin_is_told_round_trips_and_resolves_from_a_scope() {
        let settings = NotifySettings::from_text(
            "all {\n done \"bell\"\n}\nagent \"claude\" {\n done \"speak\"\n}",
        )
        .unwrap();
        let pane = Rules::from_text("done \"focus\"").unwrap();
        let told = PaneNotifications::new(&settings, "claude", Some(&pane));
        let read = PaneNotifications::from_text(&told.to_text()).unwrap();
        assert_eq!(told, read);
        assert!(read.resolve_from(Scope::Pane, Trigger::Done).0.focus);
        assert!(read.resolve_from(Scope::Agent, Trigger::Done).0.speak);
        assert!(read.resolve_from(Scope::All, Trigger::Done).0.bell);
        assert_eq!(
            read.resolve_from(Scope::All, Trigger::NeedsYou).1,
            Scope::Builtin
        );
    }

    #[test]
    fn targets_name_the_rules_they_change() {
        assert_eq!(Target::parse("all"), Some(Target::All));
        assert_eq!(
            Target::parse("agent:Claude"),
            Some(Target::Agent("claude".to_owned()))
        );
        assert_eq!(Target::parse("pane:12"), Some(Target::Pane(12)));
        assert_eq!(Target::parse("pane:x"), None);
        assert_eq!(Target::parse("agent:"), None);
        assert_eq!(Target::parse("pane:3").unwrap().to_text(), "pane:3");
    }

    #[test]
    fn every_sound_is_a_short_wav_that_is_not_silent() {
        for sound in Sound::ALL {
            let wav = wav(sound, 100);
            assert_eq!(&wav[0..4], b"RIFF");
            assert_eq!(&wav[8..12], b"WAVE");
            let seconds = (wav.len() - 44) as f32 / 2.0 / SAMPLE_RATE as f32;
            assert!(seconds > 0.01 && seconds < 2.0, "{:?}: {}s", sound, seconds);
            let loud = samples(sound, 100)
                .iter()
                .fold(0.0f32, |p, s| p.max(s.abs()));
            assert!(loud > 0.5 && loud <= 0.81, "{:?}: peak {}", sound, loud);
        }
        assert!(samples(Sound::Ding, 0).iter().all(|s| *s == 0.0));
    }

    #[test]
    fn status_changes_are_triggers() {
        use crate::ai_agents::AiAgent;
        use crate::attention::{ProgramState, ProgramStatusRecord};
        let record = |app: &str, state: ProgramState| ProgramStatusRecord {
            app: Some(app.to_owned()),
            state: Some(state),
            ..Default::default()
        };
        let claude = |state| record("claude-code", state);
        let opencode = |state| record("opencode", state);
        let trigger = |before: Option<ProgramStatusRecord>, after: Option<ProgramStatusRecord>| {
            agent_trigger(before.as_ref(), after.as_ref())
        };
        use ProgramState::*;
        assert_eq!(
            trigger(Some(claude(Idle)), Some(claude(Working))),
            Some((AiAgent::Claude, Trigger::Started))
        );
        assert_eq!(
            trigger(None, Some(claude(Working))),
            Some((AiAgent::Claude, Trigger::Started))
        );
        assert_eq!(
            trigger(Some(claude(Working)), Some(claude(Blocked))),
            Some((AiAgent::Claude, Trigger::NeedsYou))
        );
        // (answering it carries on the same turn)
        assert_eq!(trigger(Some(claude(Blocked)), Some(claude(Working))), None);
        assert_eq!(
            trigger(Some(claude(Working)), Some(claude(Done))),
            Some((AiAgent::Claude, Trigger::Done))
        );
        assert_eq!(
            trigger(Some(claude(Working)), Some(claude(Error))),
            Some((AiAgent::Claude, Trigger::Failed))
        );
        assert_eq!(
            trigger(Some(claude(Working)), Some(claude(Idle))),
            Some((AiAgent::Claude, Trigger::Interrupted))
        );
        // OpenCode doesn't say "done": back to idle is its turn ending
        assert_eq!(
            trigger(Some(opencode(Working)), Some(opencode(Idle))),
            Some((AiAgent::OpenCode, Trigger::Done))
        );
        assert_eq!(
            trigger(Some(claude(Done)), None),
            Some((AiAgent::Claude, Trigger::Exited))
        );
        assert_eq!(trigger(Some(claude(Idle)), Some(claude(Idle))), None);
        assert_eq!(trigger(Some(claude(Done)), Some(claude(Idle))), None);
        assert_eq!(trigger(None, Some(record("vim", Working))), None);
    }

    #[test]
    fn sounds_cycle_through_none() {
        assert_eq!(Sound::cycle(None, true), Some(Sound::Ding));
        assert_eq!(Sound::cycle(Some(Sound::Soft), true), None);
        assert_eq!(Sound::cycle(None, false), Some(Sound::Soft));
        assert_eq!(Sound::from_str(" Chime "), Some(Sound::Chime));
    }
}
