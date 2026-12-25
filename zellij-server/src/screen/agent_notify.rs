//! What the screen does when an AI agent changes status, as its notification rules say (see
//! `zellij_utils::agent_notifications`): the rules file, the rules of single panes, and the
//! actions that happen on the screen (the tab blinking, a bell, going to the pane...). The ones
//! that happen elsewhere (sounds, speech, a command, Zellij's notice) are in `crate::agent_notify`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::SystemTime;

use zellij_utils::agent_notifications::{
    self, agent_label, Actions, NotifySettings, PaneNotifications, Rules, Scope, Sound, Target,
    Trigger,
};
use zellij_utils::ai_agents::AiAgent;
use zellij_utils::data::PaneId as PaneIdUtils;
use zellij_utils::input::attention::AttentionConfig;
use zellij_utils::input::cli_assets::DESKTOP_TERMINAL_ENV_KEY;
use zellij_utils::ipc::DesktopNotificationContent;

use super::Screen;
use crate::agent_notify::DesktopNotifier;
use crate::background_jobs::BackgroundJob;
use crate::panes::PaneId;
use crate::ClientId;

/// The rules: the file's, read again when it changes, and those of single panes.
#[derive(Debug)]
pub(crate) struct AgentNotifyState {
    path: PathBuf,
    settings: NotifySettings,
    modified: Option<SystemTime>,
    /// By terminal id, until the pane closes
    pane_rules: HashMap<u32, Rules>,
    desktop: Option<DesktopNotifier>,
    /// The desktop notifications clients were asked to show, by terminal id
    shown_on_desktop: HashMap<u32, ShownOnDesktop>,
}

#[derive(Debug, Clone, Copy)]
struct ShownOnDesktop {
    client_id: ClientId,
    /// Shown while someone looked at the pane (`when_focused`), so looking at it does not take it
    /// away
    while_looked_at: bool,
}

/// Whether to show a desktop notification: as the agent's rules say, or by default
/// (`rules_say` None) as the `attention` settings do for every program.
fn shows_on_desktop(
    trigger: Trigger,
    rules_say: Option<bool>,
    config: &AttentionConfig,
    muted: bool,
    turn_ms: Option<u64>,
) -> bool {
    let Some(status) = trigger.attention_status() else {
        return false;
    };
    if muted || !config.enabled() {
        return false;
    }
    match rules_say {
        Some(shows) => shows,
        None => {
            config.desktop_notifications().includes(status)
                && (trigger != Trigger::Done
                    || turn_ms.map_or(false, |ms| ms >= config.done_threshold_secs() * 1000))
        },
    }
}

impl Default for AgentNotifyState {
    fn default() -> Self {
        // (tests never read or write the real rules)
        #[cfg(test)]
        let path = std::env::temp_dir().join(format!(
            "zellij-test-agent-notifications-{}.kdl",
            std::process::id()
        ));
        #[cfg(not(test))]
        let path = agent_notifications::file_path();
        let mut state = AgentNotifyState {
            path,
            settings: NotifySettings::default(),
            modified: None,
            pane_rules: HashMap::new(),
            desktop: None,
            shown_on_desktop: HashMap::new(),
        };
        state.refresh();
        state
    }
}

impl AgentNotifyState {
    /// Keeps the rules in `config_dir`, the session's config folder (eg. from `--config-dir`).
    pub fn set_config_dir(&mut self, config_dir: &std::path::Path) {
        let path = config_dir.join(agent_notifications::FILE_NAME);
        if path != self.path {
            self.path = path;
            self.modified = None;
            self.refresh();
        }
    }
    fn file_modified(&self) -> Option<SystemTime> {
        std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok()
    }
    /// Reads the rules file again if it changed (eg. another session or someone saved it).
    fn refresh(&mut self) {
        let modified = self.file_modified();
        if modified != self.modified || modified.is_none() {
            self.settings = agent_notifications::load(&self.path);
            self.modified = modified;
        }
    }
    pub fn settings(&self) -> &NotifySettings {
        &self.settings
    }
    /// The rules of the agent in pane `terminal_id`, as plugins are told them.
    pub fn pane_notifications(&self, terminal_id: u32, agent: AiAgent) -> PaneNotifications {
        PaneNotifications::new(
            &self.settings,
            agent.name(),
            self.pane_rules.get(&terminal_id),
        )
    }
    /// Forgets the rules of the panes that closed.
    pub fn keep_panes(&mut self, terminal_ids: &std::collections::HashSet<u32>) {
        self.pane_rules.retain(|id, _| terminal_ids.contains(id));
    }
    /// Replaces the rules of `target` with `rules` (KDL, empty for none), saving the file's.
    pub fn set(&mut self, target: &str, rules: &str) -> Result<(), String> {
        let target = Target::parse(target)
            .ok_or_else(|| format!("\"{}\" is not all, agent:<name> or pane:<id>", target))?;
        let rules = Rules::from_text(rules)?;
        match target {
            Target::Pane(id) => {
                if rules.is_empty() {
                    self.pane_rules.remove(&id);
                } else {
                    self.pane_rules.insert(id, rules);
                }
                return Ok(());
            },
            Target::All => {
                self.refresh();
                self.settings.set_rules(Scope::All, "", rules);
            },
            Target::Agent(agent) => {
                self.refresh();
                self.settings.set_rules(Scope::Agent, &agent, rules);
            },
        }
        agent_notifications::save(&self.path, &self.settings)
            .map_err(|e| format!("could not save {}: {}", self.path.display(), e))?;
        self.modified = self.file_modified();
        Ok(())
    }
}

impl Screen {
    /// The AI agent in pane `pane_id` did what `trigger` says: do what its rules say.
    pub(super) fn on_agent_transition(
        &mut self,
        pane_id: PaneIdUtils,
        agent: AiAgent,
        trigger: Trigger,
        turn_ms: Option<u64>,
        text: String,
    ) {
        let PaneIdUtils::Terminal(terminal_id) = pane_id else {
            return;
        };
        self.agent_notify.refresh();
        let settings = self.agent_notify.settings().clone();
        let (mut actions, scope) = settings.resolve(
            agent.name(),
            self.agent_notify.pane_rules.get(&terminal_id),
            trigger,
        );
        let too_short = trigger == Trigger::Done
            && settings.min_turn_secs > 0
            && turn_ms.map_or(false, |ms| ms < settings.min_turn_secs * 1000);
        if too_short {
            actions = Actions::default();
        }
        // (the desktop notifications are the Zellij app's: it is told whether to show one)
        let desktop = match (trigger.attention_status(), scope) {
            (Some(_), Scope::Builtin) if !too_short => None,
            (Some(_), _) => Some(actions.desktop),
            (None, _) => None,
        };
        self.attention
            .set_pane_desktop(pane_id, desktop, crate::attention::tracker::now_ms());
        let server_pane_id = PaneId::Terminal(terminal_id);
        // (what was shown is about what the agent did before)
        self.withdraw_from_desktop(terminal_id);
        let looked_at = self.pane_is_looked_at(server_pane_id);
        let place = self.agent_pane_place(server_pane_id);
        let label = agent_label(agent.name());
        let headline = format!("{} {}", label, trigger.verb());
        if let Some(command) = actions.command.clone() {
            let env = agent_notifications::command_env(
                agent.name(),
                trigger,
                terminal_id,
                &self.session_name,
                place
                    .as_ref()
                    .map(|p| p.tab_name.as_str())
                    .unwrap_or_default(),
                place
                    .as_ref()
                    .map(|p| p.pane_title.as_str())
                    .unwrap_or_default(),
                &text,
            );
            let cwd = self
                .agent_conversations
                .get(&terminal_id)
                .and_then(|c| c.cwd.clone())
                .map(PathBuf::from);
            crate::agent_notify::run_command(command, env, cwd);
        }
        if looked_at && !settings.when_focused {
            return;
        }
        let muted = self
            .attention
            .attention(&pane_id)
            .map_or(false, |attention| attention.is_muted());
        if shows_on_desktop(trigger, desktop, self.attention.config(), muted, turn_ms) {
            let place = place.as_ref().map(|p| p.label()).unwrap_or_default();
            let details = self.attention.config().notification_details();
            let body = match (place.is_empty(), !details || text.is_empty()) {
                (_, true) => place,
                (true, false) => text.clone(),
                (false, false) => format!("{}: {}", place, text),
            };
            let content = DesktopNotificationContent {
                title: headline.clone(),
                body,
            };
            self.show_on_desktop(terminal_id, content, looked_at);
        }
        self.run_presence_actions(&actions, terminal_id, &headline, &text, place, &settings);
    }

    /// Shows a desktop notification about the pane through a client in an ordinary terminal on
    /// this computer (one the user is at, if any), as the desktop is where that client is. The
    /// Zellij app shows its own.
    fn show_on_desktop(
        &mut self,
        terminal_id: u32,
        content: DesktopNotificationContent,
        looked_at: bool,
    ) {
        let clients: Vec<ClientId> = {
            let connected = self.connected_clients.borrow();
            self.active_tab_ids
                .keys()
                .filter(|id| connected.get(id) == Some(&false)) // (not a web client)
                .filter(|id| !self.watcher_clients.contains_key(id))
                .filter(|id| {
                    self.client_host_terminal_env.get(id).map_or(false, |env| {
                        !["SSH_CONNECTION", "SSH_TTY", DESKTOP_TERMINAL_ENV_KEY]
                            .iter()
                            .any(|name| env.contains_key(*name))
                    })
                })
                .copied()
                .collect()
        };
        let Some(client_id) = clients
            .iter()
            .find(|id| self.client_host_is_focused(id))
            .or_else(|| clients.first())
            .copied()
        else {
            return;
        };
        if self.agent_notify.desktop.is_none() {
            let Some(os_input) = self.bus.os_input.clone() else {
                return;
            };
            self.agent_notify.desktop = Some(DesktopNotifier::new(os_input));
        }
        if let Some(desktop) = &self.agent_notify.desktop {
            desktop.send(client_id, terminal_id, Some(content));
            self.agent_notify.shown_on_desktop.insert(
                terminal_id,
                ShownOnDesktop {
                    client_id,
                    while_looked_at: looked_at,
                },
            );
        }
    }

    fn withdraw_from_desktop(&mut self, terminal_id: u32) {
        if let Some(shown) = self.agent_notify.shown_on_desktop.remove(&terminal_id) {
            if let Some(desktop) = &self.agent_notify.desktop {
                desktop.send(shown.client_id, terminal_id, None);
            }
        }
    }

    /// Takes away the desktop notifications of the panes someone looks at now, or that closed.
    pub(super) fn withdraw_seen_from_desktop(&mut self) {
        let seen: Vec<u32> = self
            .agent_notify
            .shown_on_desktop
            .iter()
            .filter(|(terminal_id, shown)| {
                let pane_id = PaneId::Terminal(**terminal_id);
                (!shown.while_looked_at && self.pane_is_looked_at(pane_id))
                    || !self.attention.has_pane(&pane_id.into())
            })
            .map(|(terminal_id, _)| *terminal_id)
            .collect();
        for terminal_id in seen {
            self.withdraw_from_desktop(terminal_id);
        }
    }

    fn run_presence_actions(
        &mut self,
        actions: &Actions,
        terminal_id: u32,
        headline: &str,
        text: &str,
        place: Option<AgentPanePlace>,
        settings: &NotifySettings,
    ) {
        let server_pane_id = PaneId::Terminal(terminal_id);
        let mut render = false;
        if let Some(sound) = actions.sound {
            crate::agent_notify::play(sound, settings.volume());
        }
        if actions.speak {
            crate::agent_notify::speak(headline.to_owned());
        }
        if actions.notice {
            let message = if text.is_empty() {
                headline.to_owned()
            } else {
                format!("{}: {}", headline, text)
            };
            crate::agent_notify::notice(self.session_name.clone(), terminal_id, message);
        }
        if actions.blink_tab {
            let _ = self.mark_pane_attention(server_pane_id);
        }
        if actions.flash_tab {
            if let Some(place) = &place {
                let _ = self
                    .bus
                    .senders
                    .send_to_background_jobs(BackgroundJob::FlashTabBell(place.tab_id));
            }
        }
        if actions.flash_pane {
            let _ = self
                .bus
                .senders
                .send_to_background_jobs(BackgroundJob::FlashPaneBell(vec![server_pane_id]));
        }
        let clients: Vec<_> = self
            .active_tab_ids
            .keys()
            .filter(|client_id| !self.watcher_clients.contains_key(client_id))
            .copied()
            .collect();
        if actions.bell && !clients.is_empty() {
            self.queue_vte_instruction_for_clients(clients.clone(), "\u{7}".to_owned());
            render = true;
        }
        if actions.terminal {
            let body = match &place {
                Some(place) if text.is_empty() => place.label(),
                Some(place) => format!("{}: {}", place.label(), text),
                None => text.to_owned(),
            };
            for client_id in &clients {
                let protocol = self.notification_protocol_for_client(client_id);
                if let Some(raw) = protocol.render(headline, &body) {
                    self.queue_vte_instruction_for_clients(vec![*client_id], raw);
                    render = true;
                }
            }
        }
        if actions.focus {
            // (in a client whose terminal has the focus, else any)
            let client = clients
                .iter()
                .find(|client_id| self.client_host_is_focused(client_id))
                .or_else(|| clients.first())
                .copied();
            if let Some(client_id) = client {
                let session = self.session_name.clone();
                self.go_to_session_pane(client_id, &session, PaneIdUtils::Terminal(terminal_id));
                render = true;
            }
        }
        if render {
            let _ = self.render(None);
        }
    }

    /// Whether someone looks at the pane: it is the focused pane of a client whose terminal has
    /// the focus.
    fn pane_is_looked_at(&self, pane_id: PaneId) -> bool {
        self.active_tab_ids.keys().any(|client_id| {
            !self.watcher_clients.contains_key(client_id)
                && self.client_host_is_focused(client_id)
                && self.get_active_pane_id(client_id) == Some(pane_id)
        })
    }

    fn agent_pane_place(&self, pane_id: PaneId) -> Option<AgentPanePlace> {
        self.tabs.values().find_map(|tab| {
            let pane = tab.get_pane_with_id(pane_id)?;
            Some(AgentPanePlace {
                tab_id: tab.id,
                tab_name: tab.name.clone(),
                pane_title: pane.current_title(),
            })
        })
    }

    /// `SetAgentNotifications`: the rules of `target` become `rules`. Plugins are told.
    pub(crate) fn set_agent_notifications(
        &mut self,
        target: &str,
        rules: &str,
    ) -> Result<(), String> {
        self.agent_notify.set(target, rules)?;
        let _ = self.generate_and_report_pane_state();
        Ok(())
    }

    /// `PlayNotificationSound`
    pub(crate) fn play_notification_sound(&mut self, sound: &str) {
        match Sound::from_str(sound) {
            Some(sound) => {
                self.agent_notify.refresh();
                crate::agent_notify::play(sound, self.agent_notify.settings().volume());
            },
            None => log::error!("No notification sound \"{}\"", sound),
        }
    }
}

pub(crate) struct AgentPanePlace {
    tab_id: usize,
    tab_name: String,
    pane_title: String,
}

impl AgentPanePlace {
    fn label(&self) -> String {
        let pane = zellij_utils::attention::sanitize_display_text(&self.pane_title);
        let tab = zellij_utils::attention::sanitize_display_text(&self.tab_name);
        match (tab.is_empty(), pane.is_empty()) {
            (true, _) => pane,
            (false, true) => tab,
            (false, false) => format!("{} › {}", tab, pane),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_decide_on_desktop_notifications_and_the_settings_do_without_any() {
        let config = AttentionConfig::default();
        let long = Some(config.done_threshold_secs() * 1000);
        let shows = |trigger, rules, muted, turn_ms| {
            shows_on_desktop(trigger, rules, &config, muted, turn_ms)
        };
        assert!(shows(Trigger::NeedsYou, None, false, None));
        assert!(shows(Trigger::Done, None, false, long));
        assert!(!shows(Trigger::Done, None, false, Some(1)));
        assert!(shows(Trigger::Done, Some(true), false, Some(1)));
        assert!(!shows(Trigger::NeedsYou, Some(false), false, None));
        assert!(!shows(Trigger::NeedsYou, Some(true), true, None));
        assert!(!shows(Trigger::Started, Some(true), false, None));
    }

    #[test]
    fn the_rules_are_read_from_and_saved_in_the_sessions_config_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AgentNotifyState::default();
        state.set_config_dir(dir.path());
        state.set("agent:claude", "done \"bell\"").unwrap();
        assert!(dir.path().join(agent_notifications::FILE_NAME).exists());
        // (another session reads what this one saved; a pane's rules stay in their session)
        state.set("pane:3", "done \"notice\"").unwrap();
        let mut other = AgentNotifyState::default();
        other.set_config_dir(dir.path());
        let rules = other.pane_notifications(3, AiAgent::Claude);
        assert!(rules.kind.get(Trigger::Done).unwrap().bell);
        assert!(rules.pane.is_empty());
        assert!(!state.pane_notifications(3, AiAgent::Claude).pane.is_empty());
    }
}
