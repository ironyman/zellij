//! The AI agents the new tab button's menu can open in a new tab (Claude Code, Codex, OpenCode
//! and Antigravity), and finding where they are installed.
//!
//! Each has an option with its command (eg. `claude_command`): unset until Zellij looks for it,
//! "" when it isn't installed (the menu leaves it out), otherwise the program to run.

use crate::input::options::Options;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum AiAgent {
    Claude,
    Codex,
    OpenCode,
    Antigravity,
}

/// Where a known install location is
#[derive(Copy, Clone, Debug)]
enum Base {
    /// The home folder
    Home,
    /// %APPDATA% (Windows)
    AppData,
    /// %LOCALAPPDATA% (Windows)
    LocalAppData,
    /// An absolute folder
    Root,
}

impl AiAgent {
    pub const ALL: [AiAgent; 4] = [
        AiAgent::Claude,
        AiAgent::Codex,
        AiAgent::OpenCode,
        AiAgent::Antigravity,
    ];
    /// Its name in the `NewAgentTab` action
    pub fn name(&self) -> &'static str {
        match self {
            AiAgent::Claude => "claude",
            AiAgent::Codex => "codex",
            AiAgent::OpenCode => "opencode",
            AiAgent::Antigravity => "antigravity",
        }
    }
    pub fn from_name(name: &str) -> Option<AiAgent> {
        AiAgent::ALL
            .into_iter()
            .find(|agent| agent.name().eq_ignore_ascii_case(name))
    }
    /// The name of the tab it opens in
    pub fn label(&self) -> &'static str {
        match self {
            AiAgent::Claude => "Claude",
            AiAgent::Codex => "Codex",
            AiAgent::OpenCode => "OpenCode",
            AiAgent::Antigravity => "Antigravity",
        }
    }
    /// The name of its program
    pub fn program(&self) -> &'static str {
        match self {
            AiAgent::Claude => "claude",
            AiAgent::Codex => "codex",
            AiAgent::OpenCode => "opencode",
            AiAgent::Antigravity => "agy",
        }
    }
    /// The names it gives itself in the program status it reports to the terminal (the `app` of
    /// OSC 7501, eg. Claude Code's "claude-code"): how a pane is known to run it.
    pub fn status_apps(&self) -> &'static [&'static str] {
        match self {
            AiAgent::Claude => &["claude-code", "claude"],
            AiAgent::Codex => &["codex"],
            AiAgent::OpenCode => &["opencode"],
            AiAgent::Antigravity => &["antigravity", "agy"],
        }
    }
    /// The agent that reports its program status as `app`, if it is one of them
    pub fn from_status_app(app: &str) -> Option<AiAgent> {
        AiAgent::ALL.into_iter().find(|agent| {
            agent
                .status_apps()
                .iter()
                .any(|name| name.eq_ignore_ascii_case(app))
        })
    }
    /// Whether it reports "done" when it finishes a turn (OpenCode goes back to idle instead): if
    /// it does, going from working to idle without it means it was interrupted.
    pub fn reports_done(&self) -> bool {
        matches!(self, AiAgent::Claude | AiAgent::Antigravity)
    }
    /// Whether Zellij can read how much of its subscription's usage limits is used (the `ai`
    /// meters, see `agent_usage`)
    pub fn has_usage(&self) -> bool {
        matches!(self, AiAgent::Claude | AiAgent::Antigravity)
    }
    /// The option with its command
    pub fn option_name(&self) -> &'static str {
        match self {
            AiAgent::Claude => "claude_command",
            AiAgent::Codex => "codex_command",
            AiAgent::OpenCode => "opencode_command",
            AiAgent::Antigravity => "antigravity_command",
        }
    }
    pub fn command_in<'a>(&self, options: &'a Options) -> Option<&'a String> {
        match self {
            AiAgent::Claude => options.claude_command.as_ref(),
            AiAgent::Codex => options.codex_command.as_ref(),
            AiAgent::OpenCode => options.opencode_command.as_ref(),
            AiAgent::Antigravity => options.antigravity_command.as_ref(),
        }
    }
    pub fn set_in(&self, options: &mut Options, command: Option<String>) {
        match self {
            AiAgent::Claude => options.claude_command = command,
            AiAgent::Codex => options.codex_command = command,
            AiAgent::OpenCode => options.opencode_command = command,
            AiAgent::Antigravity => options.antigravity_command = command,
        }
    }
    /// The folders it is usually installed in (besides the PATH)
    fn known_folders(&self, windows: bool) -> &'static [(Base, &'static str)] {
        use Base::*;
        match (self, windows) {
            (AiAgent::Claude, true) => &[
                (Home, ".local/bin"),
                (Home, ".claude/local"),
                (AppData, "npm"),
                (Home, ".bun/bin"),
            ],
            (AiAgent::Claude, false) => &[
                (Home, ".local/bin"),
                (Home, ".claude/local"),
                (Home, ".npm-global/bin"),
                (Home, ".bun/bin"),
                (Root, "/opt/homebrew/bin"),
                (Root, "/usr/local/bin"),
            ],
            (AiAgent::Codex, true) => &[
                (AppData, "npm"),
                (Home, ".local/bin"),
                (Home, ".bun/bin"),
                (Home, ".cargo/bin"),
            ],
            (AiAgent::Codex, false) => &[
                (Home, ".local/bin"),
                (Home, ".npm-global/bin"),
                (Home, ".bun/bin"),
                (Home, ".cargo/bin"),
                (Root, "/opt/homebrew/bin"),
                (Root, "/usr/local/bin"),
            ],
            (AiAgent::OpenCode, true) => &[
                (Home, ".opencode/bin"),
                (AppData, "npm"),
                (Home, "scoop/shims"),
                (Home, ".bun/bin"),
                (Home, ".local/bin"),
            ],
            (AiAgent::OpenCode, false) => &[
                (Home, ".opencode/bin"),
                (Home, ".local/bin"),
                (Home, ".bun/bin"),
                (Home, ".npm-global/bin"),
                (Root, "/opt/homebrew/bin"),
                (Root, "/usr/local/bin"),
            ],
            (AiAgent::Antigravity, true) => &[(LocalAppData, "agy/bin"), (Home, ".local/bin")],
            (AiAgent::Antigravity, false) => &[
                (Home, ".local/bin"),
                (Root, "/opt/homebrew/bin"),
                (Root, "/usr/local/bin"),
            ],
        }
    }
}

/// What finding the agents looks at
#[derive(Clone, Debug, Default)]
pub struct DetectEnv {
    pub windows: bool,
    pub path: Option<OsString>,
    /// The extensions of programs on Windows (PATHEXT), eg. ".EXE"
    pub path_extensions: Vec<String>,
    pub home: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
}

impl DetectEnv {
    pub fn current() -> DetectEnv {
        let windows = cfg!(windows);
        let path_extensions = std::env::var("PATHEXT")
            .ok()
            .filter(|_| windows)
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned());
        DetectEnv {
            windows,
            path: std::env::var_os("PATH"),
            path_extensions: path_extensions
                .split(';')
                .map(|ext| ext.trim().to_owned())
                .filter(|ext| !ext.is_empty())
                .collect(),
            home: directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()),
            app_data: std::env::var_os("APPDATA").map(PathBuf::from),
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        }
    }
    fn base(&self, base: Base) -> Option<PathBuf> {
        match base {
            Base::Home => self.home.clone(),
            Base::AppData => self.app_data.clone(),
            Base::LocalAppData => self.local_app_data.clone(),
            Base::Root => Some(PathBuf::new()),
        }
    }
    fn path_folders(&self) -> Vec<PathBuf> {
        let separator = if self.windows { ';' } else { ':' };
        self.path
            .as_ref()
            .map(|path| {
                path.to_string_lossy()
                    .split(separator)
                    .map(|folder| folder.trim().trim_matches('"'))
                    .filter(|folder| !folder.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    }
    /// The program `program` in `folder`: on Windows with one of the program extensions (npm
    /// puts an extensionless shell script next to the .cmd, which Windows can't run)
    fn program_in(
        &self,
        folder: &Path,
        program: &str,
        is_file: &dyn Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        if self.windows {
            self.path_extensions
                .iter()
                .map(|ext| folder.join(format!("{}{}", program, ext.to_lowercase())))
                .find(|candidate| is_file(candidate))
        } else {
            Some(folder.join(program)).filter(|candidate| is_file(candidate))
        }
    }
}

/// Where `agent` is installed: on the PATH, or in one of the folders it usually is in
pub fn detect(agent: AiAgent, env: &DetectEnv, is_file: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let program = agent.program();
    env.path_folders()
        .iter()
        .find_map(|folder| env.program_in(folder, program, is_file))
        .or_else(|| {
            agent
                .known_folders(env.windows)
                .iter()
                .filter_map(|(base, folder)| {
                    // (one part at a time, for the separators of the platform)
                    let base = match base {
                        Base::Root if folder.starts_with('/') => PathBuf::from("/"),
                        _ => env.base(*base)?,
                    };
                    Some(
                        folder
                            .split('/')
                            .filter(|part| !part.is_empty())
                            .fold(base, |path, part| path.join(part)),
                    )
                })
                .find_map(|folder| env.program_in(&folder, program, is_file))
        })
}

/// The commands of `agents`: where each is installed, or "" if it isn't
pub fn detected_commands(
    agents: &[AiAgent],
    env: &DetectEnv,
    is_file: &dyn Fn(&Path) -> bool,
) -> Vec<(AiAgent, String)> {
    agents
        .iter()
        .map(|agent| {
            let command = detect(*agent, env, is_file)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            (*agent, command)
        })
        .collect()
}

/// The agents not looked for yet (their option is unset)
pub fn undetected_agents(options: &Options) -> Vec<AiAgent> {
    AiAgent::ALL
        .into_iter()
        .filter(|agent| agent.command_in(options).is_none())
        .collect()
}

/// The config that sets the options of `commands` (eg. `claude_command "C:\\...\\claude.exe"`)
pub fn commands_as_config(commands: &[(AiAgent, String)]) -> String {
    commands
        .iter()
        .map(|(agent, command)| {
            let mut node = kdl::KdlNode::new(agent.option_name());
            node.push(command.clone());
            node.to_string().trim().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The command that runs `agent` with `options`, if it is installed
pub fn command_to_run(agent: AiAgent, options: &Options) -> Option<String> {
    agent
        .command_in(options)
        .filter(|command| !command.trim().is_empty())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn unix_env(path: &str) -> DetectEnv {
        DetectEnv {
            windows: false,
            path: Some(path.into()),
            path_extensions: vec![],
            home: Some(PathBuf::from("/home/me")),
            app_data: None,
            local_app_data: None,
        }
    }

    fn windows_env(path: &str) -> DetectEnv {
        DetectEnv {
            windows: true,
            path: Some(path.into()),
            path_extensions: vec![".COM".into(), ".EXE".into(), ".BAT".into(), ".CMD".into()],
            home: Some(PathBuf::from("C:\\Users\\me")),
            app_data: Some(PathBuf::from("C:\\Users\\me\\AppData\\Roaming")),
            local_app_data: Some(PathBuf::from("C:\\Users\\me\\AppData\\Local")),
        }
    }

    fn files(paths: &[PathBuf]) -> impl Fn(&Path) -> bool {
        let paths: HashSet<PathBuf> = paths.iter().cloned().collect();
        move |path: &Path| paths.contains(path)
    }

    #[test]
    fn an_agent_on_the_path_is_found_there_first() {
        let env = unix_env("/usr/bin:/home/me/bin");
        let on_path = PathBuf::from("/home/me/bin").join("claude");
        let known = PathBuf::from("/home/me").join(".local/bin").join("claude");
        let is_file = files(&[on_path.clone(), known]);
        assert_eq!(detect(AiAgent::Claude, &env, &is_file), Some(on_path));
    }

    #[test]
    fn an_agent_not_on_the_path_is_found_where_it_is_usually_installed() {
        let env = unix_env("/usr/bin");
        let known = PathBuf::from("/home/me").join(".opencode/bin").join("opencode");
        let is_file = files(&[known.clone()]);
        assert_eq!(detect(AiAgent::OpenCode, &env, &is_file), Some(known));
        let brew = PathBuf::from("").join("/opt/homebrew/bin").join("agy");
        let is_file = files(&[brew.clone()]);
        assert_eq!(detect(AiAgent::Antigravity, &env, &is_file), Some(brew));
    }

    #[test]
    fn on_windows_only_programs_with_an_extension_are_found() {
        let env = windows_env("C:\\Windows;C:\\Users\\me\\AppData\\Roaming\\npm");
        let npm = PathBuf::from("C:\\Users\\me\\AppData\\Roaming\\npm");
        // npm installs both `codex` (a shell script) and `codex.cmd`
        let is_file = files(&[npm.join("codex"), npm.join("codex.cmd")]);
        assert_eq!(
            detect(AiAgent::Codex, &env, &is_file),
            Some(npm.join("codex.cmd"))
        );
        let agy = PathBuf::from("C:\\Users\\me\\AppData\\Local")
            .join("agy/bin")
            .join("agy.exe");
        let is_file = files(&[agy.clone()]);
        assert_eq!(detect(AiAgent::Antigravity, &env, &is_file), Some(agy));
    }

    #[test]
    fn an_agent_that_is_not_installed_gets_an_empty_command() {
        let env = unix_env("/usr/bin");
        let codex = PathBuf::from("/usr/bin").join("codex");
        let is_file = files(&[codex.clone()]);
        assert_eq!(
            detected_commands(&[AiAgent::Claude, AiAgent::Codex], &env, &is_file),
            vec![
                (AiAgent::Claude, String::new()),
                (AiAgent::Codex, codex.to_string_lossy().into_owned())
            ]
        );
    }

    #[test]
    fn only_agents_whose_option_is_unset_are_looked_for() {
        let options = Options {
            claude_command: Some("/my/claude".to_owned()),
            codex_command: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(
            undetected_agents(&options),
            vec![AiAgent::OpenCode, AiAgent::Antigravity]
        );
        assert_eq!(
            command_to_run(AiAgent::Claude, &options),
            Some("/my/claude".to_owned())
        );
        assert_eq!(command_to_run(AiAgent::Codex, &options), None);
        assert_eq!(command_to_run(AiAgent::OpenCode, &options), None);
    }

    #[test]
    fn detected_commands_become_config() {
        let config = commands_as_config(&[
            (AiAgent::Claude, "C:\\Users\\me\\.local\\bin\\claude.exe".to_owned()),
            (AiAgent::Codex, String::new()),
        ]);
        let options = Options::from_kdl(&config.parse().unwrap()).unwrap();
        assert_eq!(
            options.claude_command.as_deref(),
            Some("C:\\Users\\me\\.local\\bin\\claude.exe")
        );
        assert_eq!(options.codex_command.as_deref(), Some(""));
    }
}
