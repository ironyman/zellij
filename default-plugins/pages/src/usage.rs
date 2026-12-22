//! How much of the Claude subscription's usage limits is used, for AI tasks that wait until there
//! is usage left (see `zellij_utils::claude_usage`, which the `ai` system meters use too).
//!
//! A reading is shared with the sessions (and their meters) through the plugin's cache folder,
//! so that they do not all run the command.

use std::collections::BTreeMap;
use std::fs;

use zellij_tile::prelude::run_command;
use zellij_utils::claude_usage::{self, COMMAND, FILE_NAME};
pub use zellij_utils::claude_usage::{
    ClaudeUsage as Usage, CHECK_TIMEOUT_SECONDS, SHOWN_CHECK_INTERVAL_SECONDS,
};

const CONTEXT_KEY: &str = "command_palette_claude_usage";

/// Reads the usage. The result arrives as a `RunCommandResult` event that should be passed to
/// `handle_result`.
pub fn start_check() {
    let mut context = BTreeMap::new();
    context.insert(CONTEXT_KEY.to_owned(), String::new());
    run_command(COMMAND, context);
}

/// The reading, if this result belongs to `start_check`.
pub fn handle_result(
    stdout: &[u8],
    stderr: &[u8],
    context: &BTreeMap<String, String>,
    now: u64,
) -> Option<Result<Usage, String>> {
    context.get(CONTEXT_KEY)?;
    let stdout = String::from_utf8_lossy(stdout);
    Some(
        claude_usage::parse_report(&stdout, now)
            .ok_or_else(|| claude_usage::failure_reason(&String::from_utf8_lossy(stderr))),
    )
}

fn file_path() -> String {
    format!("/cache/{}", FILE_NAME)
}

/// The reading another session (or this one) saved last.
pub fn load() -> Option<Usage> {
    Usage::from_file(&fs::read_to_string(file_path()).ok()?)
}

pub fn save(usage: &Usage) {
    if let Err(e) = fs::write(file_path(), usage.to_file()) {
        eprintln!("Failed to save the Claude usage: {}", e);
    }
}
