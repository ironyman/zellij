//! Live handoff (`zellij handoff`): a new server takes a session over from the running one, with
//! its terminals and the programs in them, eg. to upgrade Zellij without ending them. The servers,
//! the clients and the command line follow each other through files in a folder made for it; what
//! the servers do is in `zellij_server::handoff`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Tells a server the folder of the handoff it is to take a session over in.
pub const FOLDER_ENV_VAR: &str = "ZELLIJ_HANDOFF_FOLDER";

/// The new server runs and waits for the session.
pub const READY: &str = "ready";
/// The new server has the terminals: clients can attach.
pub const DONE: &str = "done";
/// It did not work: why.
pub const FAILED: &str = "failed";

/// How long clients wait for the new server.
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(60);

const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Folders of handoffs older than this are removed.
const KEEP_FOLDERS: Duration = Duration::from_secs(24 * 60 * 60);

/// Makes the folder of a new handoff, and removes those of old ones.
pub fn new_folder() -> std::io::Result<PathBuf> {
    let folders = crate::consts::ZELLIJ_CACHE_DIR.join("handoff");
    if let Ok(entries) = std::fs::read_dir(&folders) {
        for entry in entries.flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .map_or(false, |age| age > KEEP_FOLDERS);
            if old {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let folder = folders.join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&folder)?;
    Ok(folder)
}

/// Writes a file others wait for: they never see it half written.
pub fn write_file(folder: &Path, name: &str, contents: &[u8]) -> std::io::Result<()> {
    let part = folder.join(format!("{}.part", name));
    std::fs::write(&part, contents)?;
    std::fs::rename(part, folder.join(name))
}

/// Waits for the file `name`: an error says why it will not come.
pub fn wait_for(folder: &Path, name: &str, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        if folder.join(name).exists() {
            return Ok(());
        }
        if let Ok(reason) = std::fs::read_to_string(folder.join(FAILED)) {
            return Err(reason);
        }
        if started.elapsed() >= timeout {
            return Err("it took too long".to_owned());
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_ends_with_the_file_the_reason_or_the_timeout() {
        let folder = tempfile::tempdir().unwrap();
        let wait = || wait_for(folder.path(), DONE, Duration::from_millis(50));
        assert!(wait().unwrap_err().contains("too long"));
        write_file(folder.path(), FAILED, b"no such program").unwrap();
        assert_eq!(wait(), Err("no such program".to_owned()));
        write_file(folder.path(), DONE, b"").unwrap();
        assert_eq!(wait(), Ok(()));
    }
}
