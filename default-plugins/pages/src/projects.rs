//! The git projects panes went to (recorded by the server, see `zellij_utils::git_projects` and
//! the `git_tracking` option): listed by "Show git projects", to open them in a new tab or an
//! editor, and see how much they changed lately.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zellij_tile::prelude::actions::Action;
use zellij_tile::prelude::*;
use zellij_utils::git_projects::{self, Changes, GitProject, FILE_NAME};
use zellij_utils::input::command::RunCommandAction;

use crate::pickers::{Item, Target};
use crate::tasks;

// tells the results of the commands run for a project apart, with the project's path
const CONTEXT_KEY: &str = "git_project";
const PART_KEY: &str = "git_project_part";

fn file() -> String {
    format!("/cache/{}", FILE_NAME)
}

pub fn load() -> Vec<GitProject> {
    git_projects::load(file().as_ref()).unwrap_or_else(|e| {
        eprintln!("{}", e);
        vec![]
    })
}

/// Forgets a project (it is listed again the next time a pane goes to it).
pub fn forget(path: &str) -> Result<Vec<GitProject>, String> {
    git_projects::update(file().as_ref(), "palette", |projects| {
        projects.retain(|p| p.path != path)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Recent,
    Name,
}

impl Sort {
    pub const ALL: [Sort; 2] = [Sort::Recent, Sort::Name];
    pub fn label(self) -> &'static str {
        match self {
            Sort::Recent => "Recently opened",
            Sort::Name => "Name",
        }
    }
    pub fn next(self) -> Sort {
        match self {
            Sort::Recent => Sort::Name,
            Sort::Name => Sort::Recent,
        }
    }
}

pub fn items(projects: &[GitProject], sort: Sort, now: u64) -> Vec<Item> {
    let mut projects = projects.to_vec();
    match sort {
        Sort::Recent => git_projects::sort_by_recent(&mut projects),
        Sort::Name => git_projects::sort_by_name(&mut projects),
    }
    projects
        .iter()
        .map(|project| Item {
            label: project.name().to_owned(),
            detail: project.path.clone(),
            badge: format!(
                "{} ago",
                tasks::format_duration(now.saturating_sub(project.last_opened))
            ),
            target: Target::Project(project.path.clone()),
            more: vec![],
        })
        .collect()
}

/// A new tab in the project, with the default shell.
pub fn open_in_tab(path: &str, name: &str) {
    let action = Action::NewTab {
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: Some(name.to_owned()),
        should_change_focus_to_new_tab: true,
        cwd: Some(PathBuf::from(path)),
        initial_panes: None,
        first_pane_unblock_condition: None,
    };
    run_action(action, BTreeMap::new());
}

/// A new tab in the project running `program` (eg. nvim or yazi), closed when it exits.
pub fn open_with(program: &str, args: &[&str], path: &str, name: &str) {
    let cwd = Some(PathBuf::from(path));
    let command = RunCommandAction {
        command: program.into(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        cwd: cwd.clone(),
        hold_on_close: false,
        ..Default::default()
    };
    let action = Action::NewTab {
        tiled_layout: None,
        floating_layouts: vec![],
        swap_tiled_layouts: None,
        swap_floating_layouts: None,
        tab_name: Some(name.to_owned()),
        should_change_focus_to_new_tab: true,
        cwd,
        initial_panes: Some(vec![CommandOrPlugin::Command(command)]),
        first_pane_unblock_condition: None,
    };
    run_action(action, BTreeMap::new());
}

/// Opens the project in VS Code (its window, not a pane). `code` is a batch file on Windows,
/// which only cmd runs.
pub fn open_in_code(path: &str) {
    let command: &[&str] = if is_windows_path(path) {
        &["cmd", "/c", "code", path]
    } else {
        &["code", path]
    };
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), path.to_owned());
    context.insert(PART_KEY.to_owned(), "code".to_owned());
    run_command_with_env_variables_and_cwd(command, BTreeMap::new(), PathBuf::from(path), context);
}

fn is_windows_path(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':')
}

/// What is known about a project, from the git commands run when its details were shown.
#[derive(Debug, Default)]
pub struct Stats {
    pub branch: Option<Result<String, String>>,
    // (time, subject)
    pub last_commit: Option<Result<Option<(u64, String)>, String>>,
    // (files, lines added, lines removed)
    pub uncommitted: Option<Result<(u64, u64, u64), String>>,
    pub email: Option<Option<String>>,
    pub log: Option<Result<String, String>>,
}

impl Stats {
    /// The changes in each of `git_projects::PERIODS`, once the log (and who the user is) is in.
    pub fn changes(&self, now: u64) -> Option<Result<Vec<(Changes, Changes)>, String>> {
        let log = self.log.as_ref()?;
        let email = self.email.as_ref()?;
        Some(match log {
            Ok(log) => Ok(git_projects::changes_by_period(log, email.as_deref(), now)),
            Err(e) => Err(e.clone()),
        })
    }
}

/// Runs the git commands that tell what `Stats` holds about the project at `path`.
pub fn start_stats(path: &str) {
    let log_args = git_projects::log_args();
    let mut log: Vec<&str> = vec!["git"];
    log.extend(log_args.iter().map(String::as_str));
    let parts: [(&str, Vec<&str>); 5] = [
        ("branch", vec!["git", "rev-parse", "--abbrev-ref", "HEAD"]),
        ("last", vec!["git", "log", "-1", "--format=%ct %s"]),
        ("diff", vec!["git", "diff", "HEAD", "--shortstat"]),
        ("email", vec!["git", "config", "user.email"]),
        ("log", log),
    ];
    for (part, command) in parts {
        let mut context = BTreeMap::new();
        context.insert(CONTEXT_KEY.to_owned(), path.to_owned());
        context.insert(PART_KEY.to_owned(), part.to_owned());
        run_command_with_env_variables_and_cwd(
            &command,
            BTreeMap::new(),
            PathBuf::from(path),
            context,
        );
    }
}

/// What a command run for a project came to.
pub enum Outcome {
    Stats,
    // opening it in VS Code failed
    CodeFailed(String),
}

/// Folds the result of a command run by `start_stats` (or `open_in_code`) into `stats`, if it is
/// one.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
    stats: &mut BTreeMap<String, Stats>,
) -> Option<Outcome> {
    let path = context.get(CONTEXT_KEY)?;
    let part = context.get(PART_KEY)?;
    let ok = exit_code == Some(0);
    let stdout = String::from_utf8_lossy(stdout);
    let error = || {
        let stderr = String::from_utf8_lossy(stderr);
        let first = stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        match first.trim() {
            "" => format!("git exited with {:?}", exit_code),
            line => line.to_owned(),
        }
    };
    if part == "code" {
        return Some(if ok {
            Outcome::Stats
        } else {
            Outcome::CodeFailed(format!("could not open VS Code: {}", error()))
        });
    }
    let entry = stats.entry(path.clone()).or_default();
    match part.as_str() {
        "branch" => {
            entry.branch = Some(if ok {
                Ok(stdout.trim().to_owned())
            } else {
                Err(error())
            })
        },
        "last" => {
            entry.last_commit = Some(if ok {
                Ok(stdout
                    .trim()
                    .split_once(' ')
                    .and_then(|(time, subject)| Some((time.parse().ok()?, subject.to_owned()))))
            } else {
                // eg. no commits yet
                Ok(None)
            })
        },
        "diff" => {
            entry.uncommitted = Some(if ok {
                Ok(git_projects::parse_shortstat(&stdout))
            } else {
                Err(error())
            })
        },
        // (not set: changes are not told apart by author)
        "email" => entry.email = Some(Some(stdout.trim().to_owned()).filter(|e| !e.is_empty())),
        "log" => {
            entry.log = Some(if ok {
                Ok(stdout.into_owned())
            } else {
                Err(error())
            })
        },
        _ => return None,
    }
    Some(Outcome::Stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_are_listed_by_recent_or_name() {
        let project = |path: &str, last_opened| GitProject {
            path: path.to_owned(),
            last_opened,
            times_opened: 1,
        };
        let projects = vec![
            project("/src/beta", 900),
            project("/src/Alpha", 400),
            project("/src/gamma", 1000),
        ];
        let labels = |sort| {
            items(&projects, sort, 1000)
                .into_iter()
                .map(|item| (item.label, item.badge))
                .collect::<Vec<_>>()
        };
        let row = |label: &str, badge: &str| (label.to_owned(), badge.to_owned());
        assert_eq!(
            labels(Sort::Recent),
            [
                row("gamma", "0s ago"),
                row("beta", "1m ago"),
                row("Alpha", "10m ago")
            ]
        );
        assert_eq!(
            labels(Sort::Name),
            [
                row("Alpha", "10m ago"),
                row("beta", "1m ago"),
                row("gamma", "0s ago")
            ]
        );
    }

    #[test]
    fn results_are_folded_into_the_stats() {
        let mut stats = BTreeMap::new();
        let context = |part: &str| {
            let mut context = BTreeMap::new();
            context.insert(CONTEXT_KEY.to_owned(), "/src/app".to_owned());
            context.insert(PART_KEY.to_owned(), part.to_owned());
            context
        };
        assert!(handle_result(Some(0), b"x", b"", &BTreeMap::new(), &mut stats).is_none());
        handle_result(Some(0), b"main\n", b"", &context("branch"), &mut stats);
        handle_result(Some(0), b"100 Fix it\n", b"", &context("last"), &mut stats);
        handle_result(
            Some(128),
            b"",
            b"fatal: bad revision 'HEAD'\n",
            &context("diff"),
            &mut stats,
        );
        handle_result(Some(1), b"", b"", &context("email"), &mut stats);
        let project = &stats["/src/app"];
        assert_eq!(project.branch, Some(Ok("main".to_owned())));
        assert_eq!(
            project.last_commit,
            Some(Ok(Some((100, "Fix it".to_owned()))))
        );
        assert_eq!(
            project.uncommitted,
            Some(Err("fatal: bad revision 'HEAD'".to_owned()))
        );
        assert_eq!(project.email, Some(None));
        assert!(project.changes(0).is_none());
        handle_result(
            Some(0),
            b"@@commit 100 a@b.c\n\n3\t1\tf\n",
            b"",
            &context("log"),
            &mut stats,
        );
        let changes = stats["/src/app"].changes(200).unwrap().unwrap();
        assert_eq!(changes[0].0.added, 3);
    }
}
