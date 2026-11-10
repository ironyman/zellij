//! The git projects the panes of every session went to, most recently opened first: listed by
//! the command palette's "Show git projects" page.
//!
//! The server records a project each time the working directory of a pane changes to a folder
//! in a git repository (see the `git_tracking` option). Projects are shared through a file in
//! the cache directory (see `FILE_NAME`), which the sessions update and the palette reads.

use std::path::{Component, Path, PathBuf};

use kdl::{KdlDocument, KdlValue};

/// The file projects are shared through. It is in the command palette's plugin cache folder (the
/// palette sees that folder as `/cache`, the server finds it with `cache_file_path`).
pub const FILE_NAME: &str = "git_projects.kdl";

/// How many projects are remembered: the ones opened least recently are forgotten first.
pub const MAX_PROJECTS: usize = 500;

/// Where the server finds `FILE_NAME`, given the cache directory (`ZELLIJ_CACHE_DIR`): in the
/// plugin cache folder of `zellij:command-palette` (see `make_plugin_url_path_safe`).
pub fn cache_file_path(cache_dir: &Path) -> PathBuf {
    cache_dir
        .join("zellij_command-palette")
        .join("plugin_cache")
        .join(FILE_NAME)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GitProject {
    // the root of the work tree, as the system sees it
    pub path: String,
    // seconds since the epoch, UTC
    pub last_opened: u64,
    // how many times a pane went to it (from outside of it)
    pub times_opened: u64,
}

impl GitProject {
    /// The name of its folder.
    pub fn name(&self) -> &str {
        self.path
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.path)
    }
}

/// The root of the git work tree `dir` is in, if it is in one: the closest folder up from it
/// that has a `.git` folder (or file, for worktrees and submodules).
pub fn find_root(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(normalize)
}

/// `path` written one way, so that a project is recorded once: without a trailing separator,
/// and on Windows with backslashes and an upper case drive letter.
pub fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let prefix = prefix.as_os_str().to_string_lossy();
                normalized.push(match prefix.as_bytes() {
                    [letter, b':'] => format!("{}:", (*letter as char).to_ascii_uppercase()),
                    _ => prefix.into_owned(),
                });
            },
            Component::CurDir => {},
            component => normalized.push(component),
        }
    }
    normalized
}

/// Records that a pane went to the project at `root` at `now`.
pub fn opened(projects: &mut Vec<GitProject>, root: &str, now: u64) {
    match projects.iter_mut().find(|p| p.path == root) {
        Some(project) => {
            project.last_opened = now;
            project.times_opened += 1;
        },
        None => projects.push(GitProject {
            path: root.to_owned(),
            last_opened: now,
            times_opened: 1,
        }),
    }
    sort_by_recent(projects);
    projects.truncate(MAX_PROJECTS);
}

/// Most recently opened first.
pub fn sort_by_recent(projects: &mut [GitProject]) {
    projects.sort_by(|a, b| {
        b.last_opened
            .cmp(&a.last_opened)
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// By the name of their folder, then their path.
pub fn sort_by_name(projects: &mut [GitProject]) {
    projects.sort_by(|a, b| {
        a.name()
            .to_lowercase()
            .cmp(&b.name().to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
}

pub fn to_kdl(projects: &[GitProject]) -> String {
    let mut kdl = String::from("// git projects recorded by Zellij, see the git_tracking option\n");
    for project in projects {
        kdl.push_str(&format!(
            "project {} last_opened={} times_opened={}\n",
            KdlValue::String(project.path.clone()),
            project.last_opened,
            project.times_opened
        ));
    }
    kdl
}

pub fn from_kdl(kdl: &str) -> Result<Vec<GitProject>, String> {
    let document: KdlDocument = kdl.parse().map_err(|e| format!("{}", e))?;
    let mut projects = vec![];
    for node in document.nodes() {
        if node.name().value() != "project" {
            continue;
        }
        let Some(path) = node
            .entries()
            .iter()
            .find(|entry| entry.name().is_none())
            .and_then(|entry| entry.value().as_string())
        else {
            continue;
        };
        let number = |name: &str| {
            node.get(name)
                .and_then(|entry| entry.value().as_i64())
                .map(|n| n.max(0) as u64)
                .unwrap_or(0)
        };
        projects.push(GitProject {
            path: path.to_owned(),
            last_opened: number("last_opened"),
            times_opened: number("times_opened"),
        });
    }
    Ok(projects)
}

/// Reads the projects in `file` (none if it does not exist yet).
pub fn load(file: &Path) -> Result<Vec<GitProject>, String> {
    match std::fs::read_to_string(file) {
        Ok(contents) => from_kdl(&contents).map_err(|e| {
            format!(
                "the git projects file ({}) has an error: {}",
                file.display(),
                e
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(format!(
            "failed to read the git projects file ({}): {}",
            file.display(),
            e
        )),
    }
}

/// Changes the projects as they are in `file` (every session changes them), returning them as
/// saved. `temporary_suffix` tells apart the temporary files of the writers (eg. the process id).
pub fn update(
    file: &Path,
    temporary_suffix: &str,
    change: impl FnOnce(&mut Vec<GitProject>),
) -> Result<Vec<GitProject>, String> {
    let mut projects = load(file)?;
    change(&mut projects);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut temporary = file.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", temporary_suffix));
    std::fs::write(&temporary, to_kdl(&projects))
        .and_then(|_| std::fs::rename(&temporary, file))
        .map_err(|e| format!("failed to save the git projects: {}", e))?;
    Ok(projects)
}

/// Lines changed and commits made in a period, from `git log --numstat` (see `LOG_ARGS`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changes {
    pub commits: u64,
    pub added: u64,
    pub removed: u64,
}

impl Changes {
    fn add(&mut self, commit: &Changes) {
        self.commits += 1;
        self.added += commit.added;
        self.removed += commit.removed;
    }
}

/// The periods the details of a project add up changes over: (label, seconds).
pub const PERIODS: &[(&str, u64)] = &[
    ("24 hours", 24 * 60 * 60),
    ("7 days", 7 * 24 * 60 * 60),
    ("30 days", 30 * 24 * 60 * 60),
    ("90 days", 90 * 24 * 60 * 60),
];

/// The arguments of the `git` command whose output `changes_by_period` reads: the commits of the
/// longest period (merges left out, their changes are in the commits merged), each a line with a
/// marker, its time and the author's email, then a line per file changed.
pub fn log_args() -> Vec<String> {
    let longest = PERIODS
        .iter()
        .map(|(_, seconds)| *seconds)
        .max()
        .unwrap_or(0);
    vec![
        "log".to_owned(),
        "--all".to_owned(),
        "--no-merges".to_owned(),
        format!("--since={}.seconds.ago", longest),
        "--numstat".to_owned(),
        "--format=@@commit %ct %ae".to_owned(),
    ]
}

/// The changes in each of `PERIODS` before `now`: of everyone, and of the author `email` if
/// known. Binary files (counted as `-`) add nothing.
pub fn changes_by_period(log: &str, email: Option<&str>, now: u64) -> Vec<(Changes, Changes)> {
    let mut totals = vec![(Changes::default(), Changes::default()); PERIODS.len()];
    let mut commits: Vec<(u64, bool, Changes)> = vec![];
    for line in log.lines() {
        if let Some(header) = line.strip_prefix("@@commit ") {
            let mut parts = header.splitn(2, ' ');
            let time = parts.next().and_then(|t| t.parse().ok()).unwrap_or(0);
            let author = parts.next().unwrap_or("").trim();
            let mine = email.map_or(false, |email| author.eq_ignore_ascii_case(email.trim()));
            commits.push((time, mine, Changes::default()));
            continue;
        }
        let mut fields = line.split('\t');
        let (Some(added), Some(removed), Some(_)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Some((_, _, changes)) = commits.last_mut() {
            changes.added += added.parse().unwrap_or(0);
            changes.removed += removed.parse().unwrap_or(0);
        }
    }
    for (time, mine, changes) in commits {
        for ((_, seconds), (all, own)) in PERIODS.iter().zip(totals.iter_mut()) {
            if time + seconds >= now {
                all.add(&changes);
                if mine {
                    own.add(&changes);
                }
            }
        }
    }
    totals
}

/// Uncommitted changes, from `git diff HEAD --shortstat`: (files, lines added, lines removed).
pub fn parse_shortstat(output: &str) -> (u64, u64, u64) {
    let mut stat = (0, 0, 0);
    for part in output.trim().split(',') {
        let mut words = part.split_whitespace();
        let Some(count) = words.next().and_then(|n| n.parse().ok()) else {
            continue;
        };
        match words.next() {
            Some(word) if word.starts_with("file") => stat.0 = count,
            Some(word) if word.starts_with("insertion") => stat.1 = count,
            Some(word) if word.starts_with("deletion") => stat.2 = count,
            _ => {},
        }
    }
    stat
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(path: &str, last_opened: u64) -> GitProject {
        GitProject {
            path: path.to_owned(),
            last_opened,
            times_opened: 1,
        }
    }

    #[test]
    fn projects_survive_the_file() {
        let projects = vec![
            project("C:\\Users\\me\\source\\repos\\zellij", 200),
            project("/home/me/my \"repo\"", 100),
        ];
        assert_eq!(from_kdl(&to_kdl(&projects)).unwrap(), projects);
        assert_eq!(from_kdl("").unwrap(), vec![]);
        assert!(from_kdl("project {").is_err());
    }

    #[test]
    fn opening_moves_a_project_first() {
        let mut projects = vec![project("/a", 200), project("/b", 100)];
        opened(&mut projects, "/b", 300);
        opened(&mut projects, "/c", 250);
        let paths: Vec<_> = projects
            .iter()
            .map(|p| (p.path.as_str(), p.times_opened))
            .collect();
        assert_eq!(paths, [("/b", 2), ("/c", 1), ("/a", 1)]);
        sort_by_name(&mut projects);
        assert_eq!(projects[0].name(), "a");
    }

    #[test]
    fn projects_are_named_after_their_folder() {
        assert_eq!(project("C:\\src\\zellij", 0).name(), "zellij");
        assert_eq!(project("/home/me/app/", 0).name(), "app");
        assert_eq!(project("/", 0).name(), "/");
    }

    #[test]
    fn the_root_is_the_closest_folder_with_git() {
        let dir = std::env::temp_dir().join(format!("zellij-git-projects-{}", std::process::id()));
        let nested = dir.join("repo").join("src").join("deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(dir.join("repo").join(".git")).unwrap();
        assert_eq!(find_root(&nested), Some(normalize(&dir.join("repo"))));
        assert_eq!(
            find_root(&dir.join("repo")),
            Some(normalize(&dir.join("repo")))
        );
        // a worktree has a .git file
        let worktree = dir.join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(worktree.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(find_root(&worktree), Some(normalize(&worktree)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_are_normalized() {
        assert_eq!(
            normalize(Path::new("/home/me/repo/")),
            PathBuf::from("/home/me/repo")
        );
        if cfg!(windows) {
            assert_eq!(
                normalize(Path::new("c:/Users/me/repo")),
                PathBuf::from("C:\\Users\\me\\repo")
            );
        }
    }

    #[test]
    fn changes_are_added_up_by_period() {
        let day = 24 * 60 * 60;
        let now = 100 * day;
        let log = format!(
            "@@commit {} me@example.com\n\n10\t2\tsrc/a.rs\n-\t-\timage.png\n\
             @@commit {} other@example.com\n\n5\t5\tsrc/b.rs\n\
             @@commit {} Me@Example.com\n\n1\t0\tREADME.md\n",
            now - 60,
            now - 3 * day,
            now - 20 * day
        );
        let changes = changes_by_period(&log, Some("me@example.com"), now);
        let change = |commits, added, removed| Changes {
            commits,
            added,
            removed,
        };
        assert_eq!(changes[0], (change(1, 10, 2), change(1, 10, 2)));
        assert_eq!(changes[1], (change(2, 15, 7), change(1, 10, 2)));
        assert_eq!(changes[2], (change(3, 16, 7), change(2, 11, 2)));
        assert_eq!(changes[3], changes[2]);
        let anyone = changes_by_period(&log, None, now);
        assert_eq!(anyone[2].1, Changes::default());
    }

    #[test]
    fn shortstat_is_parsed() {
        assert_eq!(
            parse_shortstat(" 3 files changed, 25 insertions(+), 4 deletions(-)\n"),
            (3, 25, 4)
        );
        assert_eq!(parse_shortstat(" 1 file changed, 1 deletion(-)"), (1, 0, 1));
        assert_eq!(parse_shortstat(""), (0, 0, 0));
    }
}
