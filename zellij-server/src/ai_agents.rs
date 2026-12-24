//! The AI agents of the new tab button's menu (see `zellij_utils::ai_agents`): their commands,
//! mirrored from the options, and looking for where they are installed.

use std::sync::RwLock;
use zellij_utils::ai_agents::{self, AiAgent, DetectEnv};
use zellij_utils::data::{ContextMenuAction, ContextMenuEntry};
use zellij_utils::input::actions::Action;
use zellij_utils::input::options::Options;

/// The `*_command` options. Set from the server thread
static COMMANDS: RwLock<Option<Options>> = RwLock::new(None);

pub fn configure(options: &Options) {
    let mut commands = Options::default();
    for agent in AiAgent::ALL {
        agent.set_in(&mut commands, agent.command_in(options).cloned());
    }
    if let Ok(mut current) = COMMANDS.write() {
        *current = Some(commands);
    }
}

/// The command that runs the agent called `name` (eg. "claude"), if it is installed
pub fn command_for(name: &str) -> Option<String> {
    let agent = AiAgent::from_name(name)?;
    let commands = COMMANDS.read().ok()?;
    ai_agents::command_to_run(agent, commands.as_ref()?)
}

/// The names of the AI agents that are installed (eg. "claude"), as plugins are told in
/// `ModeInfo::ai_agents`
pub fn installed() -> Vec<String> {
    AiAgent::ALL
        .into_iter()
        .filter(|agent| command_for(agent.name()).is_some())
        .map(|agent| agent.name().to_owned())
        .collect()
}

/// The argument of a message a menu item sends that names the AI agent it is for (eg. a plugin's
/// item that creates a worktree, then opens that agent there): the item is left out with the
/// agent's items when it isn't installed.
pub const AI_AGENT_ARG: &str = "ai_agent";

/// Leaves out the menu items that open an agent that isn't installed
pub fn entries_with_installed_agents(
    entries: Vec<ContextMenuEntry>,
    is_installed: impl Fn(&str) -> bool,
) -> Vec<ContextMenuEntry> {
    entries
        .into_iter()
        .filter(|entry| match entry {
            ContextMenuEntry::Item { actions, .. } => actions.iter().all(|action| match action {
                ContextMenuAction::Action(Action::NewAgentTab { agent, .. }) => is_installed(agent),
                ContextMenuAction::Action(Action::KeybindPipe {
                    args: Some(args), ..
                }) => args
                    .get(AI_AGENT_ARG)
                    .map_or(true, |agent| is_installed(agent)),
                _ => true,
            }),
            ContextMenuEntry::Separator => true,
        })
        .collect()
}

/// Looks for `agents` where they are usually installed (this reads the disk, so not on the
/// screen thread): their commands, "" for the ones that aren't installed
pub fn detect(agents: &[AiAgent]) -> Vec<(AiAgent, String)> {
    let env = DetectEnv::current();
    ai_agents::detected_commands(agents, &env, &|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_item(label: &str, agent: &str) -> ContextMenuEntry {
        ContextMenuEntry::item(
            label,
            vec![Action::NewAgentTab {
                agent: agent.to_owned(),
                cwd: None,
            }
            .into()],
        )
    }

    #[test]
    fn agents_that_are_not_installed_are_left_out_of_the_menu() {
        let shell = ContextMenuEntry::item(
            "Shell",
            vec![Action::NewTab {
                tiled_layout: None,
                floating_layouts: vec![],
                swap_tiled_layouts: None,
                swap_floating_layouts: None,
                tab_name: None,
                should_change_focus_to_new_tab: true,
                cwd: None,
                initial_panes: None,
                first_pane_unblock_condition: None,
            }
            .into()],
        );
        let redetect =
            ContextMenuEntry::item("Redetect AI agents", vec![Action::RedetectAiAgents.into()]);
        let entries = vec![
            shell.clone(),
            agent_item("Claude", "claude"),
            agent_item("Codex", "codex"),
            ContextMenuEntry::Separator,
            redetect.clone(),
        ];
        assert_eq!(
            entries_with_installed_agents(entries, |agent| agent == "codex"),
            vec![
                shell,
                agent_item("Codex", "codex"),
                ContextMenuEntry::Separator,
                redetect
            ]
        );
    }

    #[test]
    fn a_plugin_s_items_for_an_agent_that_is_not_installed_are_left_out() {
        let for_agent = |agent: &str| {
            ContextMenuEntry::item(
                agent,
                vec![Action::KeybindPipe {
                    name: Some("agent_menu".to_owned()),
                    payload: None,
                    args: Some(std::collections::BTreeMap::from([(
                        AI_AGENT_ARG.to_owned(),
                        agent.to_owned(),
                    )])),
                    plugin: Some("zellij:pages".to_owned()),
                    plugin_id: None,
                    configuration: None,
                    launch_new: false,
                    skip_cache: false,
                    floating: None,
                    in_place: None,
                    cwd: None,
                    pane_title: None,
                }
                .into()],
            )
        };
        assert_eq!(
            entries_with_installed_agents(vec![for_agent("claude"), for_agent("codex")], |agent| {
                agent == "codex"
            }),
            vec![for_agent("codex")]
        );
    }
}
