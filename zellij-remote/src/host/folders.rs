//! Listing a folder on the computer (`fs.list`), for a device picking where a new tab or agent
//! session starts: the names in it, which are folders, and the files' sizes - never what a file
//! holds (reading files is `file.read`'s, of what a pane shows: see `files`). A device can
//! already open a tab in any folder it names; this lets it find the name.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use serde_json::{json, Value};

/// The most entries a listing has (the folders first).
pub const MAX_ENTRIES: usize = 2000;

/// Where a path a device typed is: `~` is the home folder, as is an empty path, and a relative
/// path is in the home folder.
pub fn resolve(text: &str, home: &Path) -> PathBuf {
    let text = text.trim();
    if text.is_empty() || text == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return home.join(rest);
    }
    // (`C:` is the folder the process is in on that drive, not its root)
    if cfg!(windows) && text.len() == 2 && text.ends_with(':') {
        return PathBuf::from(format!("{}\\", text));
    }
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        home.join(path)
    }
}

/// `{path, parent, entries: [{name, dir, size, modified}], more}`: the folder's entries, the
/// folders first then by name (case ignored), hidden ones included.
pub fn list(text: &str, home: &Path) -> Result<Value> {
    let path = resolve(text, home);
    let mut entries: Vec<(bool, String, Option<u64>, Option<u64>)> = std::fs::read_dir(&path)
        .with_context(|| format!("cannot list {}", path.display()))?
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            // (a link to a folder is a folder here: it is followed)
            let metadata = std::fs::metadata(entry.path()).ok();
            let dir = metadata.as_ref().is_some_and(|m| m.is_dir());
            let size = metadata.as_ref().filter(|m| m.is_file()).map(|m| m.len());
            let modified = metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            (dir, name, size, modified)
        })
        .collect();
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    let more = entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    let entries: Vec<Value> = entries
        .into_iter()
        .map(|(dir, name, size, modified)| {
            json!({"name": name, "dir": dir, "size": size, "modified": modified})
        })
        .collect();
    Ok(json!({
        "path": path.display().to_string(),
        "parent": path.parent().map(|p| p.display().to_string()),
        "separator": std::path::MAIN_SEPARATOR.to_string(),
        "home": home.display().to_string(),
        "entries": entries,
        "more": more,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new empty folder, removed when dropped.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "zellij-remote-folders-{}-{}",
                name,
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn paths_are_resolved_as_in_a_shell() {
        let home = Path::new(if cfg!(windows) {
            "C:\\Users\\me"
        } else {
            "/home/me"
        });
        assert_eq!(resolve("", home), home);
        assert_eq!(resolve("~", home), home);
        assert_eq!(resolve("~/src", home), home.join("src"));
        assert_eq!(resolve("src", home), home.join("src"));
        let absolute = if cfg!(windows) {
            "D:\\work"
        } else {
            "/srv/work"
        };
        assert_eq!(resolve(absolute, home), PathBuf::from(absolute));
        if cfg!(windows) {
            assert_eq!(resolve("D:", home), PathBuf::from("D:\\"));
        }
    }

    #[test]
    fn a_listing_has_the_folders_first() {
        let dir = TempDir::new("listing");
        std::fs::create_dir(dir.path().join("zeta")).unwrap();
        std::fs::create_dir(dir.path().join("Alpha")).unwrap();
        std::fs::write(dir.path().join("b.txt"), "hello").unwrap();
        std::fs::write(dir.path().join("a.txt"), "").unwrap();
        let listing = list(&dir.path().display().to_string(), Path::new("/")).unwrap();
        let names: Vec<(&str, bool)> = listing["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["name"].as_str().unwrap(), e["dir"].as_bool().unwrap()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Alpha", true),
                ("zeta", true),
                ("a.txt", false),
                ("b.txt", false)
            ]
        );
        assert_eq!(listing["entries"][3]["size"], 5);
        assert_eq!(listing["more"], false);
    }

    #[test]
    fn a_missing_folder_says_so() {
        let dir = TempDir::new("missing");
        let missing = dir.path().join("nope");
        assert!(list(&missing.display().to_string(), Path::new("/")).is_err());
    }
}
