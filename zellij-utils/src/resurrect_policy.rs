//! What a resurrected session (eg. after the computer restarted) does with the commands its
//! panes were running, by program:
//!
//! - **run** them right away: AI agents (which come back in their conversation, see the server's
//!   `agent_resume`) and full-screen tools that are safe to start again (`yazi`, `htop`...), or
//!   whatever `resurrect_auto_commands` lists;
//! - **ignore** them: the pane comes back as a shell in the same folder
//!   (`resurrect_ignored_commands`);
//! - **ask**, for any other program: the pane waits, saying what it would run, with ENTER to run
//!   it and ESC for a shell, and a toggle to remember the answer (it is added to one of the two
//!   lists, in the config file).
//!
//! The lists are program names (the executable's name, without its folder or extension),
//! separated by spaces or commas, case ignored. `--force-run-commands` runs them all.

use std::path::Path;
use std::sync::Mutex;

use crate::input::command::RunCommand;
use crate::input::layout::{Layout, Run, TiledPaneLayout};
use crate::input::options::Options;

/// Shells always come back (unless ignored): a pane that ran one that is not the default shell
/// is saved as that command, in the folder it was last in.
const SHELLS: &[&str] = &[
    "pwsh",
    "powershell",
    "cmd",
    "bash",
    "sh",
    "zsh",
    "fish",
    "nu",
    "elvish",
    "xonsh",
    "dash",
    "ksh",
    "tcsh",
    "csh",
];

/// What `resurrect_auto_commands` is when it is not set.
pub const DEFAULT_AUTO_COMMANDS: &str = "claude codex agy opencode yazi ranger top htop btop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resurrect {
    Run,
    Ask,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResurrectPolicy {
    pub auto: Vec<String>,
    pub ignored: Vec<String>,
}

impl Default for ResurrectPolicy {
    fn default() -> Self {
        ResurrectPolicy {
            auto: parse_list(DEFAULT_AUTO_COMMANDS),
            ignored: vec![],
        }
    }
}

impl ResurrectPolicy {
    pub fn from_options(options: &Options) -> Self {
        ResurrectPolicy {
            auto: parse_list(
                options
                    .resurrect_auto_commands
                    .as_deref()
                    .unwrap_or(DEFAULT_AUTO_COMMANDS),
            ),
            ignored: parse_list(options.resurrect_ignored_commands.as_deref().unwrap_or("")),
        }
    }

    pub fn decide(&self, command: &Path) -> Resurrect {
        let name = program_name(command);
        if self.ignored.contains(&name) {
            Resurrect::Ignore
        } else if self.auto.contains(&name) || SHELLS.contains(&name.as_str()) {
            Resurrect::Run
        } else {
            Resurrect::Ask
        }
    }

    /// The policy once the answer for a program is remembered: it moves to one list, out of the
    /// other.
    pub fn remember(&self, command: &Path, run: bool) -> ResurrectPolicy {
        let name = program_name(command);
        let mut policy = self.clone();
        policy.auto.retain(|n| *n != name);
        policy.ignored.retain(|n| *n != name);
        if run {
            policy.auto.push(name);
        } else {
            policy.ignored.push(name);
        }
        policy
    }

    /// The two options, as KDL for the config file.
    pub fn to_kdl(&self) -> String {
        let quoted = |names: &[String]| ::kdl::KdlValue::String(names.join(" ")).to_string();
        format!(
            "resurrect_auto_commands {}\nresurrect_ignored_commands {}\n",
            quoted(&self.auto),
            quoted(&self.ignored)
        )
    }
}

/// A list option: names separated by spaces or commas, case ignored.
pub fn parse_list(text: &str) -> Vec<String> {
    let mut names: Vec<String> = vec![];
    for name in text.split(|c: char| c.is_whitespace() || c == ',') {
        let name = name.trim().to_lowercase();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// A program's name, as the lists have it: `C:\bin\btop.exe` is `btop`, and so is `/usr/bin/btop`
/// (and Claude Code's executable, renamed aside by its updater, `claude.exe.old.123`, `claude`).
pub fn program_name(command: &Path) -> String {
    let file = command
        .to_string_lossy()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let file = file
        .strip_suffix(".exe")
        .or_else(|| file.strip_suffix(".cmd"))
        .or_else(|| file.strip_suffix(".bat"))
        .or_else(|| file.strip_suffix(".com"))
        .map(str::to_owned)
        .unwrap_or(file);
    match file.split_once(".exe.") {
        Some((stem, _)) => stem.to_owned(),
        None => file,
    }
}

fn apply_to_run(run: &mut Option<Run>, policy: &ResurrectPolicy, asked: &mut Vec<RunCommand>) {
    let Some(Run::Command(command)) = run else {
        return;
    };
    match policy.decide(&command.command) {
        Resurrect::Run => command.hold_on_start = false,
        Resurrect::Ask => {
            command.hold_on_start = true;
            asked.push(command.clone());
        },
        // (a shell, in the folder the command ran in)
        Resurrect::Ignore => *run = command.cwd.clone().map(Run::Cwd),
    }
}

fn apply_to_tiled(
    pane: &mut TiledPaneLayout,
    policy: &ResurrectPolicy,
    asked: &mut Vec<RunCommand>,
) {
    apply_to_run(&mut pane.run, policy, asked);
    for child in pane.children.iter_mut() {
        apply_to_tiled(child, policy, asked);
    }
}

impl Layout {
    /// Runs, holds or drops the commands of a resurrected session's panes (see the module), and
    /// gives the commands it holds to ask about.
    pub fn apply_resurrect_policy(&mut self, policy: &ResurrectPolicy) -> Vec<RunCommand> {
        let mut asked = vec![];
        for (_name, tiled, floating) in self.tabs.iter_mut() {
            apply_to_tiled(tiled, policy, &mut asked);
            for pane in floating.iter_mut() {
                apply_to_run(&mut pane.run, policy, &mut asked);
            }
        }
        asked
    }
}

/// The commands a resurrected session is asking about, and the policy their answers are
/// remembered in. (One session per server process: this is the server's.)
static ASKING: Mutex<Option<(ResurrectPolicy, Vec<RunCommand>)>> = Mutex::new(None);

fn same_command(a: &RunCommand, b: &RunCommand) -> bool {
    a.command == b.command && a.args == b.args
}

/// Starts asking about these commands (from [`Layout::apply_resurrect_policy`]).
pub fn ask_about(policy: ResurrectPolicy, commands: Vec<RunCommand>) {
    *ASKING.lock().unwrap() = Some((policy, commands));
}

/// Whether a held pane's command is one a resurrected session asks about: its banner then
/// offers to remember the answer.
pub fn is_asking_about(command: &RunCommand) -> bool {
    ASKING
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|(_, commands)| commands.iter().any(|c| same_command(c, command)))
}

/// The answer for a command asked about: it is asked no more, and if it is to be remembered,
/// gives the two options to save in the config file.
pub fn answer(command: &RunCommand, run: bool, remember: bool) -> Option<String> {
    let mut asking = ASKING.lock().unwrap();
    let (policy, commands) = asking.as_mut()?;
    let index = commands.iter().position(|c| same_command(c, command))?;
    commands.remove(index);
    if !remember {
        return None;
    }
    *policy = policy.remember(&command.command, run);
    // (the program's other panes go the same way, unasked next time)
    commands.retain(|c| program_name(&c.command) != program_name(&command.command));
    Some(policy.to_kdl())
}

/// Whether a layout is a saved session's, being resurrected (see
/// `consts::session_layout_cache_file_name`).
pub fn is_resurrection_layout(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .is_some_and(|name| name == "session-layout.kdl")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn programs_are_named_without_folder_or_extension() {
        assert_eq!(program_name(Path::new("C:\\bin\\btop.exe")), "btop");
        assert_eq!(program_name(Path::new("/usr/bin/htop")), "htop");
        assert_eq!(program_name(Path::new("Yazi.EXE")), "yazi");
        assert_eq!(
            program_name(Path::new(
                "C:\\Users\\me\\.local\\bin\\claude.exe.old.17973.8580"
            )),
            "claude"
        );
        assert_eq!(program_name(Path::new("npm.cmd")), "npm");
    }

    #[test]
    fn agents_and_safe_tools_run_and_others_ask() {
        let policy = ResurrectPolicy::default();
        assert_eq!(
            policy.decide(Path::new("C:\\bin\\claude.exe")),
            Resurrect::Run
        );
        assert_eq!(policy.decide(Path::new("agy")), Resurrect::Run);
        assert_eq!(policy.decide(Path::new("/usr/bin/htop")), Resurrect::Run);
        assert_eq!(policy.decide(Path::new("yazi.exe")), Resurrect::Run);
        assert_eq!(policy.decide(Path::new("cargo")), Resurrect::Ask);
        assert_eq!(policy.decide(Path::new("node.exe")), Resurrect::Ask);
        assert_eq!(
            policy.decide(Path::new("C:\\Program Files\\Git\\bin\\bash.exe")),
            Resurrect::Run
        );
        assert_eq!(policy.decide(Path::new("pwsh.exe")), Resurrect::Run);
    }

    #[test]
    fn options_replace_the_defaults() {
        let options = Options {
            resurrect_auto_commands: Some("htop, Vim".to_owned()),
            resurrect_ignored_commands: Some("cargo npm".to_owned()),
            ..Default::default()
        };
        let policy = ResurrectPolicy::from_options(&options);
        assert_eq!(policy.auto, vec!["htop", "vim"]);
        assert_eq!(policy.decide(Path::new("vim")), Resurrect::Run);
        assert_eq!(policy.decide(Path::new("claude")), Resurrect::Ask);
        assert_eq!(policy.decide(Path::new("npm.cmd")), Resurrect::Ignore);
    }

    #[test]
    fn an_answer_is_remembered_in_one_list() {
        let policy = ResurrectPolicy::default()
            .remember(Path::new("C:\\bin\\cargo.exe"), false)
            .remember(Path::new("btop"), false);
        assert_eq!(policy.decide(Path::new("cargo")), Resurrect::Ignore);
        assert_eq!(policy.decide(Path::new("btop")), Resurrect::Ignore);
        assert!(!policy.auto.contains(&"btop".to_owned()));
        let policy = policy.remember(Path::new("cargo"), true);
        assert_eq!(policy.decide(Path::new("cargo")), Resurrect::Run);
        assert_eq!(
            policy.to_kdl(),
            "resurrect_auto_commands \"claude codex agy opencode yazi ranger top htop cargo\"\nresurrect_ignored_commands \"btop\"\n"
        );
    }

    #[test]
    fn a_resurrected_layout_runs_holds_or_drops_each_command() {
        let command = |name: &str| {
            Some(Run::Command(RunCommand {
                command: PathBuf::from(name),
                cwd: Some(PathBuf::from("/src")),
                hold_on_start: true,
                ..Default::default()
            }))
        };
        let mut tiled = TiledPaneLayout::default();
        tiled.children = vec![
            TiledPaneLayout {
                run: command("htop"),
                ..Default::default()
            },
            TiledPaneLayout {
                run: command("cargo"),
                ..Default::default()
            },
            TiledPaneLayout {
                run: command("make"),
                ..Default::default()
            },
        ];
        let mut layout = Layout {
            tabs: vec![(None, tiled, vec![])],
            ..Default::default()
        };
        let policy = ResurrectPolicy {
            auto: vec!["htop".to_owned()],
            ignored: vec!["make".to_owned()],
        };
        let asked = layout.apply_resurrect_policy(&policy);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].command, PathBuf::from("cargo"));
        let panes = &layout.tabs[0].1.children;
        assert!(matches!(&panes[0].run, Some(Run::Command(c)) if !c.hold_on_start));
        assert!(matches!(&panes[1].run, Some(Run::Command(c)) if c.hold_on_start));
        assert_eq!(panes[2].run, Some(Run::Cwd(PathBuf::from("/src"))));
    }

    #[test]
    fn an_answer_is_asked_once_and_remembered_if_wanted() {
        let command = |name: &str, arg: &str| RunCommand {
            command: PathBuf::from(name),
            args: vec![arg.to_owned()],
            hold_on_start: true,
            ..Default::default()
        };
        ask_about(
            ResurrectPolicy::default(),
            vec![
                command("cargo", "watch"),
                command("cargo", "run"),
                command("make", "all"),
            ],
        );
        // (a held pane's command differs from the layout's in more than the program and its
        // arguments)
        let held = RunCommand {
            cwd: Some(PathBuf::from("/src")),
            ..command("make", "all")
        };
        assert!(is_asking_about(&held));
        assert_eq!(answer(&held, false, false), None);
        assert!(!is_asking_about(&held));
        let saved = answer(&command("cargo", "watch"), true, true).unwrap();
        assert!(saved.starts_with("resurrect_auto_commands \"claude"));
        assert!(saved.contains(" cargo\""));
        assert!(!is_asking_about(&command("cargo", "run")));
        *ASKING.lock().unwrap() = None;
    }

    #[test]
    fn saved_session_layouts_are_told_apart() {
        assert!(is_resurrection_layout(
            "C:\\Users\\me\\AppData\\Local\\Zellij\\cache\\contract_version_1\\session_info\\abc\\session-layout.kdl"
        ));
        assert!(!is_resurrection_layout(
            "/home/me/.config/zellij/layouts/dev.kdl"
        ));
    }
}
