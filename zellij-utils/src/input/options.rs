//! Handles cli and configuration options
use crate::cli::Command;
use crate::data::{HiddenBars, InputMode, ThemeHue, WebSharing};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::str::FromStr;

use std::net::IpAddr;

pub const DEFAULT_WORD_SEPARATORS: &str = "[]{}<>()";

#[derive(Copy, Clone, Debug, PartialEq, Deserialize, Serialize, ValueEnum)]
pub enum OnForceClose {
    #[serde(alias = "quit")]
    Quit,
    #[serde(alias = "detach")]
    Detach,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
pub enum NestedSessionHandling {
    #[serde(alias = "ask")]
    Ask,
    #[serde(alias = "fullscreen")]
    Fullscreen,
    #[serde(alias = "descend")]
    Descend,
    #[serde(alias = "never")]
    Never,
}

impl Default for NestedSessionHandling {
    fn default() -> Self {
        Self::Ask
    }
}

impl FromStr for NestedSessionHandling {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Ask" | "ask" => Ok(Self::Ask),
            "Fullscreen" | "fullscreen" => Ok(Self::Fullscreen),
            "Descend" | "descend" => Ok(Self::Descend),
            "Never" | "never" => Ok(Self::Never),
            _ => Err(format!("No such nested_session_handling: {}", s)),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
pub enum OnQuit {
    #[serde(alias = "ask_quit")]
    #[value(name = "ask_quit")]
    AskQuit,
    #[serde(alias = "ask_detach")]
    #[value(name = "ask_detach")]
    AskDetach,
    #[serde(alias = "quit")]
    Quit,
    #[serde(alias = "detach")]
    Detach,
}

impl Default for OnQuit {
    fn default() -> Self {
        Self::AskQuit
    }
}

impl OnQuit {
    pub fn as_str(&self) -> &'static str {
        match self {
            OnQuit::AskQuit => "ask_quit",
            OnQuit::AskDetach => "ask_detach",
            OnQuit::Quit => "quit",
            OnQuit::Detach => "detach",
        }
    }
    pub const ALL: [OnQuit; 4] = [
        OnQuit::AskQuit,
        OnQuit::AskDetach,
        OnQuit::Quit,
        OnQuit::Detach,
    ];
}

impl FromStr for OnQuit {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        OnQuit::ALL
            .into_iter()
            .find(|on_quit| on_quit.as_str() == s)
            .ok_or_else(|| {
                format!(
                    "No such on_quit: {} (expected ask_quit, ask_detach, quit or detach)",
                    s
                )
            })
    }
}

impl Default for OnForceClose {
    fn default() -> Self {
        Self::Detach
    }
}

impl FromStr for OnForceClose {
    type Err = Box<dyn std::error::Error>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "quit" => Ok(Self::Quit),
            "detach" => Ok(Self::Detach),
            e => Err(e.to_string().into()),
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneFrameStyle {
    Full,
    Titles,
    None,
}

impl Default for PaneFrameStyle {
    fn default() -> Self {
        PaneFrameStyle::Titles
    }
}

impl PaneFrameStyle {
    pub fn draws_full_frames(&self) -> bool {
        matches!(self, PaneFrameStyle::Full)
    }

    pub fn draws_titles(&self) -> bool {
        matches!(self, PaneFrameStyle::Titles)
    }

    pub fn from_options(options: &Options) -> Self {
        if options.pane_frames == Some(false) {
            return PaneFrameStyle::None;
        }
        match options.pane_frame_style {
            Some(PaneFrameStyle::Full) => PaneFrameStyle::Full,
            _ => PaneFrameStyle::Titles,
        }
    }
}

impl FromStr for PaneFrameStyle {
    type Err = Box<dyn std::error::Error>;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "full" => Ok(PaneFrameStyle::Full),
            "titles" => Ok(PaneFrameStyle::Titles),
            "none" => Ok(PaneFrameStyle::None),
            e => Err(format!(
                "Unknown pane frame style: '{}' (expected 'full', 'titles' or 'none')",
                e
            )
            .into()),
        }
    }
}

/// Whether a stack shows its titles in a column (vertical) or in a row (horizontal)
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StackListOrientation {
    #[default]
    Vertical,
    Horizontal,
}

impl std::fmt::Display for StackListOrientation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StackListOrientation::Vertical => write!(f, "vertical"),
            StackListOrientation::Horizontal => write!(f, "horizontal"),
        }
    }
}

impl FromStr for StackListOrientation {
    type Err = Box<dyn std::error::Error>;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "vertical" => Ok(StackListOrientation::Vertical),
            "horizontal" => Ok(StackListOrientation::Horizontal),
            e => Err(format!(
                "Unknown stack list orientation: '{}' (expected 'vertical' or 'horizontal')",
                e
            )
            .into()),
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TopBarStyle {
    /// "Zellij (session-name)" followed by the tabs
    #[default]
    Default,
    /// only the tabs
    Simplified,
}

impl TopBarStyle {
    pub fn name(&self) -> &'static str {
        match self {
            TopBarStyle::Default => "default",
            TopBarStyle::Simplified => "simplified",
        }
    }
}

impl FromStr for TopBarStyle {
    type Err = Box<dyn std::error::Error>;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "default" => Ok(TopBarStyle::Default),
            "simplified" => Ok(TopBarStyle::Simplified),
            e => Err(format!(
                "Unknown top bar style: '{}' (expected 'default' or 'simplified')",
                e
            )
            .into()),
        }
    }
}

/// The values of the `task_manager` option ("auto" picks the first one installed, in this order).
pub const TASK_MANAGER_CHOICES: &[&str] = &["auto", "btop", "htop", "bottom", "top"];

/// The values of the `pane_right_click` option.
pub const PANE_RIGHT_CLICK_CHOICES: &[&str] = &["copy-paste", "copy-menu", "menu", "menu-only"];

/// The values of the `lock_indicator` option.
pub const LOCK_INDICATOR_CHOICES: &[&str] = &["button", "badge"];

/// The values of the `ai_notifications` option.
pub const AI_NOTIFICATIONS_CHOICES: &[&str] = &["all", "tasks"];

/// The values of the `expand_blinking_tabs` option: what a blinking tab shows.
pub const EXPAND_BLINKING_TABS_CHOICES: &[&str] = &["title", "name", "off"];

/// The values of the `tab_attention_style` option.
pub const TAB_ATTENTION_STYLE_CHOICES: &[&str] = &["blink", "markers"];

/// The values of the `notification_duration` option.
pub const NOTIFICATION_DURATION_CHOICES: &[&str] = &["short", "long", "persistent"];

/// The values of the `path_detection` option.
pub const PATH_DETECTION_CHOICES: &[&str] = &["off", "scroll", "buffer"];
/// The editors the `path_editor` option's "auto" value tries, in this order.
pub const PATH_EDITORS: &[&str] = &["nvim", "edit", "code"];
/// The values offered for the `path_editor` option (any other editor command works too).
pub const PATH_EDITOR_CHOICES: &[&str] = &[
    "auto", "nvim", "vim", "edit", "code", "zed", "hx", "micro", "nano", "notepad",
];

/// The pagers the `command_output_pager` option's "auto" value tries, in this order.
pub const COMMAND_OUTPUT_PAGERS: &[&str] = &["more", "nvim", "edit"];
/// The values offered for the `command_output_pager` option (any other pager command works too).
pub const COMMAND_OUTPUT_PAGER_CHOICES: &[&str] = &["auto", "more", "nvim", "edit"];
/// The values of the `command_output_pager_placement` option.
pub const COMMAND_OUTPUT_PAGER_PLACEMENTS: &[&str] = &["pane", "fullscreen", "floating"];
/// What `shell_integration` appends to the command line of PowerShell panes when
/// `shell_integration_args` is not set. The script wraps the prompt: it runs the original one
/// first (so that still sees `$?` of the last command), then reports the location with OSC 7 as a
/// percent-encoded file URI. It has no double quotes, which Windows PowerShell's `-Command`
/// parsing mangles, and is split into lines to be readable (PowerShell takes the line breaks in
/// the quoted argument as they are).
pub const DEFAULT_SHELL_INTEGRATION_ARGS: &str = r#"-NoExit -Command "
if (-not $global:__ZellijShellIntegration) {
    $global:__ZellijShellIntegration = $true
    $global:__ZellijOriginalPrompt = $function:prompt
    function global:prompt {
        $location = $executionContext.SessionState.Path.CurrentLocation
        # the original prompt first, so it still sees $? of the last command
        $result = if ($global:__ZellijOriginalPrompt) { & $global:__ZellijOriginalPrompt } else { 'PS ' + $location + '> ' }
        if ($location.Provider.Name -eq 'FileSystem') {
            # a file URI: C:\foo bar -> /C:/foo%20bar
            $path = [Uri]::EscapeDataString($location.ProviderPath.Replace('\', '/')) -replace '%2F', '/' -replace '%3A', ':'
            if (-not $path.StartsWith('/')) { $path = '/' + $path }
            [Console]::Write([char]27 + ']7;file://' + [Environment]::MachineName + $path + [char]27 + '\')
        }
        $result
    }
}
""#;

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BottomBarStyle {
    /// always shown
    #[default]
    Default,
    /// hidden in the base modes (normal and locked), shown while another mode is active to list
    /// its keys
    Hidden,
}

impl BottomBarStyle {
    pub fn name(&self) -> &'static str {
        match self {
            BottomBarStyle::Default => "default",
            BottomBarStyle::Hidden => "hidden",
        }
    }
}

impl FromStr for BottomBarStyle {
    type Err = Box<dyn std::error::Error>;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "default" => Ok(BottomBarStyle::Default),
            "hidden" => Ok(BottomBarStyle::Hidden),
            e => Err(format!(
                "Unknown bottom bar style: '{}' (expected 'default' or 'hidden')",
                e
            )
            .into()),
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Deserialize, Serialize, Args)]
/// Options that can be set either through the config file,
/// or cli flags - cli flags should take precedence over the config file
/// TODO: In order to correctly parse boolean flags, this is currently split
/// into Options and CliOptions, this could be a good candidate for a macro
pub struct Options {
    /// Allow plugins to use a more simplified layout
    /// that is compatible with more fonts (true or false)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub simplified_ui: Option<bool>,
    /// Set the default theme
    #[clap(long, value_parser)]
    pub theme: Option<String>,
    /// Theme name to apply when the host terminal reports a dark color palette
    /// (CSI 2031 / DSR 997). Requires `theme_light` to also be set; if either
    /// is missing the static `theme` remains authoritative.
    #[clap(long, value_parser)]
    pub theme_dark: Option<String>,
    /// Theme name to apply when the host terminal reports a light color palette
    /// (CSI 2031 / DSR 997). Requires `theme_dark` to also be set; if either
    /// is missing the static `theme` remains authoritative.
    #[clap(long, value_parser)]
    pub theme_light: Option<String>,
    /// Pin the session to a dark or light appearance ("dark" or "light"),
    /// resolved before the first render and kept authoritative over ambient
    /// host terminal reports (CSI 2031 / DSR 997). When unset, the session
    /// follows the host terminal.
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    pub explicit_theme_hue: Option<ThemeHue>,
    /// Set the default mode
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    pub default_mode: Option<InputMode>,
    /// Set the default shell
    #[clap(long, value_parser)]
    pub default_shell: Option<PathBuf>,
    /// Set the default cwd
    #[clap(long, value_parser)]
    pub default_cwd: Option<PathBuf>,
    /// Set the default layout
    #[clap(long, value_parser)]
    pub default_layout: Option<PathBuf>,
    /// Set the layout_dir, defaults to
    /// subdirectory of config dir
    #[clap(long, value_parser)]
    pub layout_dir: Option<PathBuf>,
    /// Set the theme_dir, defaults to
    /// subdirectory of config dir
    #[clap(long, value_parser)]
    pub theme_dir: Option<PathBuf>,
    #[clap(
        long,
        value_parser,
        help = "Set the keybinds_dir, defaults to subdirectory of config dir"
    )]
    #[serde(default)]
    pub keybinds_dir: Option<PathBuf>,
    #[clap(
        long,
        value_parser,
        help = "Use this keybinding preset for this session: a name from the keybinds folder, a built-in preset, or a path to a preset file"
    )]
    #[serde(default)]
    pub keybinds_preset: Option<String>,
    #[clap(
        long,
        value_parser,
        help = "The primary leader key for the keybinding preset (for example \"Ctrl\")"
    )]
    #[serde(default)]
    pub keybinds_primary: Option<String>,
    #[clap(
        long,
        value_parser,
        help = "The secondary leader key for the keybinding preset (for example \"Alt\")"
    )]
    #[serde(default)]
    pub keybinds_secondary: Option<String>,
    #[clap(
        long,
        value_parser,
        help = "The unlock key for the keybinding preset (for example \"Ctrl g\")"
    )]
    #[serde(default)]
    pub keybinds_unlock: Option<String>,
    #[clap(long, value_parser)]
    #[serde(default)]
    /// Set the handling of mouse events (true or false)
    /// Can be temporarily bypassed by the [SHIFT] key
    pub mouse_mode: Option<bool>,
    #[clap(long, value_parser)]
    #[serde(default)]
    /// Set display of the pane frames (true or false)
    pub pane_frames: Option<bool>,
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    #[serde(default)]
    pub pane_frame_style: Option<PaneFrameStyle>,
    /// Set the style of the top bar: "default" shows "Zellij (session-name)" before the tabs,
    /// "simplified" shows only the tabs
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    #[serde(default)]
    pub top_bar_style: Option<TopBarStyle>,
    /// Show only the number of the tabs that are not active in the tab bar (true or false,
    /// default true)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub compact_tabs: Option<bool>,
    /// What a tab that blinks for attention (eg. an AI agent in it finished) shows while it blinks,
    /// even with compact_tabs: "title" (default - the title of the pane that made it blink last,
    /// eg. the Claude conversation, or else the tab's name), "name" (the tab's name) or "off"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub expand_blinking_tabs: Option<String>,
    /// The task manager that clicking the system meters (or the "Launch task manager" command)
    /// opens: "auto" (the first one installed of btop, htop, bottom and top), or one of these
    #[clap(long, value_parser)]
    #[serde(default)]
    pub task_manager: Option<String>,
    /// The pager that opens the last command's output: "auto" (the first one installed of more,
    /// nvim and edit), one of these, or any other pager command (eg. "less -R")
    #[clap(long, value_parser)]
    #[serde(default)]
    pub command_output_pager: Option<String>,
    /// Where the command output pager opens: "pane" (in place of the focused pane, the default),
    /// "fullscreen" (in place of the focused pane, made fullscreen in the tab until it closes) or
    /// "floating" (a floating pane over most of the tab, the focused pane stays as it is)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub command_output_pager_placement: Option<String>,
    /// Whether to load Zellij's shell integration into PowerShell (pwsh and powershell) panes,
    /// by appending `shell_integration_args` to the shell's command line. The default script
    /// reports the working directory (OSC 7) at each prompt, so new panes and tabs open where the
    /// shell is. Only interactive shells get it (no arguments other than eg. -NoLogo).
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub shell_integration: Option<bool>,
    /// What `shell_integration` appends to the command line of PowerShell panes, quoted like a
    /// Windows command line. Defaults to `-NoExit -Command "<script>"`
    #[clap(long, value_parser)]
    #[serde(default)]
    pub shell_integration_args: Option<String>,
    /// Whether to record the git projects panes go to (the root of the repository their working
    /// directory is in), to list them in the command palette ("Show git projects")
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub git_tracking: Option<bool>,
    /// Whether Ctrl b switches to tmux mode (as in tmux, for those used to it). When off, Ctrl b
    /// reaches the terminal instead
    /// default is false
    #[clap(long, value_parser)]
    #[serde(default)]
    pub tmux_keybind: Option<bool>,
    /// How the top bar shows that the session is locked while the bottom bar is hidden (see
    /// `bottom_bar_style`): "button" turns the new tab button red, "badge" shows "LOCKED" left of
    /// the tabs
    /// default is "button"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub lock_indicator: Option<String>,
    /// Which AI work shows a system notification (eg. a Windows toast) when it finished: "all"
    /// (every Claude session the command palette tracks, and its AI tasks) or "tasks" (only
    /// the AI tasks run from the command palette)
    /// default is "all"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub ai_notifications: Option<String>,
    /// How long system notifications stay on screen: "short" (the system default, about 5
    /// seconds on Windows), "long" (about 25 seconds on Windows) or "persistent" (until
    /// dismissed)
    /// default is "short"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub notification_duration: Option<String>,
    /// How the tab bar shows tabs that need attention: "blink" (the tab blinks orange until you
    /// switch to it, eg. when an AI agent in it finished) or "markers" (the attention markers of the
    /// attention system: working, done, failed, needs you)
    /// default is "blink"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub tab_attention_style: Option<String>,
    /// Whether AI work in the pane you are in (focused in your active tab) shows a system
    /// notification too. When off, only AI work in other panes does
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub ai_notifications_focused_pane: Option<bool>,
    /// Whether pinned floating panes are also sticky: shown in every tab, following you as you
    /// switch tabs (panes can also be made sticky one by one, see the `TogglePaneSticky` action)
    /// default is false
    #[clap(long, value_parser)]
    #[serde(default)]
    pub sticky_pinned_panes: Option<bool>,
    /// Windows only: the console host panes run under. "auto" (default), "openconsole" (the
    /// installed Windows Terminal's, which passes terminal queries such as Sixel detection
    /// through), "conhost" (the one built into Windows), "bundled" (conpty.dll + OpenConsole.exe
    /// next to zellij, in builds with the bundled_conpty feature) or the path to an
    /// OpenConsole.exe. Anything that fails falls back to "conhost". Applies to new panes
    #[clap(long, value_parser)]
    #[serde(default)]
    pub windows_console_host: Option<String>,
    /// The command that runs Claude Code in a new tab, from the new tab button's menu: unset until
    /// Zellij looks for it (it does when a session starts, and on "Redetect AI agents"), and
    /// "" when it isn't installed (which hides it from the menu)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub claude_command: Option<String>,
    /// The command that runs Codex in a new tab, from the new tab button's menu: unset until
    /// Zellij looks for it (it does when a session starts, and on "Redetect AI agents"), and
    /// "" when it isn't installed (which hides it from the menu)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub codex_command: Option<String>,
    /// The command that runs OpenCode in a new tab, from the new tab button's menu: unset until
    /// Zellij looks for it (it does when a session starts, and on "Redetect AI agents"), and
    /// "" when it isn't installed (which hides it from the menu)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub opencode_command: Option<String>,
    /// The command that runs Antigravity in a new tab, from the new tab button's menu: unset until
    /// Zellij looks for it (it does when a session starts, and on "Redetect AI agents"), and
    /// "" when it isn't installed (which hides it from the menu)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub antigravity_command: Option<String>,
    /// Detect the paths of files and folders that exist in the text of terminal panes, so they
    /// can be jumped to and opened (see the `DetectedPath` action): "off", "scroll" (while
    /// scrolled back or in scroll mode) or "buffer" (always)
    /// default is "scroll"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub path_detection: Option<String>,
    /// The editor that opens detected files: "auto" (the first one installed of nvim, edit and
    /// code), or any editor command (eg. "nvim", "edit", "code", "zed", "hx")
    /// default is "auto"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub path_editor: Option<String>,
    /// Set the style of the bottom bar: "default" always shows it, "hidden" shows it only while
    /// a mode other than normal or locked is active
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    #[serde(default)]
    pub bottom_bar_style: Option<BottomBarStyle>,
    #[clap(long, value_parser)]
    #[serde(default)]
    /// Mirror session when multiple users are connected (true or false)
    pub mirror_session: Option<bool>,
    /// Set behaviour on force close (quit or detach)
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    pub on_force_close: Option<OnForceClose>,
    #[clap(long, value_parser)]
    pub scroll_buffer_size: Option<usize>,

    /// Switch to using a user supplied command for clipboard instead of OSC52
    #[clap(long, value_parser)]
    #[serde(default)]
    pub copy_command: Option<String>,

    /// OSC52 destination clipboard
    #[clap(
        long,
        value_enum,
        ignore_case = true,
        conflicts_with = "copy_command",
        value_parser
    )]
    #[serde(default)]
    pub copy_clipboard: Option<Clipboard>,

    /// Automatically copy when selecting text (true or false)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub copy_on_select: Option<bool>,

    /// Enable OSC8 hyperlink output (true or false)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub osc8_hyperlinks: Option<bool>,

    /// Explicit full path to open the scrollback editor (default is $EDITOR or $VISUAL)
    #[clap(long, value_parser)]
    pub scrollback_editor: Option<PathBuf>,

    /// The name of the session to create when starting Zellij
    #[clap(long, value_parser)]
    #[serde(default)]
    pub session_name: Option<String>,

    /// Whether to attach to a session specified in "session-name" if it exists
    #[clap(long, value_parser)]
    #[serde(default)]
    pub attach_to_session: Option<bool>,

    /// Whether to lay out panes in a predefined set of layouts whenever possible
    #[clap(long, value_parser)]
    #[serde(default)]
    pub auto_layout: Option<bool>,

    /// Whether sessions should be serialized to the HD so that they can be later resurrected,
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub session_serialization: Option<bool>,

    /// Whether pane viewports are serialized along with the session, default is false
    #[clap(long, value_parser)]
    #[serde(default)]
    pub serialize_pane_viewport: Option<bool>,

    /// Whether a resurrected session restarts the commands its panes were running as
    /// `resurrect_auto_commands` and `resurrect_ignored_commands` say (AI agents resume their
    /// conversations), rather than waiting for ENTER in each pane, default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub resurrect_run_commands: Option<bool>,

    /// The programs a resurrected session restarts right away, separated by spaces, default is
    /// "claude codex agy opencode yazi ranger top htop btop". Others ask (ENTER runs, ESC
    /// drops to a shell) and can remember the answer here or in `resurrect_ignored_commands`
    #[clap(long, value_parser)]
    #[serde(default)]
    pub resurrect_auto_commands: Option<String>,

    /// The programs a resurrected session does not restart (their panes come back as a shell in
    /// the same folder), separated by spaces
    #[clap(long, value_parser)]
    #[serde(default)]
    pub resurrect_ignored_commands: Option<String>,

    /// Scrollback lines to serialize along with the pane viewport when serializing sessions, 0
    /// defaults to the scrollback size. If this number is higher than the scrollback size, it will
    /// also default to the scrollback size
    #[clap(long, value_parser)]
    #[serde(default)]
    pub scrollback_lines_to_serialize: Option<usize>,

    /// Whether to use ANSI styled underlines
    #[clap(long, value_parser)]
    #[serde(default)]
    pub styled_underlines: Option<bool>,

    /// The interval at which to serialize sessions for resurrection (in seconds)
    #[clap(long, value_parser)]
    pub serialization_interval: Option<u64>,

    /// If true, will disable writing session metadata to disk
    #[clap(long, value_parser)]
    pub disable_session_metadata: Option<bool>,

    /// Whether to enable support for the Kitty keyboard protocol (must also be supported by the
    /// host terminal), defaults to true if the terminal supports it
    #[clap(long, value_parser)]
    #[serde(default)]
    pub support_kitty_keyboard_protocol: Option<bool>,

    /// Whether to enable support for the Kitty graphics (image) protocol (must also be supported
    /// by the host terminal), defaults to true if the terminal supports it
    #[clap(long, value_parser)]
    #[serde(default)]
    pub support_kitty_graphics_protocol: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Count each grapheme cluster (an emoji sequence, a letter with its accents) as one \
                unit of width, as the Unicode standard does (true or false, default true). When \
                false, widths are counted per code point and programs may still ask for clusters \
                with mode 2027"
    )]
    #[serde(default)]
    pub grapheme_clusters: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Whether a focused mirror of a pane may resize that pane's program to the \
                mirror's size, and whether new mirrors resize their source pane by default \
                (true or false, default true)"
    )]
    #[serde(default)]
    pub mirror_resizes_source_pane: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "An extra key that gives typing back to a plugin while a live pane view inside it \
                is taking the keyboard (default: none, Alt Enter, the inbox key or a click outside \
                always do it; a key written twice means pressing it twice)"
    )]
    #[serde(default)]
    pub live_view_release_key: Option<String>,

    /// Whether to make sure a local web server is running when a new Zellij session starts.
    /// This web server will allow creating new sessions and attaching to existing ones that have
    /// opted in to being shared in the browser.
    ///
    /// Note: a local web server can still be manually started from within a Zellij session or from the CLI.
    /// If this is not desired, one can use a version of Zellij compiled without
    /// web_server_capability
    ///
    /// Possible values:
    /// - true
    /// - false
    /// Default: false
    #[clap(long, value_parser)]
    #[serde(default)]
    pub web_server: Option<bool>,

    /// Whether to allow new sessions to be shared through a local web server, assuming one is
    /// running (see the `web_server` option for more details).
    ///
    /// Note: if Zellij was compiled without web_server_capability, this option will be locked to
    /// "disabled"
    ///
    /// Possible values:
    /// - "on" (new sessions will allow web sharing through the local web server if it
    /// is online)
    /// - "off" (new sessions will not allow web sharing unless they explicitly opt-in to it)
    /// - "disabled" (new sessions will not allow web sharing and will not be able to opt-in to it)
    /// Default: "off"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub web_sharing: Option<WebSharing>,

    /// Whether to stack panes when resizing beyond a certain size
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub stacked_resize: Option<bool>,

    #[clap(long, value_parser)]
    #[serde(default)]
    pub stacked_pane_list: Option<bool>,

    /// Whether new stacks show their titles in a column (vertical) or in a row (horizontal)
    /// default is vertical
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    #[serde(default)]
    pub stacked_pane_list_orientation: Option<StackListOrientation>,

    /// Whether to show startup tips when starting a new session
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub show_startup_tips: Option<bool>,

    /// Whether diagnostics (DevTools, `zellij action dump-diagnostics`) leave
    /// out text from outside Zellij: plugins' arguments, paths, URLs, file
    /// names and error details, which stay in Zellij's log, and in DevTools
    /// pane titles and tab names. A plugin's own file name or alias remains.
    /// Off, every diagnostics reader sees full details, of errors logged
    /// earlier too. It is the session's: on while any attached client turns
    /// it on
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub redact_diagnostics: Option<bool>,

    /// Whether to show release notes on first run of a new version
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub show_release_notes: Option<bool>,

    /// Whether to offer the desktop integration setup screen when a new session starts
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub show_setup_screen: Option<bool>,

    /// Whether to enable mouse hover effects and pane grouping functionality
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub advanced_mouse_actions: Option<bool>,

    /// Whether Ctrl+ScrollWheel resizes panes
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub mouse_scroll_resize: Option<bool>,

    /// Whether scrolling a pane implicitly enters (and leaving the scroll implicitly exits) Scroll mode
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub scroll_mode_sync: Option<bool>,

    /// Whether to enable mouse hover visual effects (frame highlight and help text)
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub mouse_hover_effects: Option<bool>,

    /// Whether to show mouse hover help-text tips (resize help and group shortcuts)
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub mouse_hover_tips: Option<bool>,

    /// Whether to show visual bell indicators (pane/tab frame flash and [!] suffix)
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub visual_bell: Option<bool>,

    /// Whether to shorten pane titles that are a full path to an executable (the default
    /// console title on Windows, e.g. `C:\WINDOWS\system32\cmd.exe`) to the executable name
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub shorten_exe_path_titles: Option<bool>,

    /// Whether to focus panes on mouse hover (true or false)
    /// default is false
    #[clap(long, value_parser)]
    #[serde(default)]
    pub focus_follows_mouse: Option<bool>,

    /// Whether scrolling the mouse wheel over a pane also focuses it (true or false)
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub focus_on_scroll: Option<bool>,

    /// What right clicking the text of a terminal pane does: "copy-paste" (copies the selected
    /// text, else shows the menu of the path under the pointer, else pastes), "copy-menu" (the
    /// same, but the context menu instead of pasting), "menu" (the menu of the path, else the
    /// context menu; as "copy-paste" when `context_menu_enabled` is false) or "menu-only" (the
    /// menu of the path, else the context menu)
    /// default is "copy-menu"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub pane_right_click: Option<String>,

    /// Whether clicking a pane to focus it also sends the click into the pane (true or false),
    /// so a pane takes a click without first being clicked to focus it (pinned floating panes too)
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub mouse_click_through: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Whether a right click opens the right-click menu (true or false), default is true"
    )]
    #[serde(default)]
    pub context_menu_enabled: Option<bool>,

    /// Whether triple-clicking inside shell-marked (OSC 133) command output selects the command
    /// and its output rather than the logical line
    /// default is true
    #[clap(long, value_parser)]
    #[serde(default)]
    pub osc133_command_selection: Option<bool>,

    /// Characters that terminate a word when double-clicking to select it, in addition to
    /// whitespace (which is always a separator)
    /// default is "[]{}<>()"
    #[clap(long, value_parser)]
    #[serde(default)]
    pub word_separators: Option<String>,

    #[clap(long, value_parser)]
    #[serde(default)]
    pub host_notification_protocol: Option<HostNotificationProtocol>,

    // these are intentionally excluded from the CLI options as they must be specified in the
    // configuration file
    pub web_server_ip: Option<IpAddr>,
    pub web_server_port: Option<u16>,
    pub web_server_cert: Option<PathBuf>,
    pub web_server_key: Option<PathBuf>,
    pub enforce_https_for_localhost: Option<bool>,
    pub dangerously_allow_web_serving_without_a_certificate: Option<bool>,
    /// A command to run after the discovery of running commands when serializing, for the purpose
    /// of manipulating the command (eg. with a regex) before it gets serialized
    #[clap(long, value_parser)]
    pub post_command_discovery_hook: Option<String>,

    /// System resource meters to show in the tab or status bar, in order, separated by spaces:
    /// any of cpu, ram, disk, net, git (lines changed in the focused pane's repository), ai (Claude
    /// session usage) and ai7 (Claude weekly usage) (empty to hide them)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub system_meters: Option<String>,

    /// Which bar the system meters are shown in: top (the tab bar) or bottom (the status bar)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub system_meters_position: Option<String>,

    /// How the system meters are drawn: bars, braille or text
    #[clap(long, value_parser)]
    #[serde(default)]
    pub system_meters_style: Option<String>,

    /// What the system meters are labelled with: none, letters (c m d n), ascii (CPU RAM DSK
    /// NET) or emoji (▣ ▤ ▮ ⇅)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub system_meters_labels: Option<String>,

    /// Which AI agent's usage limits the `ai` meters show: claude (default) or antigravity
    #[clap(long, value_parser)]
    #[serde(default)]
    pub ai_usage_agent: Option<String>,

    /// Whether the AI meters' menu groups the AI agent panes by the folder they run in
    #[clap(long, value_parser)]
    #[serde(default)]
    pub agent_panes_group_by_path: Option<bool>,

    /// How the AI meters' menu shows the folder of an AI agent pane: last (its name, default) or
    /// full (its whole path)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub agent_panes_path: Option<String>,

    /// Which end of the system meters hides a meter at a time when the bar is too narrow for
    /// all of them: right (the last meters go first) or left (the first ones do)
    #[clap(long, value_parser)]
    #[serde(default)]
    pub system_meters_hide_from: Option<String>,

    /// Number of background threads used by `zellij attach <url>` when it connects to a session
    /// on another machine. One set is made for that program, not one per client; the web server,
    /// browser clients and local sessions are not affected.
    ///
    /// Most of the work runs on the main thread, so these threads are usually idle. Set to 0 to
    /// use the number of (physical) CPU cores.
    #[clap(long)]
    pub client_async_worker_tasks: Option<usize>,

    /// How to handle a nested Zellij session detected inside a pane
    /// (ask, fullscreen, descend, never)
    #[clap(long, value_enum, hide_possible_values = true, value_parser)]
    #[serde(default)]
    pub nested_session_handling: Option<NestedSessionHandling>,

    #[clap(long, value_parser)]
    #[serde(default)]
    pub dangerously_enable_paste_buffer_read: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Whether to show the other sessions indicator in the tab bar and compact bar (true or false), default is true"
    )]
    #[serde(default)]
    pub session_indicator: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Whether to briefly show the new swap layout name when it is changed (true or false), default is true"
    )]
    #[serde(default)]
    pub swap_layout_notification: Option<bool>,

    #[clap(
        long,
        value_enum,
        help = "What the quit action does: ask_quit (ask, Quit preselected), ask_detach (ask, Detach preselected), quit or detach. Default is ask_quit"
    )]
    #[serde(default)]
    pub on_quit: Option<OnQuit>,

    #[clap(
        long,
        value_parser,
        help = "Which bars a new session starts with hidden: bar names separated by commas (eg. tab-bar,status-bar), all or none. Default is none"
    )]
    #[serde(default)]
    pub bars_hidden_on_start: Option<HiddenBars>,

    #[clap(
        long,
        value_parser,
        help = "Whether to briefly show what was hidden and how to show it again when bars are hidden (true or false), default is true"
    )]
    #[serde(default)]
    pub hidden_bars_notification: Option<bool>,

    #[clap(
        long,
        value_parser,
        help = "Whether to show the current mode's keys in a corner while a bar that would show them is hidden (true or false), default is true"
    )]
    #[serde(default)]
    pub mode_hints_when_bars_hidden: Option<bool>,
}

#[derive(ValueEnum, Deserialize, Serialize, Debug, Clone, Copy, PartialEq)]
pub enum Clipboard {
    #[serde(alias = "system")]
    System,
    #[serde(alias = "primary")]
    Primary,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::System
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Deserialize, Serialize, ValueEnum)]
pub enum HostNotificationProtocol {
    #[serde(alias = "auto")]
    Auto,
    #[serde(alias = "osc9")]
    Osc9,
    #[serde(alias = "osc99")]
    Osc99,
    #[serde(alias = "bell")]
    Bell,
    #[serde(alias = "off")]
    Off,
}

impl Default for HostNotificationProtocol {
    fn default() -> Self {
        Self::Auto
    }
}

impl HostNotificationProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Osc9 => "osc9",
            Self::Osc99 => "osc99",
            Self::Bell => "bell",
            Self::Off => "off",
        }
    }
}

impl FromStr for HostNotificationProtocol {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "Auto" | "auto" => Ok(Self::Auto),
            "Osc9" | "osc9" => Ok(Self::Osc9),
            "Osc99" | "osc99" => Ok(Self::Osc99),
            "Bell" | "bell" => Ok(Self::Bell),
            "Off" | "off" => Ok(Self::Off),
            _ => Err(format!("No such host_notification_protocol: {}", s)),
        }
    }
}

impl FromStr for Clipboard {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "System" | "system" => Ok(Self::System),
            "Primary" | "primary" => Ok(Self::Primary),
            _ => Err(format!("No such clipboard: {}", s)),
        }
    }
}

impl Options {
    pub fn from_yaml(from_yaml: Option<Options>) -> Options {
        if let Some(opts) = from_yaml {
            opts
        } else {
            Options::default()
        }
    }
    /// Merges two [`Options`] structs, a `Some` in `other`
    /// will supersede a `Some` in `self`
    // TODO: Maybe a good candidate for a macro?
    pub fn merge(&self, other: Options) -> Options {
        let mouse_mode = other.mouse_mode.or(self.mouse_mode);
        let pane_frames = other.pane_frames.or(self.pane_frames);
        let pane_frame_style = other.pane_frame_style.or(self.pane_frame_style);
        let top_bar_style = other.top_bar_style.or(self.top_bar_style);
        let compact_tabs = other.compact_tabs.or(self.compact_tabs);
        let expand_blinking_tabs = other
            .expand_blinking_tabs
            .or(self.expand_blinking_tabs.clone());
        let task_manager = other.task_manager.or(self.task_manager.clone());
        let command_output_pager = other
            .command_output_pager
            .or(self.command_output_pager.clone());
        let command_output_pager_placement = other
            .command_output_pager_placement
            .or(self.command_output_pager_placement.clone());
        let shell_integration = other.shell_integration.or(self.shell_integration);
        let shell_integration_args = other
            .shell_integration_args
            .or(self.shell_integration_args.clone());
        let git_tracking = other.git_tracking.or(self.git_tracking);
        let tmux_keybind = other.tmux_keybind.or(self.tmux_keybind);
        let lock_indicator = other.lock_indicator.or(self.lock_indicator.clone());
        let ai_notifications = other.ai_notifications.or(self.ai_notifications.clone());
        let notification_duration = other
            .notification_duration
            .or(self.notification_duration.clone());
        let tab_attention_style = other
            .tab_attention_style
            .or(self.tab_attention_style.clone());
        let ai_notifications_focused_pane = other
            .ai_notifications_focused_pane
            .or(self.ai_notifications_focused_pane);
        let sticky_pinned_panes = other.sticky_pinned_panes.or(self.sticky_pinned_panes);
        let windows_console_host = other
            .windows_console_host
            .or_else(|| self.windows_console_host.clone());
        let claude_command = other.claude_command.or_else(|| self.claude_command.clone());
        let codex_command = other.codex_command.or_else(|| self.codex_command.clone());
        let opencode_command = other
            .opencode_command
            .or_else(|| self.opencode_command.clone());
        let antigravity_command = other
            .antigravity_command
            .or_else(|| self.antigravity_command.clone());
        let path_detection = other.path_detection.or(self.path_detection.clone());
        let path_editor = other.path_editor.or(self.path_editor.clone());
        let bottom_bar_style = other.bottom_bar_style.or(self.bottom_bar_style);
        let auto_layout = other.auto_layout.or(self.auto_layout);
        let mirror_session = other.mirror_session.or(self.mirror_session);
        let simplified_ui = other.simplified_ui.or(self.simplified_ui);
        let default_mode = other.default_mode.or(self.default_mode);
        let default_shell = other.default_shell.or_else(|| self.default_shell.clone());
        let default_cwd = other.default_cwd.or_else(|| self.default_cwd.clone());
        let default_layout = other.default_layout.or_else(|| self.default_layout.clone());
        let layout_dir = other.layout_dir.or_else(|| self.layout_dir.clone());
        let theme_dir = other.theme_dir.or_else(|| self.theme_dir.clone());
        let keybinds_dir = other.keybinds_dir.or_else(|| self.keybinds_dir.clone());
        let keybinds_preset = other
            .keybinds_preset
            .or_else(|| self.keybinds_preset.clone());
        let keybinds_primary = other
            .keybinds_primary
            .or_else(|| self.keybinds_primary.clone());
        let keybinds_secondary = other
            .keybinds_secondary
            .or_else(|| self.keybinds_secondary.clone());
        let keybinds_unlock = other
            .keybinds_unlock
            .or_else(|| self.keybinds_unlock.clone());
        let theme = other.theme.or_else(|| self.theme.clone());
        let theme_dark = other.theme_dark.or_else(|| self.theme_dark.clone());
        let theme_light = other.theme_light.or_else(|| self.theme_light.clone());
        let explicit_theme_hue = other.explicit_theme_hue.or(self.explicit_theme_hue);
        let on_force_close = other.on_force_close.or(self.on_force_close);
        let scroll_buffer_size = other.scroll_buffer_size.or(self.scroll_buffer_size);
        let copy_command = other.copy_command.or_else(|| self.copy_command.clone());
        let copy_clipboard = other.copy_clipboard.or(self.copy_clipboard);
        let copy_on_select = other.copy_on_select.or(self.copy_on_select);
        let osc8_hyperlinks = other.osc8_hyperlinks.or(self.osc8_hyperlinks);
        let scrollback_editor = other
            .scrollback_editor
            .or_else(|| self.scrollback_editor.clone());
        let session_name = other.session_name.or_else(|| self.session_name.clone());
        let attach_to_session = other
            .attach_to_session
            .or_else(|| self.attach_to_session.clone());
        let session_serialization = other.session_serialization.or(self.session_serialization);
        let serialize_pane_viewport = other
            .serialize_pane_viewport
            .or(self.serialize_pane_viewport);
        let resurrect_run_commands = other.resurrect_run_commands.or(self.resurrect_run_commands);
        let resurrect_auto_commands = other
            .resurrect_auto_commands
            .or_else(|| self.resurrect_auto_commands.clone());
        let resurrect_ignored_commands = other
            .resurrect_ignored_commands
            .or_else(|| self.resurrect_ignored_commands.clone());
        let scrollback_lines_to_serialize = other
            .scrollback_lines_to_serialize
            .or(self.scrollback_lines_to_serialize);
        let styled_underlines = other.styled_underlines.or(self.styled_underlines);
        let serialization_interval = other.serialization_interval.or(self.serialization_interval);
        let disable_session_metadata = other
            .disable_session_metadata
            .or(self.disable_session_metadata);
        let support_kitty_keyboard_protocol = other
            .support_kitty_keyboard_protocol
            .or(self.support_kitty_keyboard_protocol);
        let support_kitty_graphics_protocol = other
            .support_kitty_graphics_protocol
            .or(self.support_kitty_graphics_protocol);
        let grapheme_clusters = other.grapheme_clusters.or(self.grapheme_clusters);
        let mirror_resizes_source_pane = other
            .mirror_resizes_source_pane
            .or(self.mirror_resizes_source_pane);
        let live_view_release_key = other
            .live_view_release_key
            .or_else(|| self.live_view_release_key.clone());
        let web_server = other.web_server.or(self.web_server);
        let web_sharing = other.web_sharing.or(self.web_sharing);
        let stacked_resize = other.stacked_resize.or(self.stacked_resize);
        let stacked_pane_list = other.stacked_pane_list.or(self.stacked_pane_list);
        let stacked_pane_list_orientation = other
            .stacked_pane_list_orientation
            .or(self.stacked_pane_list_orientation);
        let show_startup_tips = other.show_startup_tips.or(self.show_startup_tips);
        let redact_diagnostics = other.redact_diagnostics.or(self.redact_diagnostics);
        let show_release_notes = other.show_release_notes.or(self.show_release_notes);
        let show_setup_screen = other.show_setup_screen.or(self.show_setup_screen);
        let advanced_mouse_actions = other.advanced_mouse_actions.or(self.advanced_mouse_actions);
        let mouse_scroll_resize = other.mouse_scroll_resize.or(self.mouse_scroll_resize);
        let scroll_mode_sync = other.scroll_mode_sync.or(self.scroll_mode_sync);
        let mouse_hover_effects = other.mouse_hover_effects.or(self.mouse_hover_effects);
        let mouse_hover_tips = other.mouse_hover_tips.or(self.mouse_hover_tips);
        let visual_bell = other.visual_bell.or(self.visual_bell);
        let shorten_exe_path_titles = other
            .shorten_exe_path_titles
            .or(self.shorten_exe_path_titles);
        let focus_follows_mouse = other.focus_follows_mouse.or(self.focus_follows_mouse);
        let focus_on_scroll = other.focus_on_scroll.or(self.focus_on_scroll);
        let pane_right_click = other.pane_right_click.or(self.pane_right_click.clone());
        let mouse_click_through = other.mouse_click_through.or(self.mouse_click_through);
        let context_menu_enabled = other.context_menu_enabled.or(self.context_menu_enabled);
        let osc133_command_selection = other
            .osc133_command_selection
            .or(self.osc133_command_selection);
        let word_separators = other
            .word_separators
            .or_else(|| self.word_separators.clone());
        let host_notification_protocol = other
            .host_notification_protocol
            .or(self.host_notification_protocol);
        let web_server_ip = other.web_server_ip.or(self.web_server_ip);
        let web_server_port = other.web_server_port.or(self.web_server_port);
        let web_server_cert = other
            .web_server_cert
            .or_else(|| self.web_server_cert.clone());
        let web_server_key = other.web_server_key.or_else(|| self.web_server_key.clone());
        let enforce_https_for_localhost = other
            .enforce_https_for_localhost
            .or(self.enforce_https_for_localhost);
        let dangerously_allow_web_serving_without_a_certificate = other
            .dangerously_allow_web_serving_without_a_certificate
            .or(self.dangerously_allow_web_serving_without_a_certificate);
        let post_command_discovery_hook = other
            .post_command_discovery_hook
            .or(self.post_command_discovery_hook.clone());
        let system_meters = other.system_meters.or(self.system_meters.clone());
        let system_meters_position = other
            .system_meters_position
            .or(self.system_meters_position.clone());
        let system_meters_style = other
            .system_meters_style
            .or(self.system_meters_style.clone());
        let system_meters_labels = other
            .system_meters_labels
            .or(self.system_meters_labels.clone());
        let ai_usage_agent = other.ai_usage_agent.or(self.ai_usage_agent.clone());
        let agent_panes_group_by_path = other
            .agent_panes_group_by_path
            .or(self.agent_panes_group_by_path);
        let agent_panes_path = other.agent_panes_path.or(self.agent_panes_path.clone());
        let system_meters_hide_from = other
            .system_meters_hide_from
            .or(self.system_meters_hide_from.clone());
        let client_async_worker_tasks = other
            .client_async_worker_tasks
            .or(self.client_async_worker_tasks);
        let nested_session_handling = other
            .nested_session_handling
            .or(self.nested_session_handling);
        let dangerously_enable_paste_buffer_read = other
            .dangerously_enable_paste_buffer_read
            .or(self.dangerously_enable_paste_buffer_read);
        let session_indicator = other.session_indicator.or(self.session_indicator);
        let swap_layout_notification = other
            .swap_layout_notification
            .or(self.swap_layout_notification);
        let on_quit = other.on_quit.or(self.on_quit);
        let bars_hidden_on_start = other
            .bars_hidden_on_start
            .or(self.bars_hidden_on_start.clone());
        let hidden_bars_notification = other
            .hidden_bars_notification
            .or(self.hidden_bars_notification);
        let mode_hints_when_bars_hidden = other
            .mode_hints_when_bars_hidden
            .or(self.mode_hints_when_bars_hidden);

        Options {
            stacked_pane_list_orientation,
            simplified_ui,
            theme,
            theme_dark,
            theme_light,
            explicit_theme_hue,
            default_mode,
            default_shell,
            default_cwd,
            default_layout,
            layout_dir,
            theme_dir,
            keybinds_dir,
            keybinds_preset,
            keybinds_primary,
            keybinds_secondary,
            keybinds_unlock,
            mouse_mode,
            pane_frames,
            pane_frame_style,
            top_bar_style,
            compact_tabs,
            expand_blinking_tabs,
            task_manager,
            command_output_pager,
            command_output_pager_placement,
            shell_integration,
            shell_integration_args,
            git_tracking,
            tmux_keybind,
            lock_indicator,
            ai_notifications,
            notification_duration,
            tab_attention_style,
            ai_notifications_focused_pane,
            sticky_pinned_panes,
            windows_console_host,
            claude_command,
            codex_command,
            opencode_command,
            antigravity_command,
            path_detection,
            path_editor,
            bottom_bar_style,
            mirror_session,
            on_force_close,
            scroll_buffer_size,
            copy_command,
            copy_clipboard,
            copy_on_select,
            osc8_hyperlinks,
            scrollback_editor,
            session_name,
            attach_to_session,
            auto_layout,
            session_serialization,
            serialize_pane_viewport,
            resurrect_run_commands,
            resurrect_auto_commands,
            resurrect_ignored_commands,
            scrollback_lines_to_serialize,
            styled_underlines,
            serialization_interval,
            disable_session_metadata,
            support_kitty_keyboard_protocol,
            support_kitty_graphics_protocol,
            grapheme_clusters,
            mirror_resizes_source_pane,
            live_view_release_key,
            web_server,
            web_sharing,
            stacked_resize,
            stacked_pane_list,
            show_startup_tips,
            redact_diagnostics,
            show_release_notes,
            show_setup_screen,
            advanced_mouse_actions,
            mouse_scroll_resize,
            scroll_mode_sync,
            mouse_hover_effects,
            mouse_hover_tips,
            visual_bell,
            shorten_exe_path_titles,
            focus_follows_mouse,
            focus_on_scroll,
            pane_right_click,
            mouse_click_through,
            context_menu_enabled,
            osc133_command_selection,
            word_separators,
            host_notification_protocol,
            web_server_ip,
            web_server_port,
            web_server_cert,
            web_server_key,
            enforce_https_for_localhost,
            dangerously_allow_web_serving_without_a_certificate,
            post_command_discovery_hook,
            system_meters,
            system_meters_position,
            system_meters_style,
            system_meters_labels,
            ai_usage_agent,
            agent_panes_group_by_path,
            agent_panes_path,
            system_meters_hide_from,
            client_async_worker_tasks,
            nested_session_handling,
            dangerously_enable_paste_buffer_read,
            session_indicator,
            swap_layout_notification,
            on_quit,
            bars_hidden_on_start,
            hidden_bars_notification,
            mode_hints_when_bars_hidden,
        }
    }

    /// Merges two [`Options`] structs,
    /// - `Some` in `other` will supersede a `Some` in `self`
    /// - `Some(bool)` in `other` will toggle a `Some(bool)` in `self`
    // TODO: Maybe a good candidate for a macro?
    pub fn merge_from_cli(&self, other: Options) -> Options {
        let merge_bool = |opt_other: Option<bool>, opt_self: Option<bool>| {
            if opt_other.is_some() ^ opt_self.is_some() {
                opt_other.or(opt_self)
            } else if opt_other.is_some() && opt_self.is_some() {
                Some(opt_other.unwrap() ^ opt_self.unwrap())
            } else {
                None
            }
        };

        let simplified_ui = merge_bool(other.simplified_ui, self.simplified_ui);
        let mouse_mode = merge_bool(other.mouse_mode, self.mouse_mode);
        let pane_frames = merge_bool(other.pane_frames, self.pane_frames);
        let pane_frame_style = other.pane_frame_style.or(self.pane_frame_style);
        let top_bar_style = other.top_bar_style.or(self.top_bar_style);
        let compact_tabs = merge_bool(other.compact_tabs, self.compact_tabs);
        let expand_blinking_tabs = other
            .expand_blinking_tabs
            .or(self.expand_blinking_tabs.clone());
        let task_manager = other.task_manager.or(self.task_manager.clone());
        let command_output_pager = other
            .command_output_pager
            .or(self.command_output_pager.clone());
        let command_output_pager_placement = other
            .command_output_pager_placement
            .or(self.command_output_pager_placement.clone());
        let shell_integration = other.shell_integration.or(self.shell_integration);
        let shell_integration_args = other
            .shell_integration_args
            .or(self.shell_integration_args.clone());
        let git_tracking = other.git_tracking.or(self.git_tracking);
        let tmux_keybind = other.tmux_keybind.or(self.tmux_keybind);
        let lock_indicator = other.lock_indicator.or(self.lock_indicator.clone());
        let ai_notifications = other.ai_notifications.or(self.ai_notifications.clone());
        let notification_duration = other
            .notification_duration
            .or(self.notification_duration.clone());
        let tab_attention_style = other
            .tab_attention_style
            .or(self.tab_attention_style.clone());
        let ai_notifications_focused_pane = other
            .ai_notifications_focused_pane
            .or(self.ai_notifications_focused_pane);
        let sticky_pinned_panes = other.sticky_pinned_panes.or(self.sticky_pinned_panes);
        let windows_console_host = other
            .windows_console_host
            .or_else(|| self.windows_console_host.clone());
        let claude_command = other.claude_command.or_else(|| self.claude_command.clone());
        let codex_command = other.codex_command.or_else(|| self.codex_command.clone());
        let opencode_command = other
            .opencode_command
            .or_else(|| self.opencode_command.clone());
        let antigravity_command = other
            .antigravity_command
            .or_else(|| self.antigravity_command.clone());
        let path_detection = other.path_detection.or(self.path_detection.clone());
        let path_editor = other.path_editor.or(self.path_editor.clone());
        let bottom_bar_style = other.bottom_bar_style.or(self.bottom_bar_style);
        let auto_layout = merge_bool(other.auto_layout, self.auto_layout);
        let mirror_session = merge_bool(other.mirror_session, self.mirror_session);
        let session_serialization =
            merge_bool(other.session_serialization, self.session_serialization);
        let serialize_pane_viewport =
            merge_bool(other.serialize_pane_viewport, self.serialize_pane_viewport);
        let resurrect_run_commands =
            merge_bool(other.resurrect_run_commands, self.resurrect_run_commands);
        let resurrect_auto_commands = other
            .resurrect_auto_commands
            .or_else(|| self.resurrect_auto_commands.clone());
        let resurrect_ignored_commands = other
            .resurrect_ignored_commands
            .or_else(|| self.resurrect_ignored_commands.clone());

        let default_mode = other.default_mode.or(self.default_mode);
        let default_shell = other.default_shell.or_else(|| self.default_shell.clone());
        let default_cwd = other.default_cwd.or_else(|| self.default_cwd.clone());
        let default_layout = other.default_layout.or_else(|| self.default_layout.clone());
        let layout_dir = other.layout_dir.or_else(|| self.layout_dir.clone());
        let theme_dir = other.theme_dir.or_else(|| self.theme_dir.clone());
        let keybinds_dir = other.keybinds_dir.or_else(|| self.keybinds_dir.clone());
        let keybinds_preset = other
            .keybinds_preset
            .or_else(|| self.keybinds_preset.clone());
        let keybinds_primary = other
            .keybinds_primary
            .or_else(|| self.keybinds_primary.clone());
        let keybinds_secondary = other
            .keybinds_secondary
            .or_else(|| self.keybinds_secondary.clone());
        let keybinds_unlock = other
            .keybinds_unlock
            .or_else(|| self.keybinds_unlock.clone());
        let theme = other.theme.or_else(|| self.theme.clone());
        let theme_dark = other.theme_dark.or_else(|| self.theme_dark.clone());
        let theme_light = other.theme_light.or_else(|| self.theme_light.clone());
        let explicit_theme_hue = other.explicit_theme_hue.or(self.explicit_theme_hue);
        let on_force_close = other.on_force_close.or(self.on_force_close);
        let scroll_buffer_size = other.scroll_buffer_size.or(self.scroll_buffer_size);
        let copy_command = other.copy_command.or_else(|| self.copy_command.clone());
        let copy_clipboard = other.copy_clipboard.or(self.copy_clipboard);
        let copy_on_select = other.copy_on_select.or(self.copy_on_select);
        let osc8_hyperlinks = other.osc8_hyperlinks.or(self.osc8_hyperlinks);
        let scrollback_editor = other
            .scrollback_editor
            .or_else(|| self.scrollback_editor.clone());
        let session_name = other.session_name.or_else(|| self.session_name.clone());
        let attach_to_session = other
            .attach_to_session
            .or_else(|| self.attach_to_session.clone());
        let scrollback_lines_to_serialize = other
            .scrollback_lines_to_serialize
            .or_else(|| self.scrollback_lines_to_serialize.clone());
        let styled_underlines = other.styled_underlines.or(self.styled_underlines);
        let serialization_interval = other.serialization_interval.or(self.serialization_interval);
        let disable_session_metadata = other
            .disable_session_metadata
            .or(self.disable_session_metadata);
        let support_kitty_keyboard_protocol = other
            .support_kitty_keyboard_protocol
            .or(self.support_kitty_keyboard_protocol);
        let support_kitty_graphics_protocol = other
            .support_kitty_graphics_protocol
            .or(self.support_kitty_graphics_protocol);
        let grapheme_clusters = other.grapheme_clusters.or(self.grapheme_clusters);
        let mirror_resizes_source_pane = other
            .mirror_resizes_source_pane
            .or(self.mirror_resizes_source_pane);
        let live_view_release_key = other
            .live_view_release_key
            .or_else(|| self.live_view_release_key.clone());
        let web_server = other.web_server.or(self.web_server);
        let web_sharing = other.web_sharing.or(self.web_sharing);
        let stacked_resize = other.stacked_resize.or(self.stacked_resize);
        let stacked_pane_list = other.stacked_pane_list.or(self.stacked_pane_list);
        let stacked_pane_list_orientation = other
            .stacked_pane_list_orientation
            .or(self.stacked_pane_list_orientation);
        let show_startup_tips = other.show_startup_tips.or(self.show_startup_tips);
        let redact_diagnostics = other.redact_diagnostics.or(self.redact_diagnostics);
        let show_release_notes = other.show_release_notes.or(self.show_release_notes);
        let show_setup_screen = other.show_setup_screen.or(self.show_setup_screen);
        let advanced_mouse_actions = other.advanced_mouse_actions.or(self.advanced_mouse_actions);
        let mouse_scroll_resize = other.mouse_scroll_resize.or(self.mouse_scroll_resize);
        let scroll_mode_sync = other.scroll_mode_sync.or(self.scroll_mode_sync);
        let mouse_hover_effects = other.mouse_hover_effects.or(self.mouse_hover_effects);
        let mouse_hover_tips = other.mouse_hover_tips.or(self.mouse_hover_tips);
        let visual_bell = other.visual_bell.or(self.visual_bell);
        let shorten_exe_path_titles = other
            .shorten_exe_path_titles
            .or(self.shorten_exe_path_titles);
        let focus_follows_mouse = merge_bool(other.focus_follows_mouse, self.focus_follows_mouse);
        let focus_on_scroll = other.focus_on_scroll.or(self.focus_on_scroll);
        let pane_right_click = other.pane_right_click.or(self.pane_right_click.clone());
        let mouse_click_through = merge_bool(other.mouse_click_through, self.mouse_click_through);
        let context_menu_enabled = other.context_menu_enabled.or(self.context_menu_enabled);
        let osc133_command_selection = other
            .osc133_command_selection
            .or(self.osc133_command_selection);
        let word_separators = other
            .word_separators
            .or_else(|| self.word_separators.clone());
        let host_notification_protocol = other
            .host_notification_protocol
            .or(self.host_notification_protocol);
        let web_server_ip = other.web_server_ip.or(self.web_server_ip);
        let web_server_port = other.web_server_port.or(self.web_server_port);
        let web_server_cert = other
            .web_server_cert
            .or_else(|| self.web_server_cert.clone());
        let web_server_key = other.web_server_key.or_else(|| self.web_server_key.clone());
        let enforce_https_for_localhost = other
            .enforce_https_for_localhost
            .or(self.enforce_https_for_localhost);
        let dangerously_allow_web_serving_without_a_certificate = other
            .dangerously_allow_web_serving_without_a_certificate
            .or(self.dangerously_allow_web_serving_without_a_certificate);
        let post_command_discovery_hook = other
            .post_command_discovery_hook
            .or_else(|| self.post_command_discovery_hook.clone());
        let system_meters = other.system_meters.or_else(|| self.system_meters.clone());
        let system_meters_position = other
            .system_meters_position
            .or_else(|| self.system_meters_position.clone());
        let system_meters_style = other
            .system_meters_style
            .or_else(|| self.system_meters_style.clone());
        let system_meters_labels = other
            .system_meters_labels
            .or_else(|| self.system_meters_labels.clone());
        let ai_usage_agent = other.ai_usage_agent.or_else(|| self.ai_usage_agent.clone());
        let agent_panes_group_by_path = other
            .agent_panes_group_by_path
            .or(self.agent_panes_group_by_path);
        let agent_panes_path = other
            .agent_panes_path
            .or_else(|| self.agent_panes_path.clone());
        let system_meters_hide_from = other
            .system_meters_hide_from
            .or_else(|| self.system_meters_hide_from.clone());
        let client_async_worker_tasks = other
            .client_async_worker_tasks
            .or(self.client_async_worker_tasks);
        let nested_session_handling = other
            .nested_session_handling
            .or(self.nested_session_handling);
        let dangerously_enable_paste_buffer_read = other
            .dangerously_enable_paste_buffer_read
            .or(self.dangerously_enable_paste_buffer_read);
        let session_indicator = merge_bool(other.session_indicator, self.session_indicator);
        let swap_layout_notification = merge_bool(
            other.swap_layout_notification,
            self.swap_layout_notification,
        );
        let on_quit = other.on_quit.or(self.on_quit);
        let bars_hidden_on_start = other
            .bars_hidden_on_start
            .or(self.bars_hidden_on_start.clone());
        let hidden_bars_notification = merge_bool(
            other.hidden_bars_notification,
            self.hidden_bars_notification,
        );
        let mode_hints_when_bars_hidden = merge_bool(
            other.mode_hints_when_bars_hidden,
            self.mode_hints_when_bars_hidden,
        );

        Options {
            stacked_pane_list_orientation,
            simplified_ui,
            theme,
            theme_dark,
            theme_light,
            explicit_theme_hue,
            default_mode,
            default_shell,
            default_cwd,
            default_layout,
            layout_dir,
            theme_dir,
            keybinds_dir,
            keybinds_preset,
            keybinds_primary,
            keybinds_secondary,
            keybinds_unlock,
            mouse_mode,
            pane_frames,
            pane_frame_style,
            top_bar_style,
            compact_tabs,
            expand_blinking_tabs,
            task_manager,
            command_output_pager,
            command_output_pager_placement,
            shell_integration,
            shell_integration_args,
            git_tracking,
            tmux_keybind,
            lock_indicator,
            ai_notifications,
            notification_duration,
            tab_attention_style,
            ai_notifications_focused_pane,
            sticky_pinned_panes,
            windows_console_host,
            claude_command,
            codex_command,
            opencode_command,
            antigravity_command,
            path_detection,
            path_editor,
            bottom_bar_style,
            mirror_session,
            on_force_close,
            scroll_buffer_size,
            copy_command,
            copy_clipboard,
            copy_on_select,
            osc8_hyperlinks,
            scrollback_editor,
            session_name,
            attach_to_session,
            auto_layout,
            session_serialization,
            serialize_pane_viewport,
            resurrect_run_commands,
            resurrect_auto_commands,
            resurrect_ignored_commands,
            scrollback_lines_to_serialize,
            styled_underlines,
            serialization_interval,
            disable_session_metadata,
            support_kitty_keyboard_protocol,
            support_kitty_graphics_protocol,
            grapheme_clusters,
            mirror_resizes_source_pane,
            live_view_release_key,
            web_server,
            web_sharing,
            stacked_resize,
            stacked_pane_list,
            show_startup_tips,
            redact_diagnostics,
            show_release_notes,
            show_setup_screen,
            advanced_mouse_actions,
            mouse_scroll_resize,
            scroll_mode_sync,
            mouse_hover_effects,
            mouse_hover_tips,
            visual_bell,
            shorten_exe_path_titles,
            focus_follows_mouse,
            focus_on_scroll,
            pane_right_click,
            mouse_click_through,
            context_menu_enabled,
            osc133_command_selection,
            word_separators,
            host_notification_protocol,
            web_server_ip,
            web_server_port,
            web_server_cert,
            web_server_key,
            enforce_https_for_localhost,
            dangerously_allow_web_serving_without_a_certificate,
            post_command_discovery_hook,
            system_meters,
            system_meters_position,
            system_meters_style,
            system_meters_labels,
            ai_usage_agent,
            agent_panes_group_by_path,
            agent_panes_path,
            system_meters_hide_from,
            client_async_worker_tasks,
            nested_session_handling,
            dangerously_enable_paste_buffer_read,
            session_indicator,
            swap_layout_notification,
            on_quit,
            bars_hidden_on_start,
            hidden_bars_notification,
            mode_hints_when_bars_hidden,
        }
    }

    pub fn from_cli(&self, other: Option<Command>) -> Options {
        if let Some(Command::Options(options)) = other {
            Options::merge_from_cli(self, options.into())
        } else {
            self.to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_frame_style_from_str_accepts_all_variants() {
        assert_eq!(
            "full".parse::<PaneFrameStyle>().unwrap(),
            PaneFrameStyle::Full
        );
        assert_eq!(
            "titles".parse::<PaneFrameStyle>().unwrap(),
            PaneFrameStyle::Titles
        );
        assert_eq!(
            "none".parse::<PaneFrameStyle>().unwrap(),
            PaneFrameStyle::None
        );
        assert_eq!(
            "NONE".parse::<PaneFrameStyle>().unwrap(),
            PaneFrameStyle::None
        );
        assert!("bogus".parse::<PaneFrameStyle>().is_err());
    }

    #[test]
    fn host_notification_protocol_from_str_accepts_all_variants() {
        assert_eq!(
            "auto".parse::<HostNotificationProtocol>().unwrap(),
            HostNotificationProtocol::Auto
        );
        assert_eq!(
            "osc9".parse::<HostNotificationProtocol>().unwrap(),
            HostNotificationProtocol::Osc9
        );
        assert_eq!(
            "osc99".parse::<HostNotificationProtocol>().unwrap(),
            HostNotificationProtocol::Osc99
        );
        assert_eq!(
            "bell".parse::<HostNotificationProtocol>().unwrap(),
            HostNotificationProtocol::Bell
        );
        assert_eq!(
            "off".parse::<HostNotificationProtocol>().unwrap(),
            HostNotificationProtocol::Off
        );
        assert!("bogus".parse::<HostNotificationProtocol>().is_err());
    }

    #[test]
    fn every_host_notification_protocol_variant_stringifies_back_to_itself() {
        for variant in [
            HostNotificationProtocol::Auto,
            HostNotificationProtocol::Osc9,
            HostNotificationProtocol::Osc99,
            HostNotificationProtocol::Bell,
            HostNotificationProtocol::Off,
        ] {
            assert_eq!(
                variant
                    .as_str()
                    .parse::<HostNotificationProtocol>()
                    .unwrap(),
                variant
            );
        }
    }

    #[test]
    fn the_host_notification_protocol_defaults_to_auto() {
        assert_eq!(
            HostNotificationProtocol::default(),
            HostNotificationProtocol::Auto
        );
    }

    #[test]
    fn a_configured_host_notification_protocol_is_overridden_by_the_merged_in_one() {
        let config = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Osc9),
            ..Default::default()
        };
        let layout = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Bell),
            ..Default::default()
        };
        assert_eq!(
            config.merge(layout).host_notification_protocol,
            Some(HostNotificationProtocol::Bell)
        );
    }

    #[test]
    fn an_unset_host_notification_protocol_does_not_clobber_the_configured_one() {
        let config = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Osc9),
            ..Default::default()
        };
        assert_eq!(
            config.merge(Options::default()).host_notification_protocol,
            Some(HostNotificationProtocol::Osc9)
        );
    }

    #[test]
    fn a_host_notification_protocol_unset_everywhere_stays_unset() {
        assert_eq!(
            Options::default()
                .merge(Options::default())
                .host_notification_protocol,
            None
        );
        assert_eq!(
            Options::default()
                .merge_from_cli(Options::default())
                .host_notification_protocol,
            None
        );
    }

    #[test]
    fn a_host_notification_protocol_given_on_the_command_line_wins() {
        let config = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Osc9),
            ..Default::default()
        };
        let cli = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Off),
            ..Default::default()
        };
        assert_eq!(
            config.merge_from_cli(cli).host_notification_protocol,
            Some(HostNotificationProtocol::Off)
        );
    }

    #[test]
    fn a_host_notification_protocol_absent_from_the_command_line_keeps_the_configured_one() {
        let config = Options {
            host_notification_protocol: Some(HostNotificationProtocol::Osc99),
            ..Default::default()
        };
        assert_eq!(
            config
                .merge_from_cli(Options::default())
                .host_notification_protocol,
            Some(HostNotificationProtocol::Osc99),
            "the option is carried over verbatim, not toggled like the boolean options are"
        );
    }
}
