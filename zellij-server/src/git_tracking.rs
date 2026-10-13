//! Records the git projects panes go to (see `zellij_utils::git_projects`), when the
//! `git_tracking` option is on.
//!
//! The working directory of a pane changes on the pty thread, so finding the root of its
//! repository (a few file system checks, which can be slow on a network drive) and saving it are
//! left to a thread of their own.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use zellij_utils::consts::ZELLIJ_CACHE_DIR;
use zellij_utils::git_projects;

/// Mirrors the `git_tracking` option. Set from the server thread.
static ENABLED: AtomicBool = AtomicBool::new(true);

static RECORDER: OnceLock<Mutex<Sender<(u32, PathBuf)>>> = OnceLock::new();

pub fn configure(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// The working directory of the terminal pane `terminal_id` changed to `cwd`.
pub fn cwd_changed(terminal_id: u32, cwd: PathBuf) {
    // (tests would record their folders in the user's file)
    if cfg!(test) || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let recorder = RECORDER.get_or_init(|| Mutex::new(start_recorder()));
    if let Ok(sender) = recorder.lock() {
        let _ = sender.send((terminal_id, cwd));
    }
}

fn start_recorder() -> Sender<(u32, PathBuf)> {
    let (sender, receiver) = channel::<(u32, PathBuf)>();
    let spawned = std::thread::Builder::new()
        .name("git_tracking".to_owned())
        .spawn(move || {
            let file = git_projects::cache_file_path(&ZELLIJ_CACHE_DIR);
            let temporary_suffix = std::process::id().to_string();
            // the project each pane is in: moving around inside of it is not opening it again
            let mut roots: HashMap<u32, Option<PathBuf>> = HashMap::new();
            for (terminal_id, cwd) in receiver {
                let root = git_projects::find_root(&cwd);
                if roots.get(&terminal_id) == Some(&root) {
                    continue;
                }
                roots.insert(terminal_id, root.clone());
                let Some(root) = root else {
                    continue;
                };
                let root = root.to_string_lossy().to_string();
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if let Err(e) = git_projects::update(&file, &temporary_suffix, |projects| {
                    git_projects::opened(projects, &root, now)
                }) {
                    log::error!("{}", e);
                }
            }
        });
    if let Err(e) = spawned {
        log::error!("Failed to start recording git projects: {}", e);
    }
    sender
}
