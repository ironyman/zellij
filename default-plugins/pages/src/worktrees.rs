//! Git worktrees, to open an AI agent in: the worktrees of a repository, and a new worktree with a
//! new branch in the repository's `.wt` folder (`<repository>/.wt/<branch>`).

use std::collections::BTreeMap;

use zellij_tile::prelude::run_command;

/// The key of the context of the git commands run here (its value says which command it was).
const CONTEXT_KEY: &str = "worktrees";
/// The folder of a repository the new worktrees go in.
pub const WORKTREES_FOLDER: &str = ".wt";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    /// its branch (eg. "main"), none when it is detached
    pub branch: Option<String>,
}

impl Worktree {
    /// Its branch, else the name of its folder.
    #[cfg(test)]
    pub fn name(&self) -> String {
        self.branch.clone().unwrap_or_else(|| {
            self.path
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned()
        })
    }
}

/// What a git command run here came to, with the context it was run with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// the worktrees of the repository, its main one first
    Listed(Vec<Worktree>, BTreeMap<String, String>),
    /// the new worktree, at this path
    Added(String, BTreeMap<String, String>),
    /// a merge, or a worktree removed: what was done
    Done(String, BTreeMap<String, String>),
    Failed(String, BTreeMap<String, String>),
}

/// Lists the worktrees of the repository `cwd` is in (`Outcome::Listed`, with `context`).
pub fn list(cwd: &str, mut context: BTreeMap<String, String>) {
    context.insert(CONTEXT_KEY.to_owned(), "list".to_owned());
    run_command(
        &["git", "-C", cwd, "worktree", "list", "--porcelain"],
        context,
    );
}

/// Creates the branch `name` and a worktree with it in `main`'s `.wt` folder (`Outcome::Added`,
/// with `context`).
pub fn add(main: &str, name: &str, mut context: BTreeMap<String, String>) {
    let path = worktree_path(main, name);
    context.insert(CONTEXT_KEY.to_owned(), "add".to_owned());
    context.insert("path".to_owned(), path.clone());
    context.insert("branch".to_owned(), name.to_owned());
    run_command(
        &["git", "-C", main, "worktree", "add", "-b", name, &path],
        context,
    );
}

/// Merges `branch` into the branch of `main` (the repository's main worktree): a merge commit.
pub fn merge(main: &str, branch: &str, mut context: BTreeMap<String, String>) {
    context.insert(CONTEXT_KEY.to_owned(), "merge".to_owned());
    context.insert("branch".to_owned(), branch.to_owned());
    run_command(
        &["git", "-C", main, "merge", "--no-ff", "--no-edit", branch],
        context,
    );
}

/// Removes the worktree at `path` of `main`'s repository, then its branch (if merged: `git
/// branch -d`).
pub fn remove(main: &str, path: &str, branch: Option<&str>, mut context: BTreeMap<String, String>) {
    context.insert(CONTEXT_KEY.to_owned(), "remove".to_owned());
    context.insert("main".to_owned(), main.to_owned());
    context.insert("path".to_owned(), path.to_owned());
    if let Some(branch) = branch {
        context.insert("branch".to_owned(), branch.to_owned());
    }
    run_command(&["git", "-C", main, "worktree", "remove", path], context);
}

/// Where the worktree of the branch `name` goes: `<main>/.wt/<name>`.
pub fn worktree_path(main: &str, name: &str) -> String {
    format!(
        "{}/{}/{}",
        main.trim_end_matches(['/', '\\']),
        WORKTREES_FOLDER,
        name
    )
}

/// The outcome of a command run here, if `context` is one of theirs.
pub fn handle_result(
    exit_code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
) -> Option<Outcome> {
    let command = context.get(CONTEXT_KEY)?.clone();
    let mut context = context.clone();
    context.remove(CONTEXT_KEY);
    if exit_code != Some(0) {
        let error = String::from_utf8_lossy(stderr).trim().to_owned();
        let error = error
            .lines()
            .last()
            .map(|line| line.trim_start_matches("fatal: ").to_owned())
            .unwrap_or_else(|| "git failed".to_owned());
        return Some(Outcome::Failed(error, context));
    }
    match command.as_str() {
        "list" => Some(Outcome::Listed(
            parse_porcelain(&String::from_utf8_lossy(stdout)),
            context,
        )),
        "add" => {
            let path = context.get("path").cloned().unwrap_or_default();
            Some(Outcome::Added(path, context))
        },
        "merge" => {
            let branch = context.get("branch").cloned().unwrap_or_default();
            Some(Outcome::Done(format!("merged {}", branch), context))
        },
        "remove" => match (context.get("main").cloned(), context.get("branch").cloned()) {
            // (then its branch)
            (Some(main), Some(branch)) => {
                let mut next = context.clone();
                next.insert(CONTEXT_KEY.to_owned(), "delete_branch".to_owned());
                run_command(&["git", "-C", &main, "branch", "-d", &branch], next);
                None
            },
            _ => Some(Outcome::Done("removed the worktree".to_owned(), context)),
        },
        "delete_branch" => {
            let branch = context.get("branch").cloned().unwrap_or_default();
            Some(Outcome::Done(
                format!("removed the worktree and the branch {}", branch),
                context,
            ))
        },
        _ => None,
    }
}

/// The worktrees `git worktree list --porcelain` lists (a block of lines each, the first line
/// "worktree <path>", then eg. "branch refs/heads/<name>" or "detached").
pub fn parse_porcelain(output: &str) -> Vec<Worktree> {
    let mut worktrees: Vec<Worktree> = vec![];
    for line in output.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            worktrees.push(Worktree {
                path: path.trim().to_owned(),
                branch: None,
            });
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if let Some(worktree) = worktrees.last_mut() {
                let branch = branch.trim();
                worktree.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_owned(),
                );
            }
        }
    }
    worktrees
}

/// The branch name for what was typed (spaces become dashes), or why it can't be one.
pub fn branch_name(typed: &str) -> Result<String, String> {
    let name: String = typed
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .collect();
    if name.is_empty() {
        return Err("type a name for the branch".to_owned());
    }
    let bad_character = name
        .chars()
        .find(|c| matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\') || c.is_control());
    if let Some(c) = bad_character {
        return Err(format!("a branch name can't have '{}'", c));
    }
    if name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
    {
        return Err(format!("'{}' can't be a branch name", name));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_are_read_from_git_s_porcelain_list() {
        let output = "worktree /tmp/repo\nHEAD 1234\nbranch refs/heads/main\n\n\
                      worktree /tmp/repo/.wt/fix-it\nHEAD 5678\nbranch refs/heads/fix-it\n\n\
                      worktree /tmp/elsewhere\nHEAD 9abc\ndetached\n";
        let worktrees = parse_porcelain(output);
        assert_eq!(
            worktrees,
            vec![
                Worktree {
                    path: "/tmp/repo".to_owned(),
                    branch: Some("main".to_owned())
                },
                Worktree {
                    path: "/tmp/repo/.wt/fix-it".to_owned(),
                    branch: Some("fix-it".to_owned())
                },
                Worktree {
                    path: "/tmp/elsewhere".to_owned(),
                    branch: None
                },
            ]
        );
        assert_eq!(worktrees[2].name(), "elsewhere");
    }

    #[test]
    fn a_new_worktree_goes_in_the_repository_s_wt_folder() {
        assert_eq!(
            worktree_path("/tmp/repo/", "fix-it"),
            "/tmp/repo/.wt/fix-it"
        );
        assert_eq!(worktree_path("C:/work/repo", "a/b"), "C:/work/repo/.wt/a/b");
    }

    #[test]
    fn branch_names_are_checked() {
        assert_eq!(branch_name(" fix the bar ").unwrap(), "fix-the-bar");
        assert_eq!(branch_name("feature/one").unwrap(), "feature/one");
        assert!(branch_name("").is_err());
        assert!(branch_name("a..b").is_err());
        assert!(branch_name("what?").is_err());
        assert!(branch_name("-x").is_err());
        assert!(branch_name("x.lock").is_err());
    }
}
