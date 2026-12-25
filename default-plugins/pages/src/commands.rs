/// This plugin: the pages of the command palette that keep track of things (AI tasks, agents,
/// git, Zellij Remote), apart from it so that what they do never holds up the palette.
pub const PAGES_URL: &str = "zellij:pages";
/// The message of the menus of an agent's folder (a step of them: the agents, the worktrees, a
/// new worktree...), see `MenuAt` in main.
pub const AGENT_MENU_MESSAGE: &str = "agent_menu";
/// Opens the page of the prompts queued for an agent's pane (args "pane", and "title").
pub const QUEUE_PROMPTS_MESSAGE: &str = "queue_prompts";
/// Opens the "Notifications" page of an agent's pane (`pane`, `title`)
pub const AGENT_NOTIFICATIONS_MESSAGE: &str = "agent_notifications";
/// Opens a review of the changes of the repository a folder is in (arg "cwd").
pub const REVIEW_MESSAGE: &str = "review_changes";
/// Opens the checkpoints of a folder (args: "cwd", and "pane", the agent's).
pub const CHECKPOINTS_MESSAGE: &str = "show_checkpoints";
/// A command of a timeline row's menu (args: slot, command, sha, path).
pub const CHECKPOINT_MENU_MESSAGE: &str = "checkpoint_menu";
/// A command of a changed file's menu on the "Git changes" page (args: slot, path, command).
pub const CHANGE_MENU_MESSAGE: &str = "change_menu";
/// A command of a review line's menu (args: slot, command).
pub const REVIEW_MENU_MESSAGE: &str = "review_menu";
/// Opens a turn's conversation at its prompt (args: agent, id, turn_start, line).
pub const TURN_MESSAGE: &str = "open_turn_conversation";
/// Opens the task board (from the palette).
pub const TASK_BOARD_MESSAGE: &str = "show_task_board";
/// Tells the palette that the page it closes for has been drawn over it (see `Place`).
pub const PAGE_SHOWN_MESSAGE: &str = "page_shown";
/// The name of the message that launches a task manager (eg. when the system meters are clicked).
pub const LAUNCH_TASK_MANAGER_MESSAGE: &str = "launch_task_manager";
/// The names of the messages that show the CPU and Memory pages (a task manager, see `monitor`),
/// eg. when the CPU or memory meter is clicked.
pub const SHOW_CPU_MESSAGE: &str = "show_cpu";
pub const SHOW_MEMORY_MESSAGE: &str = "show_memory";
/// The name of the message that opens the form creating an AI task.
pub const NEW_TASK_MESSAGE: &str = "new_ai_task";
/// The name of the message that shows Claude Code's `/usage` (eg. when the Claude usage meters
/// are clicked).
pub const SHOW_CLAUDE_USAGE_MESSAGE: &str = "show_claude_usage";
/// The names of the messages that show the status of the Zellij Remote bridge, and start and
/// stop it (eg. from the network meter and its menu).
pub const BRIDGE_STATUS_MESSAGE: &str = "bridge_status";
pub const START_BRIDGE_MESSAGE: &str = "start_bridge";
pub const STOP_BRIDGE_MESSAGE: &str = "stop_bridge";
/// Runs a command of the bridge (its name as the payload, see `RemoteCommand::name`), or shows its
/// panel ("status"): sent by the palette's commands.
pub const REMOTE_MESSAGE: &str = "remote";
/// The arguments a click on a meter sends with its message (see `State::meter_click`): show or
/// hide the pane it opens, or (a Ctrl click) open another one, floating.
pub const TOGGLE_ARG: &str = "toggle";
pub const NEW_PANE_ARG: &str = "new_pane";
/// The message the file manager meter sends (the palette passes it on to show or hide it, with
/// the focused terminal's folder as the `cwd` argument), and the file manager.
pub const OPEN_FILES_MESSAGE: &str = "open_files";
pub const FILES_URL: &str = "zellij:strider";
/// The name of the message that asks for the AI tasks open in this session, for the menu of the
/// Claude usage meters (its payload is the id of the plugin to send them to, then and whenever
/// they change), and of the message that sends them (see `State::send_ai_task_menu`).
pub const AI_TASK_MENU_MESSAGE: &str = "ai_task_menu";
pub const AI_TASK_MENU_ITEMS_MESSAGE: &str = "ai_task_menu_items";
/// Whether a plugin location (eg. `zellij:command-palette`) is this plugin or the palette.
pub fn is_palette_location(location: &str) -> bool {
    let name = location.strip_prefix("zellij:").unwrap_or(location);
    name == "command-palette" || name == "pages"
}
