//! `zellij --agents <cache dir> checkpoint <command> --repo <folder> ...`: snapshots of a git
//! working tree at the start and end of each turn of an AI agent, for the command palette's
//! checkpoint timeline (the files each turn changed, undo to before a turn) and its review (which
//! turn, and so which prompt, wrote a line).
//!
//! A checkpoint is a commit whose tree is the whole working tree (tracked and untracked files,
//! honoring `.gitignore`), made without touching the files, the index, HEAD or any branch. The
//! checkpoints of a worktree form a chain: each one's first parent is the one before, and the tip
//! is kept by one ref, `refs/zellij/checkpoints/<worktree>` (outside `refs/heads`, so no branch
//! lists it and a plain push doesn't send it). Its other parents are HEAD and the staged state (as
//! a commit), so `git gc` keeps everything a restore needs. Because they are a chain, `git blame
//! --first-parent` over it says which checkpoint, and so which turn, wrote each line.
//!
//! - `save --kind start|end|undo [--agent <a>] [--conversation <id>] [--pane <id>]
//!   [--turn-start <unix>]`: a checkpoint, unless nothing changed since the last one (`undo`
//!   always makes one). Prints `{"sha":…,"created":…}`.
//! - `log [--max <n>]`: the chain, newest first, a JSON line each, with the files it changed.
//! - `blame --file <path>`: which checkpoint wrote each line of the file as it is now: JSON lines
//!   `{"line":…,"count":…,"sha":…}` (`sha` null: changed since the last checkpoint).
//! - `restore --to <sha> [--move-branch] [--dry-run]`: the working tree as it was at checkpoint
//!   `sha` (files it didn't have are deleted, ignored files are left alone). A checkpoint of how
//!   things were is made first (`undo`), so a restore can be undone. The branch is moved back
//!   only with `--move-branch`, and only if that loses nothing: the checkpoint's HEAD is an
//!   ancestor of the current one, and none of the commits it drops were pushed. With
//!   `--dry-run`, prints what it would do.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

const REF_PREFIX: &str = "refs/zellij/checkpoints/";
/// Untracked files bigger than this are left out of checkpoints (a build artifact, a dump).
const MAX_UNTRACKED_BYTES: u64 = 20 * 1024 * 1024;
/// When the chain gets this long, its oldest checkpoints are dropped down to `KEEP`.
#[cfg(not(test))]
const MAX_CHAIN: usize = 500;
#[cfg(not(test))]
const KEEP: usize = 400;
#[cfg(test)]
const MAX_CHAIN: usize = 6;
#[cfg(test)]
const KEEP: usize = 4;
const ZEROS: &str = "0000000000000000000000000000000000000000";
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const USAGE: &str =
    "usage: --agents <cache dir> checkpoint save|log|blame|restore --repo <folder> \
                     [--kind start|end|undo] [--agent <a>] [--conversation <id>] [--pane <id>] \
                     [--turn-start <unix>] [--max <n>] [--file <path>] [--to <sha>] \
                     [--move-branch] [--dry-run]";

pub fn main(args: &[String]) -> Result<(), String> {
    let command = args.first().map(String::as_str).ok_or(USAGE)?;
    let options = Options::parse(&args[1..])?;
    let repo = Repo::open(options.repo.as_deref().ok_or(USAGE)?)?;
    let mut out = std::io::stdout().lock();
    let mut print = |value: &dyn erased::Json| -> Result<(), String> {
        writeln!(out, "{}", value.to_json()).map_err(|e| e.to_string())
    };
    match command {
        "save" => {
            let kind = options.kind.as_deref().unwrap_or("end");
            let saved = repo.save(kind, &options.turn)?;
            print(&saved)
        },
        "log" => {
            for checkpoint in repo.log(options.max.unwrap_or(200))? {
                print(&checkpoint)?;
            }
            Ok(())
        },
        "blame" => {
            for range in repo.blame(options.file.as_deref().ok_or(USAGE)?)? {
                print(&range)?;
            }
            Ok(())
        },
        "restore" => {
            let to = options.to.as_deref().ok_or(USAGE)?;
            let plan = repo.plan_restore(to)?;
            if options.dry_run {
                return print(&plan);
            }
            let done = repo.restore(&plan, options.move_branch)?;
            print(&done)
        },
        _ => Err(USAGE.to_owned()),
    }
}

/// To print the different results the same way.
mod erased {
    pub trait Json {
        fn to_json(&self) -> String;
    }
    impl<T: serde::Serialize> Json for T {
        fn to_json(&self) -> String {
            serde_json::to_string(self).unwrap_or_default()
        }
    }
}

#[derive(Debug, Default)]
struct Options {
    repo: Option<String>,
    kind: Option<String>,
    turn: Turn,
    max: Option<usize>,
    file: Option<String>,
    to: Option<String>,
    move_branch: bool,
    dry_run: bool,
}

/// The turn of an agent a checkpoint is for (written in its message).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Turn {
    pub agent: Option<String>,
    pub conversation: Option<String>,
    pub pane: Option<String>,
    /// when it started working (unix seconds): its prompt is the conversation's last message
    /// from the user before then
    pub turn_start: Option<u64>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Options, String> {
        let mut options = Options::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .cloned()
                    .ok_or_else(|| format!("{} needs a value", arg))
            };
            match arg.as_str() {
                "--repo" => options.repo = Some(value()?),
                "--kind" => options.kind = Some(value()?),
                "--agent" => options.turn.agent = Some(value()?),
                "--conversation" => options.turn.conversation = Some(value()?),
                "--pane" => options.turn.pane = Some(value()?),
                "--turn-start" => options.turn.turn_start = value()?.parse().ok(),
                "--max" => options.max = value()?.parse().ok(),
                "--file" => options.file = Some(value()?),
                "--to" => options.to = Some(value()?),
                "--move-branch" => options.move_branch = true,
                "--dry-run" => options.dry_run = true,
                other => return Err(format!("unknown argument: {}\n{}", other, USAGE)),
            }
        }
        Ok(options)
    }
}

/// What a checkpoint's message says.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Meta {
    kind: String,
    turn: Turn,
    created: Option<u64>,
    head: Option<String>,
    index_tree: Option<String>,
}

impl Meta {
    fn message(&self) -> String {
        let mut message = format!("zellij checkpoint: {}\n\nkind: {}\n", self.kind, self.kind);
        let mut field = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                // (one line each)
                let value: String = value.chars().filter(|c| *c != '\n').collect();
                message.push_str(&format!("{}: {}\n", key, value));
            }
        };
        field("agent", self.turn.agent.clone());
        field("conversation", self.turn.conversation.clone());
        field("pane", self.turn.pane.clone());
        field("turn-start", self.turn.turn_start.map(|t| t.to_string()));
        field("created", self.created.map(|t| t.to_string()));
        field(
            "head",
            Some(self.head.clone().unwrap_or_else(|| "none".to_owned())),
        );
        field(
            "index-tree",
            Some(self.index_tree.clone().unwrap_or_else(|| "none".to_owned())),
        );
        message
    }
    fn parse(message: &str) -> Meta {
        let mut fields = BTreeMap::new();
        for line in message.lines().skip(1) {
            if let Some((key, value)) = line.split_once(": ") {
                fields.insert(key.trim(), value.trim().to_owned());
            }
        }
        let some = |key: &str| {
            fields
                .get(key)
                .cloned()
                .filter(|v| v != "none" && !v.is_empty())
        };
        Meta {
            kind: some("kind").unwrap_or_default(),
            turn: Turn {
                agent: some("agent"),
                conversation: some("conversation"),
                pane: some("pane"),
                turn_start: some("turn-start").and_then(|t| t.parse().ok()),
            },
            created: some("created").and_then(|t| t.parse().ok()),
            head: some("head"),
            index_tree: some("index-tree"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Saved {
    sha: String,
    created: bool,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct FileChange {
    path: String,
    /// "A", "M" or "D"
    status: String,
    /// lines added and removed (none for a binary file)
    added: Option<u64>,
    removed: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Checkpoint {
    sha: String,
    kind: String,
    agent: Option<String>,
    conversation: Option<String>,
    pane: Option<String>,
    turn_start: Option<u64>,
    created: Option<u64>,
    head: Option<String>,
    files: Vec<FileChange>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BlameRange {
    /// the first line (from 1) of the file as it is now
    line: usize,
    count: usize,
    /// the checkpoint that wrote these lines (or a commit from before checkpoints were kept);
    /// none for lines changed since the last checkpoint
    sha: Option<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct Commit {
    sha: String,
    subject: String,
}

/// What a restore would do (`--dry-run`), worked out before doing it.
#[derive(Debug, Serialize, Clone)]
pub struct Plan {
    to: String,
    #[serde(skip)]
    tree: String,
    #[serde(skip)]
    index_tree: Option<String>,
    /// the files written as they were, and the ones deleted (it didn't have them)
    restore: Vec<String>,
    delete: Vec<String>,
    /// the branch HEAD is on, and the commits made since the checkpoint (newest first)
    branch: Option<String>,
    head: Option<String>,
    saved_head: Option<String>,
    commits_since: Vec<Commit>,
    /// whether `--move-branch` may move the branch back to the checkpoint's HEAD, and else why
    can_move_branch: bool,
    why_not: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Restored {
    restored: usize,
    deleted: usize,
    branch_moved: bool,
    index_restored: bool,
    /// the checkpoint of how things were before (to undo this restore)
    undo: String,
}

struct Repo {
    root: PathBuf,
    git_dir: PathBuf,
    reference: String,
}

impl Repo {
    fn open(folder: &str) -> Result<Repo, String> {
        let output = run_git(
            Path::new(folder),
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-dir",
                "--git-common-dir",
            ],
            &[],
            None,
        )
        .map_err(|e| format!("not in a git repository: {}", e))?;
        let output = String::from_utf8_lossy(&output);
        let mut lines = output.lines();
        let (Some(root), Some(git_dir), Some(common_dir)) =
            (lines.next(), lines.next(), lines.next())
        else {
            return Err("git rev-parse said too little".to_owned());
        };
        let git_dir = PathBuf::from(git_dir);
        // (linked worktrees share refs: each has its own chain)
        let key = if same_path(&git_dir, Path::new(common_dir)) {
            "main".to_owned()
        } else {
            let name = git_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!(
                "wt-{}",
                name.chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '-'
                    })
                    .collect::<String>()
            )
        };
        Ok(Repo {
            root: PathBuf::from(root),
            git_dir,
            reference: format!("{}{}", REF_PREFIX, key),
        })
    }
    fn git(&self, args: &[&str]) -> Result<String, String> {
        self.git_with(args, &[], None)
            .map(|out| String::from_utf8_lossy(&out).trim_end().to_owned())
    }
    fn git_with(
        &self,
        args: &[&str],
        env: &[(&str, &OsStr)],
        stdin: Option<&[u8]>,
    ) -> Result<Vec<u8>, String> {
        run_git(&self.root, args, env, stdin)
    }
    fn verify(&self, name: &str) -> Option<String> {
        self.git(&["rev-parse", "-q", "--verify", name])
            .ok()
            .filter(|sha| !sha.is_empty())
    }
    fn tip(&self) -> Option<String> {
        self.verify(&format!("{}^{{commit}}", self.reference))
    }
    fn meta(&self, sha: &str) -> Result<Meta, String> {
        Ok(Meta::parse(&self.git(&[
            "log",
            "-1",
            "--format=%B",
            sha,
        ])?))
    }

    /// The whole working tree as a tree object (see the module's doc), without touching the
    /// index: a copy of it is used, so only files changed since it was written are read again.
    fn snapshot_tree(&self) -> Result<String, String> {
        self.snapshot_tree_as_of(None)
    }
    /// Like `snapshot_tree`; with `as_of` (unix seconds, and the tree of the checkpoint before,
    /// if any), the files changed since then are taken as they were in that tree: the snapshot
    /// of when a turn started, taken a moment after (the agent may have changed files already).
    fn snapshot_tree_as_of(&self, as_of: Option<(u64, Option<String>)>) -> Result<String, String> {
        let temp = std::env::temp_dir().join(format!(
            "zellij-checkpoint-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        fs::create_dir_all(&temp).map_err(|e| e.to_string())?;
        let result = (|| {
            let index = temp.join("index");
            let real_index = self.git_dir.join("index");
            if real_index.exists() {
                fs::copy(&real_index, &index).map_err(|e| e.to_string())?;
            }
            let env = [("GIT_INDEX_FILE", index.as_os_str())];
            // (big untracked files are left out)
            let untracked = self.git_with(
                &["ls-files", "-z", "--others", "--exclude-standard"],
                &env,
                None,
            )?;
            let mut pathspecs = b".\0".to_vec();
            for path in untracked.split(|b| *b == 0).filter(|p| !p.is_empty()) {
                let path = String::from_utf8_lossy(path).into_owned();
                let big = fs::metadata(self.root.join(&path))
                    .map_or(false, |m| m.is_file() && m.len() > MAX_UNTRACKED_BYTES);
                if big {
                    pathspecs.extend_from_slice(format!(":(exclude,literal){}\0", path).as_bytes());
                }
            }
            self.git_with(
                &[
                    "add",
                    "-A",
                    "--ignore-errors",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                &env,
                Some(&pathspecs),
            )?;
            if let Some((since, base)) = &as_of {
                self.undo_changes_since(*since, base.as_deref(), &env)?;
            }
            let tree = self.git_with(&["write-tree"], &env, None)?;
            Ok(String::from_utf8_lossy(&tree).trim().to_owned())
        })();
        let _ = fs::remove_dir_all(&temp);
        result
    }
    /// In the index of `env`, the files changed (from `base`, a tree) whose file was modified
    /// at or after `since` go back to how `base` has them.
    fn undo_changes_since(
        &self,
        since: u64,
        base: Option<&str>,
        env: &[(&str, &OsStr)],
    ) -> Result<(), String> {
        let base = base.unwrap_or(EMPTY_TREE);
        let changed = self.git_with(
            &[
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
                base,
            ],
            env,
            None,
        )?;
        // (a second of slack: the agent's status is seen a moment after it starts)
        let since = UNIX_EPOCH + std::time::Duration::from_secs(since.saturating_sub(1));
        let late: Vec<String> = changed
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .filter(|path| {
                fs::metadata(self.root.join(path))
                    .and_then(|m| m.modified())
                    .map_or(false, |modified| modified >= since)
            })
            .collect();
        if late.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "ls-tree".to_owned(),
            "-z".to_owned(),
            base.to_owned(),
            "--".to_owned(),
        ];
        args.extend(late.iter().map(|path| format!(":(literal){}", path)));
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let listed = self.git_with(&args, env, None)?;
        let mut in_base: BTreeMap<String, String> = BTreeMap::new();
        for entry in listed.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let entry = String::from_utf8_lossy(entry);
            if let Some((meta, path)) = entry.split_once('\t') {
                let fields: Vec<&str> = meta.split(' ').collect();
                if let [mode, _, sha] = fields[..] {
                    in_base.insert(path.to_owned(), format!("{} {}", mode, sha));
                }
            }
        }
        let mut info = String::new();
        for path in &late {
            match in_base.get(path) {
                Some(mode_sha) => info.push_str(&format!("{}\t{}\n", mode_sha, path)),
                // (not there then: out)
                None => info.push_str(&format!("0 {}\t{}\n", ZEROS, path)),
            }
        }
        self.git_with(
            &["update-index", "--index-info"],
            env,
            Some(info.as_bytes()),
        )?;
        Ok(())
    }
    fn commit_tree(
        &self,
        tree: &str,
        parents: &[String],
        message: &str,
        time: u64,
    ) -> Result<String, String> {
        let mut args = vec!["commit-tree".to_owned(), tree.to_owned()];
        let mut seen: Vec<&String> = vec![];
        for parent in parents {
            if !seen.contains(&parent) {
                seen.push(parent);
                args.push("-p".to_owned());
                args.push(parent.clone());
            }
        }
        let date = format!("{} +0000", time);
        let env = [
            ("GIT_AUTHOR_NAME", OsStr::new("Zellij checkpoint")),
            ("GIT_AUTHOR_EMAIL", OsStr::new("checkpoint@zellij.invalid")),
            ("GIT_AUTHOR_DATE", OsStr::new(&date)),
            ("GIT_COMMITTER_NAME", OsStr::new("Zellij checkpoint")),
            (
                "GIT_COMMITTER_EMAIL",
                OsStr::new("checkpoint@zellij.invalid"),
            ),
            ("GIT_COMMITTER_DATE", OsStr::new(&date)),
        ];
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self.git_with(&args, &env, Some(message.as_bytes()))?;
        Ok(String::from_utf8_lossy(&out).trim().to_owned())
    }

    fn save(&self, kind: &str, turn: &Turn) -> Result<Saved, String> {
        // (another save moved the tip meanwhile: once more, on top of it)
        match self.try_save(kind, turn) {
            Err(e) if e.contains("cannot lock ref") || e.contains("but expected") => {
                self.try_save(kind, turn)
            },
            result => result,
        }
    }
    fn try_save(&self, kind: &str, turn: &Turn) -> Result<Saved, String> {
        let tip = self.tip();
        let head = self.verify("HEAD^{commit}");
        // (none while a merge is unresolved)
        let index_tree = self.git(&["write-tree"]).ok().filter(|t| !t.is_empty());
        // (a turn's start: as it was when it started)
        let as_of = match (kind, turn.turn_start) {
            ("start", Some(start)) => {
                let base = match &tip {
                    Some(tip) => Some(self.git(&["rev-parse", &format!("{}^{{tree}}", tip)])?),
                    None => head
                        .as_ref()
                        .map(|head| self.git(&["rev-parse", &format!("{}^{{tree}}", head)]))
                        .transpose()?,
                };
                Some((start, base))
            },
            _ => None,
        };
        let tree = self.snapshot_tree_as_of(as_of)?;
        if let (Some(tip), false) = (&tip, kind == "undo") {
            let meta = self.meta(tip)?;
            let tip_tree = self.git(&["rev-parse", &format!("{}^{{tree}}", tip)])?;
            if tip_tree == tree && meta.head == head && meta.index_tree == index_tree {
                return Ok(Saved {
                    sha: tip.clone(),
                    created: false,
                });
            }
        }
        let now = unix_now();
        // the staged state, as a commit (so that it is kept)
        let index_commit = match &index_tree {
            Some(index_tree) => Some(self.commit_tree(
                index_tree,
                &head.iter().cloned().collect::<Vec<_>>(),
                "zellij checkpoint: staged",
                now,
            )?),
            None => None,
        };
        let parents: Vec<String> = [
            tip.clone().or_else(|| head.clone()),
            head.clone(),
            index_commit,
        ]
        .into_iter()
        .flatten()
        .collect();
        let meta = Meta {
            kind: kind.to_owned(),
            turn: turn.clone(),
            created: Some(now),
            head,
            index_tree,
        };
        let sha = self.commit_tree(&tree, &parents, &meta.message(), now)?;
        // (only if no other save moved it meanwhile)
        self.git(&[
            "update-ref",
            "-m",
            "zellij checkpoint",
            &self.reference,
            &sha,
            tip.as_deref().unwrap_or(ZEROS),
        ])?;
        self.prune(&sha)?;
        Ok(Saved { sha, created: true })
    }
    /// Drops the oldest checkpoints when the chain gets long (see `MAX_CHAIN`): the ones kept are
    /// made again, the oldest of them without the one before it.
    fn prune(&self, tip: &str) -> Result<(), String> {
        let chain = self.git(&[
            "rev-list",
            "--first-parent",
            &format!("--max-count={}", MAX_CHAIN + 1),
            tip,
        ])?;
        let chain: Vec<&str> = chain.lines().collect();
        if chain.len() <= MAX_CHAIN {
            return Ok(());
        }
        let mut previous: Option<String> = None;
        for sha in chain[..KEEP].iter().rev() {
            let parents = self.git(&["log", "-1", "--format=%P", sha])?;
            let mut parents: Vec<String> = parents.split_whitespace().map(str::to_owned).collect();
            if !parents.is_empty() {
                parents.remove(0);
            }
            if let Some(previous) = &previous {
                parents.insert(0, previous.clone());
            }
            let tree = self.git(&["rev-parse", &format!("{}^{{tree}}", sha)])?;
            let message = self.git(&["log", "-1", "--format=%B", sha])?;
            let time = self
                .git(&["log", "-1", "--format=%ct", sha])?
                .parse()
                .unwrap_or(0);
            previous = Some(self.commit_tree(&tree, &parents, &message, time)?);
        }
        if let Some(new_tip) = previous {
            self.git(&[
                "update-ref",
                "-m",
                "zellij checkpoint: pruned",
                &self.reference,
                &new_tip,
                tip,
            ])?;
        }
        Ok(())
    }

    fn log(&self, max: usize) -> Result<Vec<Checkpoint>, String> {
        let Some(tip) = self.tip() else {
            return Ok(vec![]);
        };
        let format = "--format=%x1e%H%x1f%B%x1f";
        let max = format!("--max-count={}", max);
        let base = [
            "-c",
            "core.quotepath=false",
            "log",
            "--first-parent",
            "--diff-merges=first-parent",
            "--root",
            "--no-renames",
            format,
            &max,
        ];
        let numstat = self.git(&[&base[..], &["--numstat", &tip]].concat())?;
        let statuses = self.git(&[&base[..], &["--name-status", &tip]].concat())?;
        let mut status_of: BTreeMap<(String, String), String> = BTreeMap::new();
        for record in statuses.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
            let mut parts = record.splitn(3, '\u{1f}');
            let sha = parts.next().unwrap_or_default().trim().to_owned();
            let files = parts.nth(1).unwrap_or_default();
            for line in files.lines().filter(|l| !l.trim().is_empty()) {
                if let Some((status, path)) = line.split_once('\t') {
                    status_of.insert((sha.clone(), path.to_owned()), status.trim().to_owned());
                }
            }
        }
        let mut checkpoints = vec![];
        for record in numstat.split('\u{1e}').filter(|r| !r.trim().is_empty()) {
            let mut parts = record.splitn(3, '\u{1f}');
            let sha = parts.next().unwrap_or_default().trim().to_owned();
            let message = parts.next().unwrap_or_default();
            // (the chain hangs from a commit of the repository's own: it ends there)
            if !message.trim_start().starts_with("zellij checkpoint:") {
                break;
            }
            let meta = Meta::parse(message);
            let files = parts
                .next()
                .unwrap_or_default()
                .lines()
                .filter_map(|line| {
                    let mut fields = line.splitn(3, '\t');
                    let (added, removed, path) = (fields.next()?, fields.next()?, fields.next()?);
                    Some(FileChange {
                        path: path.to_owned(),
                        status: status_of
                            .get(&(sha.clone(), path.to_owned()))
                            .cloned()
                            .unwrap_or_else(|| "M".to_owned()),
                        added: added.parse().ok(),
                        removed: removed.parse().ok(),
                    })
                })
                .collect();
            checkpoints.push(Checkpoint {
                sha,
                kind: meta.kind,
                agent: meta.turn.agent,
                conversation: meta.turn.conversation,
                pane: meta.turn.pane,
                turn_start: meta.turn.turn_start,
                created: meta.created,
                head: meta.head,
                files,
            });
        }
        Ok(checkpoints)
    }

    fn blame(&self, file: &str) -> Result<Vec<BlameRange>, String> {
        let Some(tip) = self.tip() else {
            return Ok(vec![]);
        };
        let path = self.root.join(file);
        if !path.is_file() {
            return Ok(vec![]);
        }
        let file = file.replace('\\', "/");
        // (a file the last checkpoint doesn't have: all of it is new since)
        if self.verify(&format!("{}:{}", tip, file)).is_none() {
            let lines = fs::read(&path).map(|b| count_lines(&b)).unwrap_or(0);
            return Ok(vec![BlameRange {
                line: 1,
                count: lines,
                sha: None,
            }]
            .into_iter()
            .filter(|r| r.count > 0)
            .collect());
        }
        let contents = path.to_string_lossy().into_owned();
        let out = self.git(&[
            "blame",
            "--first-parent",
            "--porcelain",
            "--contents",
            &contents,
            &tip,
            "--",
            &file,
        ])?;
        let mut ranges: Vec<BlameRange> = vec![];
        let mut lines = out.lines().peekable();
        while let Some(line) = lines.next() {
            let fields: Vec<&str> = line.split(' ').collect();
            let is_header = fields.len() == 4
                && fields[0].len() == 40
                && fields[0].chars().all(|c| c.is_ascii_hexdigit());
            if !is_header {
                continue;
            }
            let (Ok(start), Ok(count)) = (fields[2].parse::<usize>(), fields[3].parse::<usize>())
            else {
                continue;
            };
            let sha = Some(fields[0].to_owned()).filter(|sha| sha != ZEROS);
            match ranges.last_mut() {
                Some(last) if last.sha == sha && last.line + last.count == start => {
                    last.count += count
                },
                _ => ranges.push(BlameRange {
                    line: start,
                    count,
                    sha,
                }),
            }
        }
        Ok(ranges)
    }

    fn plan_restore(&self, to: &str) -> Result<Plan, String> {
        let to = self
            .verify(&format!("{}^{{commit}}", to))
            .ok_or_else(|| format!("no checkpoint {}", to))?;
        let meta = self.meta(&to)?;
        let tree = self.git(&["rev-parse", &format!("{}^{{tree}}", to)])?;
        let now_tree = self.snapshot_tree()?;
        let changes = self.git_with(
            &[
                "diff",
                "--name-status",
                "--no-renames",
                "-z",
                &now_tree,
                &tree,
            ],
            &[],
            None,
        )?;
        let (mut restore, mut delete) = (vec![], vec![]);
        let mut fields = changes.split(|b| *b == 0).filter(|f| !f.is_empty());
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let path = String::from_utf8_lossy(path).into_owned();
            match status.first() {
                Some(b'D') => delete.push(path),
                _ => restore.push(path),
            }
        }
        let head = self.verify("HEAD^{commit}");
        let branch = self
            .git(&["symbolic-ref", "-q", "--short", "HEAD"])
            .ok()
            .filter(|b| !b.is_empty());
        let saved_head = meta.head.clone();
        let mut plan = Plan {
            to: to.clone(),
            tree,
            index_tree: meta.index_tree.clone(),
            restore,
            delete,
            branch: branch.clone(),
            head: head.clone(),
            saved_head: saved_head.clone(),
            commits_since: vec![],
            can_move_branch: false,
            why_not: None,
        };
        let (Some(head), Some(saved)) = (head, saved_head) else {
            plan.why_not = Some("there was no commit then".to_owned());
            return Ok(plan);
        };
        if head == saved {
            plan.why_not = Some("no commits since".to_owned());
            return Ok(plan);
        }
        if branch.is_none() {
            plan.why_not = Some("HEAD isn't on a branch".to_owned());
            return Ok(plan);
        }
        let is_ancestor = self
            .git_with(&["merge-base", "--is-ancestor", &saved, &head], &[], None)
            .is_ok();
        if !is_ancestor {
            plan.why_not = Some(
                "the branch has a different history since (switched or rebased): moving it back \
                 would drop commits that aren't after the checkpoint"
                    .to_owned(),
            );
            return Ok(plan);
        }
        let range = format!("{}..{}", saved, head);
        let log = self.git(&["log", "--format=%H %s", "--max-count=50", &range])?;
        plan.commits_since = log
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(sha, subject)| Commit {
                sha: sha.to_owned(),
                subject: subject.to_owned(),
            })
            .collect();
        let all = self.git(&["rev-list", "--count", &range])?;
        let unpushed = self.git(&["rev-list", "--count", &range, "--not", "--remotes"])?;
        if all != unpushed {
            plan.why_not = Some(
                "some of the commits since were pushed: revert them instead (moving the branch \
                 would need a force push)"
                    .to_owned(),
            );
            return Ok(plan);
        }
        plan.can_move_branch = true;
        Ok(plan)
    }
    fn restore(&self, plan: &Plan, move_branch: bool) -> Result<Restored, String> {
        if move_branch && !plan.can_move_branch {
            return Err(format!(
                "can't move the branch back: {}",
                plan.why_not.clone().unwrap_or_default()
            ));
        }
        // how things are, first: to undo this (its parents keep HEAD and the commits since)
        let undo = self.save("undo", &Turn::default())?.sha;
        let mut branch_moved = false;
        if let (true, Some(branch), Some(head), Some(saved)) =
            (move_branch, &plan.branch, &plan.head, &plan.saved_head)
        {
            // (only if it is still where it was looked at)
            self.git(&[
                "update-ref",
                "-m",
                "zellij checkpoint: moved back",
                &format!("refs/heads/{}", branch),
                saved,
                head,
            ])?;
            branch_moved = true;
        }
        if !plan.restore.is_empty() {
            let mut pathspecs = vec![];
            for path in &plan.restore {
                pathspecs.extend_from_slice(format!(":(literal){}\0", path).as_bytes());
            }
            self.git_with(
                &[
                    "restore",
                    &format!("--source={}", plan.tree),
                    "--worktree",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                &[],
                Some(&pathspecs),
            )?;
        }
        for path in &plan.delete {
            let full = self.root.join(path);
            let _ = fs::remove_file(&full);
            // (and the folders that are empty now)
            let mut folder = full.parent();
            while let Some(dir) = folder {
                if same_path(dir, &self.root) || fs::remove_dir(dir).is_err() {
                    break;
                }
                folder = dir.parent();
            }
        }
        // the staged state too, when HEAD is where it was then (else it means something else)
        let head_now = self.verify("HEAD^{commit}");
        let mut index_restored = false;
        if let (Some(index_tree), true) = (&plan.index_tree, head_now == plan.saved_head) {
            self.git(&["read-tree", index_tree])?;
            index_restored = true;
        }
        Ok(Restored {
            restored: plan.restore.len(),
            deleted: plan.delete.len(),
            branch_moved,
            index_restored,
            undo,
        })
    }
}

fn run_git(
    folder: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
    stdin: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(folder)
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // (no console window flashing up)
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|e| format!("git: {}", e))?;
    if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(input).map_err(|e| e.to_string())?;
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(format!("git {}: {}", args.first().unwrap_or(&""), error))
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canonical(a) == canonical(b)
}

fn count_lines(bytes: &[u8]) -> usize {
    let newlines = bytes.iter().filter(|b| **b == b'\n').count();
    if bytes.last().map_or(false, |b| *b != b'\n') {
        newlines + 1
    } else {
        newlines
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestRepo {
        dir: PathBuf,
    }

    impl TestRepo {
        fn new(name: &str) -> TestRepo {
            let dir = std::env::temp_dir().join(format!(
                "zellij-checkpoints-test-{}-{}",
                name,
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = TestRepo { dir };
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.name", "t"]);
            repo.git(&["config", "user.email", "t@t"]);
            repo.git(&["config", "core.autocrlf", "false"]);
            repo.write("a.txt", "one\ntwo\n");
            fs::write(repo.dir.join(".gitignore"), "ignored/\n").unwrap();
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "-m", "init"]);
            repo
        }
        fn git(&self, args: &[&str]) -> String {
            String::from_utf8_lossy(&run_git(&self.dir, args, &[], None).unwrap())
                .trim()
                .to_owned()
        }
        fn write(&self, path: &str, text: &str) {
            let full = self.dir.join(path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(full, text).unwrap();
        }
        fn read(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.dir.join(path)).ok()
        }
        fn repo(&self) -> Repo {
            Repo::open(self.dir.to_str().unwrap()).unwrap()
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn turn(start: u64) -> Turn {
        Turn {
            agent: Some("claude".to_owned()),
            conversation: Some("abc".to_owned()),
            pane: Some("3".to_owned()),
            turn_start: Some(start),
        }
    }

    #[test]
    fn a_checkpoint_touches_nothing_and_is_only_made_when_something_changed() {
        let t = TestRepo::new("save");
        let repo = t.repo();
        t.write("a.txt", "one\nTWO\n");
        t.git(&["add", "a.txt"]);
        t.write("new.txt", "fresh\n");
        t.write("ignored/big.bin", "x");
        let status_before = t.git(&["status", "--porcelain"]);
        let head_before = t.git(&["rev-parse", "HEAD"]);
        let first = repo.save("start", &turn(unix_now() + 5)).unwrap();
        assert!(first.created);
        assert_eq!(t.git(&["status", "--porcelain"]), status_before);
        assert_eq!(t.git(&["rev-parse", "HEAD"]), head_before);
        // no branch lists it
        assert!(!t.git(&["branch", "-a"]).contains("checkpoint"));
        // the whole working tree, untracked files too, ignored ones not
        let files = t.git(&["ls-tree", "-r", "--name-only", &first.sha]);
        assert!(files.contains("new.txt") && files.contains("a.txt"));
        assert!(!files.contains("ignored"));
        let again = repo.save("end", &turn(10)).unwrap();
        assert!(!again.created);
        assert_eq!(again.sha, first.sha);
    }

    #[test]
    fn the_log_says_what_each_turn_changed_and_blame_which_turn_wrote_a_line() {
        let t = TestRepo::new("log");
        let repo = t.repo();
        let start = repo.save("start", &turn(unix_now() + 5)).unwrap().sha;
        t.write("a.txt", "one\ntwo\nthree\n");
        t.write("b.txt", "bee\n");
        let end = repo.save("end", &turn(10)).unwrap().sha;
        t.write("a.txt", "one\ntwo\nthree\nfour\n");
        let log = repo.log(10).unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].sha, end);
        assert_eq!(log[0].kind, "end");
        assert_eq!(log[0].conversation.as_deref(), Some("abc"));
        assert_eq!(log[0].turn_start, Some(10));
        let mut files: Vec<(&str, &str, Option<u64>)> = log[0]
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status.as_str(), f.added))
            .collect();
        files.sort();
        assert_eq!(
            files,
            vec![("a.txt", "M", Some(1)), ("b.txt", "A", Some(1))]
        );
        assert_eq!(log[1].sha, start);
        let blame = repo.blame("a.txt").unwrap();
        let sha_of = |line: usize| {
            blame
                .iter()
                .find(|r| r.line <= line && line < r.line + r.count)
                .and_then(|r| r.sha.clone())
        };
        assert_eq!(sha_of(3), Some(end.clone()));
        assert_eq!(sha_of(4), None);
        assert!(sha_of(1).is_some() && sha_of(1) != Some(end.clone()));
        // a file the last checkpoint doesn't have
        t.write("c.txt", "x\ny\n");
        assert_eq!(
            repo.blame("c.txt").unwrap(),
            vec![BlameRange {
                line: 1,
                count: 2,
                sha: None
            }]
        );
    }

    #[test]
    fn a_restore_puts_files_and_the_staged_state_back_and_can_be_undone() {
        let t = TestRepo::new("restore");
        let repo = t.repo();
        t.write("a.txt", "one\nstaged\n");
        t.git(&["add", "a.txt"]);
        t.write("a.txt", "one\nstaged\nunstaged\n");
        let start = repo.save("start", &turn(unix_now() + 5)).unwrap().sha;
        t.write("a.txt", "agent\n");
        t.write("made/by/agent.txt", "x\n");
        t.git(&["add", "-A"]);
        t.write("ignored/cache", "keep me");
        repo.save("end", &turn(10)).unwrap();
        // (what a restore needs survives git gc)
        t.git(&["gc", "-q", "--prune=now"]);
        let plan = repo.plan_restore(&start).unwrap();
        assert_eq!(plan.delete, vec!["made/by/agent.txt".to_owned()]);
        assert_eq!(plan.restore, vec!["a.txt".to_owned()]);
        let done = repo.restore(&plan, false).unwrap();
        assert!(done.index_restored);
        assert_eq!(t.read("a.txt").as_deref(), Some("one\nstaged\nunstaged\n"));
        assert!(t.read("made/by/agent.txt").is_none());
        assert!(!t.dir.join("made").exists());
        assert_eq!(t.read("ignored/cache").as_deref(), Some("keep me"));
        assert_eq!(t.git(&["show", ":a.txt"]), "one\nstaged");
        // and back
        let plan = repo.plan_restore(&done.undo).unwrap();
        repo.restore(&plan, false).unwrap();
        assert_eq!(t.read("a.txt").as_deref(), Some("agent\n"));
        assert_eq!(t.read("made/by/agent.txt").as_deref(), Some("x\n"));
    }

    #[test]
    fn the_branch_moves_back_only_when_that_loses_nothing() {
        let t = TestRepo::new("branch");
        let repo = t.repo();
        let before = t.git(&["rev-parse", "HEAD"]);
        let start = repo.save("start", &turn(unix_now() + 5)).unwrap().sha;
        t.write("a.txt", "committed by the agent\n");
        t.git(&["commit", "-q", "-am", "agent's commit"]);
        let agent_commit = t.git(&["rev-parse", "HEAD"]);
        repo.save("end", &turn(10)).unwrap();
        let plan = repo.plan_restore(&start).unwrap();
        assert!(plan.can_move_branch, "{:?}", plan.why_not);
        assert_eq!(plan.commits_since.len(), 1);
        assert_eq!(plan.commits_since[0].subject, "agent's commit");
        // files only: the branch stays
        let plan_files = repo.plan_restore(&start).unwrap();
        repo.restore(&plan_files, false).unwrap();
        assert_eq!(t.git(&["rev-parse", "HEAD"]), agent_commit);
        // pushed: it won't move it
        t.git(&["update-ref", "refs/remotes/origin/main", &agent_commit]);
        let plan = repo.plan_restore(&start).unwrap();
        assert!(!plan.can_move_branch);
        assert!(repo.restore(&plan, true).is_err());
        t.git(&["update-ref", "-d", "refs/remotes/origin/main"]);
        let plan = repo.plan_restore(&start).unwrap();
        let done = repo.restore(&plan, true).unwrap();
        assert!(done.branch_moved);
        assert_eq!(t.git(&["rev-parse", "HEAD"]), before);
        assert_eq!(t.read("a.txt").as_deref(), Some("one\ntwo\n"));
        // the commit it dropped is kept by the undo checkpoint
        assert!(t
            .git(&["rev-list", &done.undo])
            .lines()
            .any(|sha| sha == agent_commit));
    }

    #[test]
    fn worktrees_have_their_own_chain() {
        let t = TestRepo::new("worktrees");
        let wt = t.dir.join(".wt").join("feature");
        t.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            wt.to_str().unwrap(),
        ]);
        let main = t.repo();
        let linked = Repo::open(wt.to_str().unwrap()).unwrap();
        assert_eq!(main.reference, "refs/zellij/checkpoints/main");
        assert_eq!(linked.reference, "refs/zellij/checkpoints/wt-feature");
        fs::write(wt.join("w.txt"), "w\n").unwrap();
        linked.save("end", &turn(1)).unwrap();
        assert!(main.tip().is_none());
        assert!(linked.log(5).unwrap()[0]
            .files
            .iter()
            .any(|f| f.path == "w.txt"));
    }

    #[test]
    fn a_long_chain_is_pruned_and_stays_whole() {
        let t = TestRepo::new("prune");
        let repo = t.repo();
        for i in 0..(MAX_CHAIN + 1) {
            t.write("a.txt", &format!("{}\n", i));
            repo.save("end", &turn(i as u64)).unwrap();
        }
        let tip = repo.tip().unwrap();
        let length = repo
            .git(&["rev-list", "--first-parent", "--count", &tip])
            .unwrap()
            .parse::<usize>()
            .unwrap();
        // (the kept ones, then the HEAD the oldest kept one was made on)
        assert!(length <= KEEP + 2, "{}", length);
        assert_eq!(repo.log(1).unwrap()[0].turn_start, Some(MAX_CHAIN as u64));
    }

    #[test]
    fn a_turn_s_start_leaves_out_what_the_agent_changed_already() {
        let t = TestRepo::new("late");
        let repo = t.repo();
        t.write("before.txt", "made between turns\n");
        // (the files are written before the turn starts, as far as their time goes)
        std::thread::sleep(std::time::Duration::from_millis(2100));
        let start = unix_now();
        t.write("agent.txt", "the agent was quick\n");
        t.write("a.txt", "one\nchanged by the agent\n");
        let saved = repo
            .save(
                "start",
                &Turn {
                    turn_start: Some(start),
                    ..turn(start)
                },
            )
            .unwrap();
        let files = t.git(&["ls-tree", "-r", "--name-only", &saved.sha]);
        assert!(files.contains("before.txt"));
        assert!(!files.contains("agent.txt"));
        assert_eq!(
            t.git(&["show", &format!("{}:a.txt", saved.sha)]),
            "one\ntwo"
        );
        let end = repo.save("end", &turn(start)).unwrap();
        assert!(end.created);
        let log = repo.log(5).unwrap();
        let mut files: Vec<&str> = log[0].files.iter().map(|f| f.path.as_str()).collect();
        files.sort();
        assert_eq!(files, vec!["a.txt", "agent.txt"]);
    }

    #[test]
    fn its_message_says_its_turn() {
        let meta = Meta {
            kind: "end".to_owned(),
            turn: turn(42),
            created: Some(43),
            head: None,
            index_tree: Some("abc".to_owned()),
        };
        assert_eq!(Meta::parse(&meta.message()), meta);
    }
}
