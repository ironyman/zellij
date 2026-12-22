//! The "Git repos" page: the git repositories the AI agents' conversations were in (their
//! working folders, as the agents' index has them) and the git projects panes went to, latest
//! first. Each folder's repository is asked of git once (`git rev-parse --show-toplevel`, a few at
//! a time) and remembered; the list follows the conversations as they come and go.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use zellij_tile::prelude::*;
use zellij_utils::git_projects::GitProject;

use crate::pickers::{Item, Target};
use crate::tasks;

// tells the results of these commands apart, with the folder asked about
const CONTEXT_KEY: &str = "git_repo_of";
// how many folders are asked about at once
const AT_ONCE: usize = 4;

/// The repository each folder is in (None: in none, or gone), as git said.
#[derive(Debug, Default)]
pub struct Repos {
    roots: HashMap<String, Option<String>>,
    asking: BTreeSet<String>,
}

/// A folder something happened in, and when (seconds since the Unix epoch).
pub type Activity = (String, u64);

impl Repos {
    /// Asks git about the folders not known yet (a few at a time; the rest as answers come).
    pub fn resolve(&mut self, folders: &[Activity]) {
        // (the most recent first: they are listed first)
        let mut unknown: Vec<&Activity> = folders
            .iter()
            .filter(|(folder, _)| !self.roots.contains_key(folder) && !self.asking.contains(folder))
            .collect();
        unknown.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        for (folder, _) in unknown {
            if self.asking.len() >= AT_ONCE {
                break;
            }
            self.asking.insert(folder.clone());
            let mut context = BTreeMap::new();
            context.insert(CONTEXT_KEY.to_owned(), folder.clone());
            run_command_with_env_variables_and_cwd(
                &["git", "-C", folder, "rev-parse", "--show-toplevel"],
                BTreeMap::new(),
                PathBuf::from(folder),
                context,
            );
        }
    }
    /// Takes git's answer about a folder, if this is one. Returns whether it was.
    pub fn handle_result(
        &mut self,
        exit_code: Option<i32>,
        stdout: &[u8],
        context: &BTreeMap<String, String>,
    ) -> bool {
        let Some(folder) = context.get(CONTEXT_KEY) else {
            return false;
        };
        self.asking.remove(folder);
        let root = String::from_utf8_lossy(stdout).trim().to_owned();
        let root = (exit_code == Some(0) && !root.is_empty()).then(|| like(folder, &root));
        self.roots.insert(folder.clone(), root);
        true
    }
    /// Whether git is still being asked about some folders.
    pub fn resolving(&self) -> bool {
        !self.asking.is_empty()
    }
    /// The repositories of `folders` and of the git projects, the latest active first.
    pub fn items(&self, folders: &[Activity], projects: &[GitProject], now: u64) -> Vec<Item> {
        // by the repository (case aside on Windows): its path, when it was last active, and how
        // many conversations were in it
        let mut repos: BTreeMap<String, (String, u64, usize)> = BTreeMap::new();
        let mut add = |root: &str, at: u64, conversations: usize| {
            let repo = repos
                .entry(key(root))
                .or_insert_with(|| (root.to_owned(), 0, 0));
            repo.1 = repo.1.max(at);
            repo.2 += conversations;
        };
        for (folder, at) in folders {
            if let Some(Some(root)) = self.roots.get(folder) {
                add(root, *at, 1);
            }
        }
        for project in projects {
            add(&project.path, project.last_opened, 0);
        }
        let mut repos: Vec<(String, u64, usize)> = repos.into_values().collect();
        repos.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        repos
            .into_iter()
            .map(|(path, at, conversations)| Item {
                label: base_name(&path).to_owned(),
                detail: match conversations {
                    0 => path.clone(),
                    1 => format!("{} · 1 conversation", path),
                    n => format!("{} · {} conversations", path, n),
                },
                badge: if at == 0 {
                    String::new()
                } else {
                    format!("{} ago", tasks::format_duration(now.saturating_sub(at)))
                },
                target: Target::Project(path),
                more: vec![],
            })
            .collect()
    }
}

/// The repositories that match what was typed: by their folder's name only, in their order.
pub fn matching(items: Vec<Item>, input: &str) -> Vec<Item> {
    let words: Vec<String> = input
        .to_lowercase()
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    items
        .into_iter()
        .filter(|item| {
            let name = item.label.to_lowercase();
            words.iter().all(|word| name.contains(word.as_str()))
        })
        .collect()
}

/// The folders of the conversations, each with the last time one was active there.
pub fn activity<'a>(folders: impl Iterator<Item = (&'a str, u64)>) -> Vec<Activity> {
    let mut latest: BTreeMap<String, u64> = BTreeMap::new();
    for (folder, at) in folders {
        let folder = folder.trim();
        if folder.is_empty() {
            continue;
        }
        let entry = latest.entry(folder.to_owned()).or_insert(0);
        *entry = (*entry).max(at);
    }
    latest.into_iter().collect()
}

/// git writes Windows paths with forward slashes: written like the folder asked about.
fn like(folder: &str, root: &str) -> String {
    if folder.contains('\\') {
        root.replace('/', "\\")
    } else {
        root.to_owned()
    }
}

fn key(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.trim_end_matches('/');
    // (a drive letter means Windows, where case does not matter)
    if path.as_bytes().get(1) == Some(&b':') {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

fn base_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(repos: &mut Repos, folder: &str, root: Option<&str>) {
        let context = BTreeMap::from([(CONTEXT_KEY.to_owned(), folder.to_owned())]);
        let (code, out) = match root {
            Some(root) => (Some(0), format!("{}\n", root)),
            None => (Some(128), String::new()),
        };
        assert!(repos.handle_result(code, out.as_bytes(), &context));
    }

    #[test]
    fn folders_group_by_repository_latest_first() {
        let mut repos = Repos::default();
        answer(&mut repos, "C:\\src\\zellij", Some("C:/src/zellij"));
        answer(
            &mut repos,
            "C:\\src\\zellij\\zellij-server",
            Some("C:/src/zellij"),
        );
        answer(&mut repos, "C:\\src\\other", Some("C:/src/other"));
        answer(&mut repos, "C:\\Users\\me", None);
        let folders = activity(
            [
                ("C:\\src\\zellij", 100),
                ("C:\\src\\zellij\\zellij-server", 300),
                ("C:\\src\\other", 200),
                ("C:\\Users\\me", 400),
            ]
            .into_iter(),
        );
        let items = repos.items(&folders, &[], 1000);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["zellij", "other"]);
        assert_eq!(items[0].detail, "C:\\src\\zellij · 2 conversations");
        assert_eq!(
            items[0].target,
            Target::Project("C:\\src\\zellij".to_owned())
        );
    }

    #[test]
    fn the_search_is_by_the_repository_name_only() {
        let mut repos = Repos::default();
        answer(&mut repos, "/home/me/zellij", Some("/home/me/zellij"));
        answer(&mut repos, "/home/me/notes", Some("/home/me/notes"));
        let folders = activity([("/home/me/zellij", 1), ("/home/me/notes", 2)].into_iter());
        let items = repos.items(&folders, &[], 10);
        let found = matching(items.clone(), "ZEL");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "zellij");
        // ("me" is in both paths, not in the names)
        assert!(matching(items, "me").is_empty());
    }

    #[test]
    fn only_a_few_folders_are_asked_about_at_once() {
        let mut repos = Repos::default();
        let folders: Vec<Activity> = (0..10).map(|i| (format!("/f{}", i), i)).collect();
        // (outside of wasm, running the command does nothing)
        repos.resolve(&folders);
        assert_eq!(repos.asking.len(), AT_ONCE);
        // the latest first
        assert!(repos.asking.contains("/f9"));
    }
}
