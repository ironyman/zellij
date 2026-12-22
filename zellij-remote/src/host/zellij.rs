//! Zellij, driven through its CLI: the sessions, their panes, typing into a pane, and following
//! what a pane shows (`zellij subscribe`).

use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};

/// How much a device may write to a pane at once (it is passed on the command line).
const MAX_INPUT_BYTES: usize = 4096;
pub const MAX_MESSAGE_CHARS: usize = 16_000;
/// (generous: a busy session can take a few seconds to take a command, and a command that
/// timed out may still have been carried out - typed twice, if it is sent again)
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a session started in the background has to show up as running.
const START_SESSION_TIMEOUT: Duration = Duration::from_secs(10);
/// The AI agents Zellij can open in a tab (`zellij action new-agent-tab`)
pub const AI_AGENTS: [&str; 4] = ["claude", "codex", "opencode", "antigravity"];

#[derive(Clone)]
pub struct Zellij {
    pub program: String,
}

/// A pane id as Zellij takes it: `terminal_3`, `plugin_2` or `3`. Anything else is refused, so
/// that nothing a device sends can pass for an option.
pub fn check_pane_id(pane: &str) -> Result<&str> {
    let number = pane
        .strip_prefix("terminal_")
        .or_else(|| pane.strip_prefix("plugin_"))
        .unwrap_or(pane);
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid pane id");
    }
    Ok(pane)
}

pub fn check_session_name(session: &str) -> Result<&str> {
    if session.is_empty() || session.starts_with('-') || session.chars().any(char::is_control) {
        bail!("invalid session name");
    }
    Ok(session)
}

/// Parses `zellij list-sessions --no-formatting`: `<name> [Created <when> ago] (current)`, with
/// `(EXITED - attach to resurrect)` for sessions that can be resurrected.
pub fn parse_sessions(output: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let name = match line.find(" [Created") {
                Some(end) => &line[..end],
                None => line.split_whitespace().next()?,
            };
            if name.is_empty() {
                return None;
            }
            Some(json!({
                "name": name,
                "current": line.ends_with("(current)"),
                "exited": line.contains("EXITED"),
            }))
        })
        .collect()
}

/// The panes of `zellij action list-panes --all --json`, as devices get them.
pub fn parse_panes(output: &str) -> Result<Vec<Value>> {
    let entries: Vec<Value> =
        serde_json::from_str(output).context("unexpected list-panes output")?;
    Ok(entries
        .iter()
        .filter(|entry| entry["is_selectable"].as_bool().unwrap_or(true))
        .map(|entry| {
            let plugin = entry["is_plugin"].as_bool().unwrap_or(false);
            let id = entry["id"].as_u64().unwrap_or(0);
            json!({
                "id": format!("{}_{}", if plugin { "plugin" } else { "terminal" }, id),
                "kind": if plugin { "plugin" } else { "terminal" },
                "title": entry["title"],
                "tab_name": entry["tab_name"],
                "tab_position": entry["tab_position"],
                "command": entry.get("pane_command").cloned().unwrap_or(Value::Null),
                "cwd": entry.get("pane_cwd").cloned().unwrap_or(Value::Null),
                "focused": entry["is_focused"],
                "floating": entry["is_floating"],
                "exited": entry["exited"],
                "rows": entry["pane_content_rows"],
                "columns": entry["pane_content_columns"],
            })
        })
        .collect())
}

impl Zellij {
    fn command(&self, session: Option<&str>) -> Command {
        let mut command = Command::new(&self.program);
        if let Some(session) = session {
            command.arg("--session").arg(session);
        }
        // the bridge was started from a session (and may outlive it): what it runs is only about
        // the session it names, not that one (eg. `list-sessions` would call it current)
        for var in ["ZELLIJ", "ZELLIJ_SESSION_NAME", "ZELLIJ_PANE_ID"] {
            command.env_remove(var);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // (no console window flashing up for every command)
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        command
    }

    async fn run(&self, session: Option<&str>, args: &[&str]) -> Result<String> {
        let mut command = self.command(session);
        command.args(args);
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .map_err(|_| anyhow!("zellij {} timed out", args.join(" ")))?
            .with_context(|| format!("failed to run {}", self.program))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            let message = if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            };
            bail!("zellij {}: {}", args.first().unwrap_or(&""), message.trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Starts a session in the background, with no terminal attached: an exited one comes back
    /// from its saved layout (its panes' commands run again as the resurrection settings say),
    /// any other name is a new session. Nothing to do for one that runs. Returns once it runs.
    pub async fn start_session(&self, session: &str) -> Result<()> {
        let session = check_session_name(session)?;
        let running = |sessions: &[Value]| {
            sessions
                .iter()
                .any(|s| s["name"] == session && s["exited"] == false)
        };
        if running(&self.sessions().await?) {
            return Ok(());
        }
        self.run(None, &["attach", "--create-background", session])
            .await?;
        // (the command returns once it asked for the session: the server may still be starting)
        let deadline = tokio::time::Instant::now() + START_SESSION_TIMEOUT;
        loop {
            if running(&self.sessions().await?) {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                bail!("session {} did not start", session);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    pub async fn sessions(&self) -> Result<Vec<Value>> {
        match self.run(None, &["list-sessions", "--no-formatting"]).await {
            Ok(output) => Ok(parse_sessions(&output)),
            // (it fails when there are none)
            Err(e) if e.to_string().contains("No active zellij sessions") => Ok(vec![]),
            Err(e) => Err(e),
        }
    }

    pub async fn panes(&self, session: &str) -> Result<Vec<Value>> {
        let session = check_session_name(session)?;
        let output = self
            .run(Some(session), &["action", "list-panes", "--all", "--json"])
            .await?;
        parse_panes(&output)
    }

    /// Writes bytes to a pane as if typed (eg. escape sequences for keys).
    pub async fn write(&self, session: &str, pane: &str, data: &[u8]) -> Result<()> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        for chunk in data.chunks(MAX_INPUT_BYTES) {
            let bytes: Vec<String> = chunk.iter().map(u8::to_string).collect();
            let mut args = vec!["action", "write", "--pane-id", pane];
            args.extend(bytes.iter().map(String::as_str));
            self.run(Some(session), &args).await?;
        }
        Ok(())
    }

    pub async fn send_keys(&self, session: &str, pane: &str, keys: &[String]) -> Result<()> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        if keys.is_empty() || keys.iter().any(|key| key.starts_with('-')) {
            bail!("invalid keys");
        }
        let mut args = vec!["action", "send-keys", "--pane-id", pane, "--"];
        args.extend(keys.iter().map(String::as_str));
        self.run(Some(session), &args).await.map(|_| ())
    }

    /// Opens a new tab in a session (named, and in a folder, when given), and returns its panes:
    /// the panes that were not there before.
    pub async fn new_tab(
        &self,
        session: &str,
        name: Option<&str>,
        cwd: Option<&str>,
    ) -> Result<Vec<Value>> {
        let session = check_session_name(session)?;
        for text in [name, cwd].into_iter().flatten() {
            if text.chars().any(char::is_control) {
                bail!("invalid tab name or folder");
            }
        }
        // (`--name=...`: a value that starts with a dash is not taken for an option)
        let mut args = vec!["action".to_owned(), "new-tab".to_owned()];
        if let Some(name) = name {
            args.push(format!("--name={}", name));
        }
        if let Some(cwd) = cwd {
            args.push(format!("--cwd={}", cwd));
        }
        self.open_tab(session, &args).await
    }

    /// Opens a new tab running an AI agent (`claude`, `codex`, `opencode` or `antigravity`, with
    /// the command Zellij found for it), in a folder when given (else the focused pane's), and
    /// returns its panes. None when the agent isn't installed: Zellij then opens nothing.
    pub async fn new_agent_tab(
        &self,
        session: &str,
        agent: &str,
        cwd: Option<&str>,
    ) -> Result<Vec<Value>> {
        let session = check_session_name(session)?;
        if !AI_AGENTS.contains(&agent) {
            bail!("unknown AI agent");
        }
        if cwd.map_or(false, |cwd| cwd.chars().any(char::is_control)) {
            bail!("invalid folder");
        }
        let mut args = vec![
            "action".to_owned(),
            "new-agent-tab".to_owned(),
            agent.to_owned(),
        ];
        if let Some(cwd) = cwd {
            args.push(format!("--cwd={}", cwd));
        }
        let panes = self.open_tab(session, &args).await?;
        if panes.is_empty() {
            bail!("{} isn't installed on this computer", agent);
        }
        Ok(panes)
    }

    /// Runs a command that opens a tab (`args`), and returns the panes that were not there before.
    async fn open_tab(&self, session: &str, args: &[String]) -> Result<Vec<Value>> {
        let before: Vec<Value> = self
            .panes(session)
            .await?
            .into_iter()
            .map(|p| p["id"].clone())
            .collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run(Some(session), &args).await?;
        // (its panes may take a moment to be listed)
        for attempt in 0..5 {
            let mut new: Vec<Value> = self
                .panes(session)
                .await?
                .into_iter()
                .filter(|p| !before.contains(&p["id"]))
                .collect();
            if !new.is_empty() || attempt == 4 {
                new.sort_by_key(|p| p["kind"] != "terminal");
                return Ok(new);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(vec![])
    }

    pub async fn focus(&self, session: &str, pane: &str) -> Result<()> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        self.run(Some(session), &["action", "focus-pane-id", pane])
            .await
            .map(|_| ())
    }

    /// Types a message into a pane (eg. Claude Code's prompt), and submits it with Enter. Text of
    /// more than one line is pasted (bracketed), so that its new lines do not submit it early.
    pub async fn send_message(
        &self,
        session: &str,
        pane: &str,
        text: &str,
        submit: bool,
    ) -> Result<()> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        if text.chars().count() > MAX_MESSAGE_CHARS {
            bail!("the message is too long");
        }
        if !text.is_empty() {
            let action = if text.contains('\n') {
                "paste"
            } else {
                "write-chars"
            };
            self.run(
                Some(session),
                &["action", action, "--pane-id", pane, "--", text],
            )
            .await?;
        }
        if submit {
            // (TUIs may take a moment to take a paste in)
            tokio::time::sleep(Duration::from_millis(150)).await;
            self.write(session, pane, b"\r").await?;
        }
        Ok(())
    }

    /// What a pane shows now, as plain text (one string per row of its viewport).
    pub async fn screen(&self, session: &str, pane: &str) -> Result<Vec<String>> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        let mut command = self.command(Some(session));
        command.args(["subscribe", "--format", "json", "--pane-id", pane]);
        let child = command
            .spawn()
            .with_context(|| format!("failed to run {}", self.program))?;
        let mut subscription = Subscription::of(child);
        let first = async {
            while let Some(event) = subscription.next().await {
                match event["event"].as_str() {
                    Some("pane_update") => return Ok(event),
                    Some("pane_closed") => bail!("the pane closed"),
                    _ => {},
                }
            }
            bail!("no such pane")
        };
        // (the subscription, and with it `zellij subscribe`, ends when dropped)
        let event = tokio::time::timeout(COMMAND_TIMEOUT, first)
            .await
            .map_err(|_| anyhow!("zellij subscribe timed out"))??;
        Ok(event["viewport"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| row.as_str().unwrap_or("").to_owned())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// The folder a pane's shell is in, as Zellij lists it.
    pub async fn pane_cwd(&self, session: &str, pane: &str) -> Result<Option<String>> {
        let pane = check_pane_id(pane)?;
        let id = if pane.contains('_') {
            pane.to_owned()
        } else {
            format!("terminal_{}", pane)
        };
        Ok(self
            .panes(session)
            .await?
            .into_iter()
            .find(|p| p["id"] == id.as_str())
            .and_then(|p| p["cwd"].as_str().map(str::to_owned)))
    }

    /// Follows what a pane shows: `zellij subscribe` prints a JSON line per render. With a
    /// `size`, the pane's tab is fitted to it, as for a terminal of that size;
    /// [`Subscription::resize`] changes it.
    pub fn subscribe(
        &self,
        session: &str,
        pane: &str,
        scrollback: Option<usize>,
        size: Option<PaneSize>,
    ) -> Result<Subscription> {
        let (session, pane) = (check_session_name(session)?, check_pane_id(pane)?);
        let mut command = self.command(Some(session));
        command.args(["subscribe", "--format", "json", "--ansi", "--pane-id", pane]);
        if let Some(lines) = scrollback {
            command.arg("--scrollback").arg(lines.to_string());
        }
        if let Some(size) = size {
            command
                .arg("--size")
                .arg(size.to_string())
                .stdin(Stdio::piped());
        }
        let child = command
            .spawn()
            .with_context(|| format!("failed to run {}", self.program))?;
        Ok(Subscription::of(child))
    }
}

/// The size a device views a pane at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaneSize {
    pub columns: u16,
    pub rows: u16,
}

impl PaneSize {
    pub const MAX: u16 = 1000;

    /// `columns` and `rows`, from a device's params.
    pub fn from_params(params: &Value) -> Result<Option<PaneSize>> {
        let (columns, rows) = (&params["columns"], &params["rows"]);
        if columns.is_null() && rows.is_null() {
            return Ok(None);
        }
        let dimension = |value: &Value, name: &str| {
            value
                .as_u64()
                .filter(|n| (1..=Self::MAX as u64).contains(n))
                .map(|n| n as u16)
                .ok_or_else(|| anyhow!("{name}: expected 1 to {}", Self::MAX))
        };
        Ok(Some(PaneSize {
            columns: dimension(columns, "columns")?,
            rows: dimension(rows, "rows")?,
        }))
    }
}

impl std::fmt::Display for PaneSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}x{}", self.columns, self.rows)
    }
}

pub struct Subscription {
    // (killed when dropped)
    #[allow(dead_code)]
    child: Child,
    /// (only when viewed at a size)
    stdin: Option<ChildStdin>,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

impl Subscription {
    fn of(mut child: Child) -> Self {
        let stdout = child.stdout.take().expect("piped");
        let stdin = child.stdin.take();
        Subscription {
            child,
            stdin,
            lines: BufReader::new(stdout).lines(),
        }
    }

    /// Views the pane at another size (only a subscription made with a size can be resized).
    pub async fn resize(&mut self, size: PaneSize) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("not attached with a size"))?;
        stdin.write_all(format!("{size}\n").as_bytes()).await?;
        stdin.flush().await?;
        Ok(())
    }

    /// The next event (`pane_update` or `pane_closed`), or `None` when it ended.
    pub async fn next(&mut self) -> Option<Value> {
        loop {
            let line = self.lines.next_line().await.ok()??;
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                return Some(value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pane_sizes_are_checked() {
        assert_eq!(PaneSize::from_params(&json!({})).unwrap(), None);
        assert_eq!(
            PaneSize::from_params(&json!({"columns": 60, "rows": 30})).unwrap(),
            Some(PaneSize {
                columns: 60,
                rows: 30
            })
        );
        assert!(PaneSize::from_params(&json!({"columns": 60})).is_err());
        assert!(PaneSize::from_params(&json!({"columns": 0, "rows": 30})).is_err());
        assert!(PaneSize::from_params(&json!({"columns": 60, "rows": "--x"})).is_err());
        assert!(PaneSize::from_params(&json!({"columns": 5000, "rows": 30})).is_err());
        assert_eq!(
            PaneSize {
                columns: 60,
                rows: 30
            }
            .to_string(),
            "60x30"
        );
    }

    #[test]
    fn pane_ids_and_session_names_are_checked() {
        assert!(check_pane_id("terminal_3").is_ok());
        assert!(check_pane_id("plugin_12").is_ok());
        assert!(check_pane_id("7").is_ok());
        assert!(check_pane_id("--help").is_err());
        assert!(check_pane_id("terminal_").is_err());
        assert!(check_pane_id("terminal_3 4").is_err());
        assert!(check_session_name("wise-cactus").is_ok());
        assert!(check_session_name("-s").is_err());
        assert!(check_session_name("").is_err());
    }

    #[test]
    fn sessions_are_listed() {
        let sessions = parse_sessions(
            "wise-cactus [Created 2h 3m ago] (current)\nold one [Created 3days ago] (EXITED - attach to resurrect)\n\n",
        );
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0]["name"], "wise-cactus");
        assert_eq!(sessions[0]["current"], true);
        assert_eq!(sessions[1]["name"], "old one");
        assert_eq!(sessions[1]["exited"], true);
    }

    #[test]
    fn panes_are_listed() {
        let panes = parse_panes(
            r#"[{"id":1,"is_plugin":false,"is_focused":true,"is_fullscreen":false,"is_floating":false,
                 "is_suppressed":false,"title":"pwsh","exited":false,"exit_status":null,"is_held":false,
                 "pane_x":0,"pane_content_x":1,"pane_y":0,"pane_content_y":1,"pane_rows":20,
                 "pane_content_rows":18,"pane_columns":80,"pane_content_columns":78,
                 "is_selectable":true,"tab_id":0,"tab_position":0,"tab_name":"Tab #1",
                 "pane_command":"pwsh","pane_cwd":"C:\\src"},
                {"id":0,"is_plugin":true,"title":"tab-bar","is_selectable":false,"tab_id":0,
                 "tab_position":0,"tab_name":"Tab #1"}]"#,
        )
        .unwrap();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0]["id"], "terminal_1");
        assert_eq!(panes[0]["cwd"], "C:\\src");
        assert_eq!(panes[0]["rows"], 18);
        assert_eq!(panes[0]["focused"], true);
    }
}
