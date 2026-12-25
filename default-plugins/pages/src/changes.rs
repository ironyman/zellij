//! The "Git changes" page: the changed files of the repository the focused terminal is in (its
//! working directory), from `git status`, with the lines added and removed in each (`git diff
//! --numstat`). Docked (see docs/DOCKS.md), it follows the focused terminal from repository to
//! repository and stays up to date.
//!
//! As in herdr's changes panel, the diff of a file can open right under it (`git diff HEAD`, line
//! numbers in the gutter), and everything can be committed from the page (`git add -A`, then
//! `git commit -m`).

use std::collections::BTreeMap;
use std::path::PathBuf;

use zellij_tile::prelude::*;

use crate::pickers::{Item, Target};

/// The key of the context of the commands run for this page: the folder they ran in.
const CONTEXT_KEY: &str = "git_changes";
/// Which command it was: `root` (the repository's folder), `status`, `numstat`, `diff`, `add` or
/// `commit`.
const PART_KEY: &str = "git_changes_part";
/// The file a diff is of (relative to the repository's folder), and the commit's message.
const PATH_KEY: &str = "git_changes_path";
const MESSAGE_KEY: &str = "git_changes_message";
/// The most lines of a diff shown.
const MAX_DIFF_LINES: usize = 1500;
/// How often, at most, `git status` is run again while the page is shown (seconds).
pub const REFRESH_EVERY: u64 = 3;

/// A changed file, as `git status --porcelain` tells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    // the index and the working tree columns, eg. "M ", " M", "??", "R "
    pub xy: String,
    // relative to the repository's folder
    pub path: String,
    // what it was renamed from
    pub from: Option<String>,
}

impl Change {
    pub fn is_untracked(&self) -> bool {
        self.xy == "??"
    }
    pub fn is_deleted(&self) -> bool {
        self.xy.contains('D')
    }
    /// In words, eg. "modified, staged".
    pub fn describe(&self) -> String {
        let mut chars = self.xy.chars();
        let (index, tree) = (chars.next().unwrap_or(' '), chars.next().unwrap_or(' '));
        if self.xy == "??" {
            return "untracked".to_owned();
        }
        if matches!((index, tree), ('U', _) | (_, 'U') | ('A', 'A') | ('D', 'D')) {
            return "conflict".to_owned();
        }
        let word = |c: char| match c {
            'M' => Some("modified"),
            'A' => Some("added"),
            'D' => Some("deleted"),
            'R' => Some("renamed"),
            'C' => Some("copied"),
            'T' => Some("type changed"),
            _ => None,
        };
        match (word(index), word(tree)) {
            (Some(staged), None) => format!("{}, staged", staged),
            (None, Some(unstaged)) => unstaged.to_owned(),
            (Some(staged), Some(unstaged)) if staged == unstaged => {
                format!("{}, partly staged", staged)
            },
            (Some(staged), Some(unstaged)) => format!("{}, staged; {}", staged, unstaged),
            (None, None) => self.xy.trim().to_owned(),
        }
    }
}

/// The repository of a folder, and its changes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repo {
    // the folder `git status` ran in
    pub folder: String,
    // the repository's folder (once known)
    pub root: Option<String>,
    // eg. "main", "main...origin/main [ahead 1]"
    pub branch: Option<String>,
    pub changes: Vec<Change>,
    // why it couldn't be read, eg. "not a git repository"
    pub error: Option<String>,
    // the lines added and removed in each changed file (by its path), against HEAD
    pub stats: BTreeMap<String, (u32, u32)>,
    // the file whose diff is shown under it (its path), and the diff once read
    pub open: Option<String>,
    pub diff: Option<Vec<DiffLine>>,
    // how the last commit went, eg. "committed abc1234 Fix the build", or why it failed
    pub commit_status: Option<Result<String, String>>,
}

/// A line of a diff, as the page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    // "@@ -1,3 +1,4 @@ fn main", without the line numbers part's noise kept for the gutter
    Hunk(String),
    Added { new: u32, text: String },
    Removed { old: u32, text: String },
    Context { new: u32, text: String },
    // eg. "Binary files differ", "\ No newline at end of file"
    Note(String),
}

impl Repo {
    /// The lines added and removed in all the changed files.
    pub fn totals(&self) -> (u32, u32) {
        self.stats
            .values()
            .fold((0, 0), |(a, d), (added, removed)| (a + added, d + removed))
    }
    /// The folder the repository is in (or the one `git status` ran in, until it is known).
    pub fn root_folder(&self) -> &str {
        self.root.as_deref().unwrap_or(&self.folder)
    }
    /// The full path of a changed file.
    pub fn path_of(&self, change: &Change) -> PathBuf {
        let root = self.root.as_deref().unwrap_or(&self.folder);
        PathBuf::from(root).join(&change.path)
    }
}

/// Runs the commands that read the repository of `folder` (see `handle_result`).
pub fn start(folder: &str) {
    let parts: [(&str, &[&str]); 3] = [
        ("root", &["git", "rev-parse", "--show-toplevel"]),
        (
            "numstat",
            &[
                "git",
                "-c",
                "core.quotepath=false",
                "diff",
                "HEAD",
                "--numstat",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
            ],
        ),
        (
            "status",
            &[
                "git",
                "-c",
                "core.quotepath=false",
                "status",
                "--porcelain=v1",
                "--branch",
                "--untracked-files=all",
            ],
        ),
    ];
    for (part, command) in parts {
        let mut context = BTreeMap::new();
        context.insert(CONTEXT_KEY.to_owned(), folder.to_owned());
        context.insert(PART_KEY.to_owned(), part.to_owned());
        run_command_with_env_variables_and_cwd(
            command,
            BTreeMap::new(),
            PathBuf::from(folder),
            context,
        );
    }
}

/// Folds the result of a command run by `start` into `repo` (started again if it is about another
/// folder). `None` if it isn't one of them.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
    repo: &mut Option<Repo>,
) -> Option<()> {
    let folder = context.get(CONTEXT_KEY)?;
    let part = context.get(PART_KEY)?;
    // (what can fail without the page being in error: a repository without commits has no
    // HEAD to compare with, a diff with differences exits with 1)
    if let Some(repo) = repo.as_mut().filter(|repo| &repo.folder == folder) {
        match part.as_str() {
            "numstat" => {
                if exit_code == Some(0) {
                    repo.stats = parse_numstat(&String::from_utf8_lossy(stdout));
                }
                return Some(());
            },
            "diff" => {
                if context.get(PATH_KEY) == repo.open.as_ref() {
                    repo.diff = Some(match exit_code {
                        Some(0) | Some(1) => parse_diff(&String::from_utf8_lossy(stdout)),
                        _ => vec![DiffLine::Note(
                            first_line(stderr).unwrap_or("git diff failed").to_owned(),
                        )],
                    });
                }
                return Some(());
            },
            "add" => {
                match (exit_code, context.get(MESSAGE_KEY)) {
                    (Some(0), Some(message)) => run_git(
                        repo.root_folder(),
                        "commit",
                        &["git", "commit", "-m", message],
                        folder,
                        &[],
                    ),
                    _ => {
                        repo.commit_status = Some(Err(first_line(stderr)
                            .unwrap_or("git add failed")
                            .to_owned()))
                    },
                }
                return Some(());
            },
            "commit" => {
                repo.commit_status = Some(match exit_code {
                    Some(0) => Ok(first_line(stdout)
                        .map(|line| format!("committed: {}", line))
                        .unwrap_or_else(|| "committed".to_owned())),
                    _ => Err(first_line(stdout)
                        .filter(|_| stderr.is_empty())
                        .or(first_line(stderr))
                        .unwrap_or("git commit failed")
                        .to_owned()),
                });
                start(folder);
                return Some(());
            },
            _ => {},
        }
    }
    if matches!(part.as_str(), "numstat" | "diff" | "add" | "commit") {
        return Some(());
    }
    let repo = match repo {
        Some(repo) if &repo.folder == folder => repo,
        _ => {
            *repo = Some(Repo {
                folder: folder.clone(),
                ..Default::default()
            });
            repo.as_mut()?
        },
    };
    let stdout = String::from_utf8_lossy(stdout);
    if exit_code != Some(0) {
        let stderr = String::from_utf8_lossy(stderr);
        let message = stderr.lines().next().unwrap_or("git failed").trim();
        repo.error = Some(
            message
                .strip_prefix("fatal: ")
                .unwrap_or(message)
                .to_owned(),
        );
        return Some(());
    }
    repo.error = None;
    match part.as_str() {
        "root" => repo.root = Some(stdout.trim().to_owned()),
        "status" => {
            let (branch, changes) = parse_status(&stdout);
            repo.branch = branch;
            repo.changes = changes;
        },
        _ => {},
    }
    Some(())
}

/// Reads the diff of `path` (relative to the repository's folder `root`) for the page (see
/// `handle_result`): against HEAD, or the whole file when it is untracked.
pub fn start_diff(folder: &str, root: &str, path: &str, untracked: bool) {
    let null = "/dev/null";
    let args: Vec<&str> = if untracked {
        vec![
            "git",
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            "--",
            null,
            path,
        ]
    } else {
        vec![
            "git",
            "-c",
            "core.quotepath=false",
            "diff",
            "HEAD",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--",
            path,
        ]
    };
    run_git(root, "diff", &args, folder, &[(PATH_KEY, path)]);
}

/// Commits everything (`git add -A`, then `git commit -m message`, see `handle_result`).
pub fn commit(folder: &str, root: &str, message: &str) {
    run_git(
        root,
        "add",
        &["git", "add", "-A"],
        folder,
        &[(MESSAGE_KEY, message)],
    );
}

fn run_git(cwd: &str, part: &str, args: &[&str], folder: &str, more: &[(&str, &str)]) {
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), folder.to_owned());
    context.insert(PART_KEY.to_owned(), part.to_owned());
    for (key, value) in more {
        context.insert((*key).to_owned(), (*value).to_owned());
    }
    run_command_with_env_variables_and_cwd(args, BTreeMap::new(), PathBuf::from(cwd), context);
}

fn first_line(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes)
        .ok()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.strip_prefix("fatal: ").unwrap_or(line))
}

/// The lines added and removed in each file, from `git diff --numstat` ("-" for a binary file).
pub fn parse_numstat(output: &str) -> BTreeMap<String, (u32, u32)> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let added = parts.next()?.parse().unwrap_or(0);
            let removed = parts.next()?.parse().unwrap_or(0);
            let path = parts.next()?.trim_matches('"').to_owned();
            Some((path, (added, removed)))
        })
        .collect()
}

/// The lines of a unified diff, from its first hunk (the headers before it left out), with the
/// line numbers of each (tabs as 4 spaces).
pub fn parse_diff(output: &str) -> Vec<DiffLine> {
    let mut lines = vec![];
    let (mut old, mut new) = (0u32, 0u32);
    let mut in_hunk = false;
    for line in output.lines() {
        if lines.len() >= MAX_DIFF_LINES {
            lines.push(DiffLine::Note(
                "… (more lines: <Enter> opens the whole diff)".to_owned(),
            ));
            break;
        }
        let text = |rest: &str| rest.replace('\t', "    ");
        if let Some(rest) = line.strip_prefix("@@") {
            // "@@ -12,5 +12,7 @@ fn main"
            let mut numbers = rest.split_whitespace();
            let start = |part: Option<&str>, sign: char| {
                part.and_then(|part| part.strip_prefix(sign))
                    .and_then(|part| part.split(',').next())
                    .and_then(|part| part.parse::<u32>().ok())
                    .unwrap_or(1)
            };
            old = start(numbers.next(), '-');
            new = start(numbers.next(), '+');
            in_hunk = true;
            lines.push(DiffLine::Hunk(text(line)));
            continue;
        }
        if !in_hunk {
            if line.starts_with("Binary files") {
                lines.push(DiffLine::Note(line.to_owned()));
            }
            continue;
        }
        match line.chars().next() {
            Some('+') => {
                lines.push(DiffLine::Added {
                    new,
                    text: text(&line[1..]),
                });
                new += 1;
            },
            Some('-') => {
                lines.push(DiffLine::Removed {
                    old,
                    text: text(&line[1..]),
                });
                old += 1;
            },
            Some('\\') => lines.push(DiffLine::Note(line.to_owned())),
            Some('d') if line.starts_with("diff --git") => in_hunk = false,
            _ => {
                lines.push(DiffLine::Context {
                    new,
                    text: text(line.get(1..).unwrap_or("")),
                });
                old += 1;
                new += 1;
            },
        }
    }
    lines
}

/// A file's status as one letter (as herdr's changes panel shows it): U for a conflict, D
/// deleted, A added (or untracked), M otherwise.
pub fn letter(change: &Change) -> char {
    let xy = change.xy.as_str();
    if xy.contains('U') || xy == "AA" || xy == "DD" {
        'U'
    } else if xy.contains('D') {
        'D'
    } else if xy.contains('A') || xy == "??" {
        'A'
    } else {
        'M'
    }
}

/// The branch line and the changes in the output of `git status --porcelain=v1 --branch`.
pub fn parse_status(output: &str) -> (Option<String>, Vec<Change>) {
    let mut branch = None;
    let mut changes = vec![];
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            branch = Some(rest.trim().to_owned());
            continue;
        }
        if line.len() < 4 {
            continue;
        }
        let (xy, path) = line.split_at(2);
        let path = path[1..].trim_matches('"');
        let (from, path) = match path.split_once(" -> ") {
            Some((from, to)) => (
                Some(from.trim_matches('"').to_owned()),
                to.trim_matches('"'),
            ),
            None => (None, path),
        };
        changes.push(Change {
            xy: xy.to_owned(),
            path: path.to_owned(),
            from,
        });
    }
    (branch, changes)
}

/// The changed files whose path has all of `words` (in `git status`'s order).
pub fn matching<'a>(repo: &'a Repo, words: &[String]) -> Vec<&'a Change> {
    repo.changes
        .iter()
        .filter(|change| {
            let haystack = change.path.to_lowercase();
            words.iter().all(|word| haystack.contains(word.as_str()))
        })
        .collect()
}

/// The page's rows: one per changed file.
pub fn items(repo: &Repo, changes: &[&Change]) -> Vec<Item> {
    changes
        .iter()
        .map(|change| Item {
            // the file's name first (a docked page is narrow), its folder after what happened
            label: file_name(&change.path).to_owned(),
            detail: {
                let mut detail = change.describe();
                if let Some(from) = &change.from {
                    detail.push_str(&format!(" (from {})", from));
                }
                let folder = folder_of(&change.path);
                if !folder.is_empty() {
                    detail.push_str(&format!(" · {}", folder));
                }
                detail
            },
            badge: change.xy.trim().to_owned(),
            target: Target::Change {
                path: repo.path_of(change).display().to_string(),
                root: repo.root.clone().unwrap_or_else(|| repo.folder.clone()),
                untracked: change.is_untracked(),
                deleted: change.is_deleted(),
            },
            more: vec![],
        })
        .collect()
}

/// The diff of a changed file, in a floating pane where the user is (git pages it). (Not "near
/// the plugin": the palette is a shared plugin, which can only do that while rendering; a docked
/// palette is in the tab the user is in anyway.)
pub fn open_diff(root: &str, path: &str) {
    let command = CommandToRun {
        path: PathBuf::from("git"),
        args: vec![
            "diff".to_owned(),
            "HEAD".to_owned(),
            "--".to_owned(),
            path.to_owned(),
        ],
        cwd: Some(PathBuf::from(root)),
        border_style: None,
    };
    open_command_pane_floating(command, None, BTreeMap::new());
}

pub fn file_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}

pub fn folder_of(path: &str) -> &str {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some((folder, _)) => folder,
        None => "",
    }
}

/// A changed file in `$EDITOR`, in a floating pane where the user is.
pub fn open_file(path: &str) {
    let path = PathBuf::from(path);
    let file = match path.parent() {
        Some(folder) => FileToOpen::new(&path).with_cwd(folder.to_path_buf()),
        None => FileToOpen::new(&path),
    };
    open_file_floating(file, None, BTreeMap::new());
}

/// A file in `$EDITOR` at line `line`, in a floating pane where the user is.
pub fn open_file_at(path: &str, line: usize) {
    let path = PathBuf::from(path);
    let file = match path.parent() {
        Some(folder) => FileToOpen::new(&path).with_cwd(folder.to_path_buf()),
        None => FileToOpen::new(&path),
    }
    .with_line_number(line);
    open_file_floating(file, None, BTreeMap::new());
}

/// The branch, shortened: "main", "main → origin/main, ahead 1".
pub fn branch_label(branch: &str) -> String {
    let (names, counts) = match branch.split_once(" [") {
        Some((names, counts)) => (names, Some(counts.trim_end_matches(']'))),
        None => (branch, None),
    };
    let names = names.replace("...", " → ");
    match counts {
        Some(counts) => format!("{}, {}", names, counts),
        None => names,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_gives_the_branch_and_the_changes_with_renames() {
        let output = "## main...origin/main [ahead 2]\n M src/a.rs\nA  b.txt\nR  old.rs -> new.rs\n?? notes/c d.md\n";
        let (branch, changes) = parse_status(output);
        assert_eq!(branch.as_deref(), Some("main...origin/main [ahead 2]"));
        assert_eq!(changes.len(), 4);
        assert_eq!(changes[0].path, "src/a.rs");
        assert_eq!(changes[0].describe(), "modified");
        assert_eq!(changes[1].describe(), "added, staged");
        assert_eq!(changes[2].path, "new.rs");
        assert_eq!(changes[2].from.as_deref(), Some("old.rs"));
        assert_eq!(changes[3].path, "notes/c d.md");
        assert!(changes[3].is_untracked());
        assert_eq!(
            branch_label("main...origin/main [ahead 2]"),
            "main → origin/main, ahead 2"
        );
    }

    #[test]
    fn a_diff_has_the_line_numbers_of_its_lines() {
        let output = "diff --git a/f b/f\nindex 1..2 100644\n--- a/f\n+++ b/f\n@@ -10,3 +10,3 @@ fn f\n a\n-b\n+c\n d\n";
        assert_eq!(
            parse_diff(output),
            vec![
                DiffLine::Hunk("@@ -10,3 +10,3 @@ fn f".to_owned()),
                DiffLine::Context {
                    new: 10,
                    text: "a".to_owned()
                },
                DiffLine::Removed {
                    old: 11,
                    text: "b".to_owned()
                },
                DiffLine::Added {
                    new: 11,
                    text: "c".to_owned()
                },
                DiffLine::Context {
                    new: 12,
                    text: "d".to_owned()
                },
            ]
        );
        let stats = parse_numstat("3\t1\tsrc/a.rs\n-\t-\timg.png\n");
        assert_eq!(stats.get("src/a.rs"), Some(&(3, 1)));
        assert_eq!(stats.get("img.png"), Some(&(0, 0)));
    }

    #[test]
    fn a_change_says_what_happened_to_the_file() {
        let change = |xy: &str| Change {
            xy: xy.to_owned(),
            path: "f".to_owned(),
            from: None,
        };
        assert_eq!(change("MM").describe(), "modified, partly staged");
        assert_eq!(change("UU").describe(), "conflict");
        assert_eq!(change(" D").describe(), "deleted");
        assert_eq!(change("AM").describe(), "added, staged; modified");
    }
}
