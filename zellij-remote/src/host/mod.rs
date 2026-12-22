//! The bridge, as Zellij runs it: `zellij --remote <palette cache folder> <command>`, which the
//! command palette's "Zellij Remote" items run.
//!
//! - `setup [--server <url>] [--no-bridge]`: registers with the server (once), then pairs a
//!   device and starts the bridge (unless `--no-bridge`: the palette starts it, owned by its
//!   session).
//! - `pair [--no-bridge]`: shows a pairing code and QR code, and waits for a device to pair with
//!   it.
//! - `run [--owned] [--session <name>]`: the bridge itself (one at a time: a lock file sees to
//!   it). With `--owned`, it belongs to the session that ran it (see `owned`).
//! - `start` / `stop`: starts it in the background (if it is not running) / stops it.
//! - `restart`: stops it and starts it again (belonging to no session), eg. after an option changed.
//! - `status` (`--json`: for the palette's Zellij Remote panel), `devices`, `disconnect <device id>`,
//!   `revoke <device id>`.
//! - `config [<option> [<value>]]`: lists the options in `bridge.json`, shows one, or sets one.
//! - `log [-f] [-n <lines>]`: prints the end of the bridge's log (and follows it with `-f`).
//!
//! `--no-wait`: setup, pair and status run inside Zellij do not wait for Enter before exiting (they
//! do when the palette runs them in a pane, which would close before they can be read).
//! `zellij bridge <command>` runs these with the palette's cache folder.

pub mod bridge;
pub mod claude_live;
pub mod config;
pub mod console_input;
pub mod files;
pub mod folders;
pub mod notify;
pub mod rpc;
pub mod state;
pub mod transcript;
pub mod zellij;

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use qrcode::render::unicode::Dense1x2;
use qrcode::QrCode;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::pairing;
use crate::wire::{self, decode, decode_key, encode};
use config::{Config, Files, PairedDevice, LOG_FILE, STATUS_FILE};

const LOCK_FILE: &str = "bridge.lock";
const PAIR_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Where `log!` writes: the log file, for an owned bridge (whose stderr is its session's, which
/// it may outlive), else stderr.
static LOG: std::sync::OnceLock<std::sync::Mutex<File>> = std::sync::OnceLock::new();

pub fn log_line(line: &str) {
    match LOG.get() {
        Some(file) => {
            if let Ok(mut file) = file.lock() {
                let _ = writeln!(file, "{}", line);
            }
        },
        None => eprintln!("{}", line),
    }
}

/// The time of day (UTC), for the log.
pub fn timestamp() -> String {
    let seconds = state::now() % 86400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// Runs a command; returns the exit code.
pub fn main(args: &[String]) -> i32 {
    let (Some(cache_dir), command) = (args.first(), args.get(1).map(String::as_str)) else {
        eprintln!("usage: zellij --remote <palette cache folder> setup|pair|run|start|stop|restart|status [--json]|devices|disconnect <id>|revoke <id>|config [<option> [<value>]]|log [-f] [-n <lines>] [--session <name>] [--no-wait]");
        return 2;
    };
    let files = Files {
        cache_dir: PathBuf::from(cache_dir),
    };
    let no_bridge = args.iter().skip(2).any(|arg| arg == "--no-bridge");
    let result = match command.unwrap_or("status") {
        "setup" => setup(&files, option(&args[2..], "--server"), !no_bridge),
        "pair" => pair(&files, !no_bridge),
        "run" => run(
            &files,
            starting_session(&args[2..]),
            args[2..].iter().any(|a| a == "--owned"),
        ),
        "start" => {
            start(&files, starting_session(&args[2..])).map(|message| println!("{}", message))
        },
        "stop" => stop(&files),
        "restart" => restart(&files),
        "config" => config_command(
            &files,
            args.get(2).map(String::as_str),
            args.get(3).map(String::as_str),
        ),
        "log" => show_log(
            &files,
            args[2..].iter().any(|a| a == "-f" || a == "--follow"),
            option(&args[2..], "-n")
                .or_else(|| option(&args[2..], "--lines"))
                .map(|n| {
                    n.parse()
                        .map_err(|_| anyhow!("-n needs a number of lines, not {}", n))
                })
                .transpose(),
        ),
        "status" if args[2..].iter().any(|a| a == "--json") => status_json(&files),
        "status" => status(&files),
        // (the palette asks this first, to know that the zellij it runs has Zellij Remote)
        "check" => {
            println!("zellij-remote {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        },
        "devices" => devices(&files),
        "disconnect" => match args.get(2) {
            Some(id) => disconnect(&files, id),
            None => Err(anyhow!("disconnect needs a device id (see `devices`)")),
        },
        "revoke" => match args.get(2) {
            Some(id) => revoke(&files, id),
            None => Err(anyhow!("revoke needs a device id (see `devices`)")),
        },
        // (the bridge's helper, see `console_input`: not for people)
        "console-input" => match args.get(2) {
            Some(pid) => console_input::helper_main(pid),
            None => Err(anyhow!("console-input needs a process id")),
        },
        other => Err(anyhow!("unknown command {}", other)),
    };
    let interactive = matches!(command, Some("setup" | "pair" | "status"))
        && !args[2..].iter().any(|a| a == "--json" || a == "--no-wait");
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Error: {:#}", e);
            1
        },
    };
    // (run from the palette in a pane, which would close before the result can be read)
    if interactive && std::env::var_os("ZELLIJ").is_some() {
        print!("\nPress Enter to close");
        let _ = io::stdout().flush();
        let _ = io::stdin().lock().read_line(&mut String::new());
    }
    code
}

fn zellij_program() -> String {
    std::env::current_exe()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "zellij".to_owned())
}

/// The session that starts the bridge: `--session <name>`, else the one this runs in.
fn starting_session(args: &[String]) -> Option<String> {
    option(args, "--session")
        .map(str::to_owned)
        .or_else(|| std::env::var("ZELLIJ_SESSION_NAME").ok())
        .filter(|session| !session.is_empty())
}

/// The value of `--name <value>` in the arguments.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// The server to register with: `--server`, else `ZELLIJ_REMOTE_SERVER`, else the default one.
fn server_url(flag: Option<&str>) -> String {
    let server = flag
        .map(str::to_owned)
        .or_else(|| std::env::var("ZELLIJ_REMOTE_SERVER").ok())
        .filter(|server| !server.trim().is_empty())
        .unwrap_or_else(|| config::DEFAULT_SERVER.to_owned());
    let server = server.trim();
    let server = if server.contains("://") {
        server.to_owned()
    } else {
        format!("http://{}", server)
    };
    server.trim_end_matches('/').to_owned()
}

fn ask(question: &str) -> Result<String> {
    print!("{}", question);
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_owned())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zellij".to_owned())
}

fn http_json(response: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Value> {
    match response {
        Ok(mut response) => Ok(response.body_mut().read_json()?),
        Err(ureq::Error::StatusCode(status)) => bail!("the server said {}", status),
        Err(e) => Err(e.into()),
    }
}

/// Registers with the server, then pairs a device and starts the bridge.
fn setup(files: &Files, server: Option<&str>, start_bridge: bool) -> Result<()> {
    println!("Zellij Remote: AI tasks and panes on your phone and watch.\n");
    let config = match files.load_config() {
        Ok(config) => {
            println!("Registered with {} as {}.", config.server, config.name);
            config
        },
        Err(_) => {
            let server = server_url(server);
            let name = host_name();
            let register = |key: Option<&str>| {
                let mut request = crate::wire::http().post(&format!("{}/v1/hosts", server));
                if let Some(key) = key {
                    request = request.header("x-registration-key", key);
                }
                request.send_json(json!({"name": name}))
            };
            println!("Registering with {}...", server);
            let key = std::env::var("ZELLIJ_REMOTE_REGISTRATION_KEY").ok();
            let answer = match register(key.as_deref()) {
                // the server takes registrations only with its key
                Err(ureq::Error::StatusCode(401)) => {
                    let key = ask("The server needs its registration key: ")?;
                    http_json(register(Some(&key)))
                },
                response => http_json(response),
            }
            .with_context(|| format!("could not register with {}", server))?;
            let config = Config::new(
                server,
                answer["token"]
                    .as_str()
                    .context("no token in the answer")?
                    .to_owned(),
                answer["host_id"].as_str().unwrap_or("").to_owned(),
                name,
            );
            files.save_config(&config)?;
            println!("Registered as {}.", config.name);
            config
        },
    };
    if start_bridge {
        println!("{}", start(files, starting_session(&[]))?);
    }
    let _ = config;
    println!();
    pair(files, false)
}

/// Shows a code, and waits for a device to pair with it.
fn pair(files: &Files, start_bridge: bool) -> Result<()> {
    let config = files.load_config()?;
    let identity = config.identity()?;
    let created = http_json(
        crate::wire::http()
            .post(&format!("{}/v1/hosts/me/pair-codes", config.server))
            .header("authorization", &format!("Bearer {}", config.token))
            .send_empty(),
    )?;
    let code_id = created["code_id"]
        .as_str()
        .context("no code in the answer")?
        .to_owned();
    // the secret never goes to the server
    let secret = pairing::random_code(pairing::SECRET_LENGTH);
    let qr = QrCode::new(pairing::link(&config.server, &code_id, &secret).as_bytes())?
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    println!("{}", qr);
    println!("Scan it with the Zellij Remote app, or enter:\n");
    println!("    server  {}", config.server);
    println!("    code    {}\n", pairing::display(&code_id, &secret));
    println!("Waiting for a device (the code works once, for 5 minutes)...");
    let runtime = tokio::runtime::Runtime::new()?;
    let device = runtime.block_on(wait_for_device(&config, &identity, &code_id, &secret))?;
    files.add_device(device.clone())?;
    println!("\nPaired with {} ({}).", device.name, device.platform);
    if start_bridge {
        println!("{}", start(files, starting_session(&[]))?);
    }
    Ok(())
}

async fn wait_for_device(
    config: &Config,
    identity: &crate::crypto::Identity,
    code_id: &str,
    secret: &str,
) -> Result<PairedDevice> {
    // (a second connection, which does not take over the running bridge's)
    let url = wire::ws_url(&config.server, &config.token, &[("purpose", "pair")])?;
    let (mut socket, _) = tokio_tungstenite::connect_async_tls_with_config(
        url.as_str(),
        None,
        false,
        Some(wire::tls_connector()),
    )
    .await
    .context("could not reach the server")?;
    let wait = async {
        while let Some(message) = socket.next().await {
            let Message::Text(text) = message? else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if message["t"] != "pair.request" || message["code_id"] != code_id {
                continue;
            }
            let request = message["req"].clone();
            let device_public = decode_key(message["device_public"].as_str().unwrap_or(""))?;
            let proof = decode(message["device_proof"].as_str().unwrap_or(""))?;
            if !pairing::check_device_proof(secret, &device_public, &proof) {
                let reject = json!({"t": "pair.reject", "req": request, "error": "wrong code"});
                socket.send(Message::text(reject.to_string())).await?;
                bail!(
                    "a device tried to pair with the wrong code: the code is used up, pair again"
                );
            }
            let host_public = identity.public_bytes();
            let accept = json!({
                "t": "pair.accept",
                "req": request,
                "host_public": encode(&host_public),
                "host_proof": encode(&pairing::host_proof(secret, &host_public, &device_public)),
            });
            socket.send(Message::text(accept.to_string())).await?;
            return Ok(PairedDevice {
                id: message["device_id"]
                    .as_str()
                    .context("no device id")?
                    .to_owned(),
                name: message["name"].as_str().unwrap_or("device").to_owned(),
                platform: message["platform"].as_str().unwrap_or("?").to_owned(),
                public: encode(&device_public),
                paired: state::now(),
            });
        }
        bail!("the server closed the connection")
    };
    match tokio::time::timeout(PAIR_TIMEOUT, wait).await {
        Ok(result) => result,
        Err(_) => bail!("no device paired in time"),
    }
}

/// The lock that keeps a second bridge from running.
fn lock(files: &Files) -> Result<Option<File>> {
    fs::create_dir_all(files.dir())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(files.path(LOCK_FILE))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

/// Runs the bridge. An owned one (`--owned`) belongs to the session that ran it, which keeps its
/// stdin open (see `ProcessOwnership` in zellij-server):
///
/// - it prints a line once it runs - or, when another session's bridge runs, which one - which
///   the session hands to the palette as the result;
/// - it logs to the log file rather than to the session;
/// - once its stdin closes (the session ended, or the server is gone), it stops - unless
///   `keep_running` is on, when it prints `detached` (so the session lets it be) and goes on.
fn run(files: &Files, session: Option<String>, owned: bool) -> Result<()> {
    let Some(_lock) = lock(files)? else {
        let state = ask_status(files);
        if let BridgeState::Unresponsive { .. } = state {
            // (one that hangs keeps the lock: say so, rather than that it runs)
            bail!("{}", summary(&state));
        }
        if owned {
            // (not a failure: the session that owns it stops it)
            println!("{}", summary(&state));
            return Ok(());
        }
        bail!("{}", summary(&state));
    };
    let _ = fs::remove_file(files.path(bridge::STOP_FILE));
    if owned {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(files.path(LOG_FILE))?;
        let _ = LOG.set(std::sync::Mutex::new(log));
    }
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(async {
        if owned {
            bridge::set_owner(session.clone());
            tokio::spawn(bridge::stop_with_owner(files.clone(), session.clone()));
            // the first line is what the palette shows: what came of the first connection
            let files = files.clone();
            let pid = Some(u64::from(std::process::id()));
            tokio::task::spawn_blocking(move || {
                let state =
                    settle(&files, |state| started(state, pid)).unwrap_or(BridgeState::NotRunning);
                let line = if started(&state, pid) {
                    format!("Started. {}", summary(&state))
                } else {
                    "Started the bridge; still connecting to the server.".to_owned()
                };
                println!("{} (log: {})", line, files.path(LOG_FILE).display());
                let _ = io::stdout().flush();
            });
        }
        bridge::run(files.clone(), zellij_program()).await
    });
    let _ = fs::remove_file(files.path(STATUS_FILE));
    rpc::remove(files);
    // Not a plain drop: that waits for the blocking pool, where `stop_with_owner` is still reading
    // stdin (which only closes when the owning session ends) - so a bridge that was asked to stop
    // would hang there forever, holding the lock, and no new bridge could start.
    runtime.shutdown_background();
    result
}

/// How long `start` and `stop` wait to see what came of them.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE_POLL: Duration = Duration::from_millis(200);

/// What the bridge is doing: from its lock, and then from what it answers (see `rpc`).
#[derive(Debug, PartialEq)]
enum BridgeState {
    NotRunning,
    /// It answered `status` (with whether the server answered its ping just now).
    Running(Value),
    /// It holds the lock, but does not answer: it hangs (or is just starting).
    Unresponsive {
        pid: Option<u64>,
        why: String,
    },
}

fn bridge_state(files: &Files) -> Result<BridgeState> {
    if lock(files)?.is_some() {
        return Ok(BridgeState::NotRunning);
    }
    Ok(ask_status(files))
}

/// Asks a bridge that holds the lock (once more after a moment: a request it was answering when
/// its connection dropped goes unanswered).
fn ask_status(files: &Files) -> BridgeState {
    let mut asked = rpc::ask(files, "status");
    if asked.is_err() {
        std::thread::sleep(Duration::from_millis(500));
        asked = rpc::ask(files, "status");
    }
    match asked {
        Ok(answer) => BridgeState::Running(answer),
        Err(e) => BridgeState::Unresponsive {
            pid: rpc::pid(files),
            why: format!("{:#}", e),
        },
    }
}

/// "3h 2m", "4m 5s", "6s".
fn ago(seconds: u64) -> String {
    match seconds {
        s if s < 60 => format!("{}s", s),
        s if s < 3600 => format!("{}m {}s", s / 60, s % 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, s / 60 % 60),
        s => format!("{}d {}h", s / 86_400, s / 3600 % 24),
    }
}

/// Ends a process (a bridge that does not stop when asked).
fn kill(pid: u64) -> Result<()> {
    let mut command = if cfg!(windows) {
        let mut command = std::process::Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/F"]);
        command
    } else {
        let mut command = std::process::Command::new("kill");
        command.args(["-9", &pid.to_string()]);
        command
    };
    let output = command
        .stdin(Stdio::null())
        .output()
        .context("could not run taskkill/kill")?;
    if !output.status.success() {
        bail!(
            "could not end the bridge (pid {}): {}",
            pid,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// How to end a process by hand.
fn kill_hint(pid: Option<u64>) -> String {
    match (pid, cfg!(windows)) {
        (Some(pid), true) => format!("end it (taskkill /PID {} /F), then start it again", pid),
        (Some(pid), false) => format!("end it (kill {}), then start it again", pid),
        (None, _) => {
            "end the zellij process running `--remote ... run`, then start it again".to_owned()
        },
    }
}

/// The bridge's state in one line, as `status`, `start`, `stop` and the palette say it.
fn summary(state: &BridgeState) -> String {
    match state {
        BridgeState::NotRunning => "The bridge is not running.".to_owned(),
        BridgeState::Unresponsive { pid, why } => format!(
            "The bridge is not responding{} ({}): {}.",
            pid.map(|pid| format!(", pid {}", pid)).unwrap_or_default(),
            why,
            kill_hint(*pid),
        ),
        BridgeState::Running(status) => {
            let owner = match status["session"].as_str() {
                Some(session) => format!("owned by session {}, ", session),
                None => String::new(),
            };
            let pid = status["pid"]
                .as_u64()
                .map(|pid| format!("pid {}", pid))
                .unwrap_or_default();
            let server = status["server"].as_str().unwrap_or("the server");
            if status["connected"] != true {
                let phase = match (status["phase"].as_str(), status["reconnect_in"].as_u64()) {
                    (Some("waiting to reconnect"), Some(s)) => format!("reconnecting in {}s", s),
                    (Some(phase), _) => phase.to_owned(),
                    (None, _) => "it keeps trying".to_owned(),
                };
                let error = status["error"]
                    .as_str()
                    .map(|e| format!(": {}", e))
                    .unwrap_or_default();
                return format!(
                    "The bridge is running ({}{}) but not connected to {}{} - {}.",
                    owner, pid, server, error, phase
                );
            }
            let ping = match (
                status["ping_ms"].as_u64(),
                status["connected_since"].as_u64(),
            ) {
                (Some(ms), Some(since)) => format!(
                    " (ping {} ms, for {})",
                    ms,
                    ago(state::now().saturating_sub(since))
                ),
                (Some(ms), None) => format!(" (ping {} ms)", ms),
                _ => String::new(),
            };
            let devices = status["devices"].as_object().cloned().unwrap_or_default();
            let devices = if devices.is_empty() {
                "no device connected".to_owned()
            } else {
                let list: Vec<String> = devices
                    .values()
                    .map(|d| {
                        format!(
                            "{} ({})",
                            d["name"].as_str().unwrap_or("?"),
                            d["path"].as_str().unwrap_or("?")
                        )
                    })
                    .collect();
                list.join(", ")
            };
            format!(
                "The bridge is running ({}{}), connected to {}{}: {}.",
                owner, pid, server, ping, devices
            )
        },
    }
}

/// Waits until `done` says the state settled, or the time is up; returns the last state.
fn settle(files: &Files, mut done: impl FnMut(&BridgeState) -> bool) -> Result<BridgeState> {
    let until = std::time::Instant::now() + SETTLE_TIMEOUT;
    loop {
        let state = bridge_state(files)?;
        if done(&state) || std::time::Instant::now() >= until {
            return Ok(state);
        }
        std::thread::sleep(SETTLE_POLL);
    }
}

/// Whether a bridge just started has come to something: connected, or failed to (with `pid`, so
/// that an older status file does not count).
fn started(state: &BridgeState, pid: Option<u64>) -> bool {
    match state {
        BridgeState::Running(status) => {
            (pid.is_none() || status["pid"].as_u64() == pid)
                && (status["connected"] == true || status["error"].is_string())
        },
        _ => false,
    }
}

/// Starts the bridge in the background, unless it runs. Returns what happened.
fn start(files: &Files, session: Option<String>) -> Result<String> {
    files.load_config()?;
    match lock(files)? {
        // (released right away: the bridge takes it)
        Some(lock) => drop(lock),
        None => {
            let state = bridge_state(files)?;
            if let BridgeState::Unresponsive { .. } = state {
                bail!("{}", summary(&state));
            }
            return Ok(summary(&state));
        },
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(files.path(LOG_FILE))?;
    let mut command = std::process::Command::new(zellij_program());
    command.arg("--remote").arg(&files.cache_dir).arg("run");
    if let Some(session) = &session {
        command.arg("--session").arg(session);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // no console, and not ended with the console of whoever started it
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().context("could not start the bridge")?;
    let pid = Some(u64::from(child.id()));
    let log = files.path(LOG_FILE).display().to_string();
    // (by the child itself, not the lock: it is free until the child gets to take it)
    let exited = std::cell::Cell::new(false);
    let state = settle(files, |state| {
        exited.set(matches!(child.try_wait(), Ok(Some(_))));
        exited.get() || started(state, pid)
    })?;
    if exited.get() {
        bail!("the bridge exited right after starting (see {})", log);
    }
    Ok(if started(&state, pid) {
        format!("Started. {} (log: {})", summary(&state), log)
    } else {
        format!(
            "Started the bridge; still connecting to the server (log: {}).",
            log
        )
    })
}

fn stop(files: &Files) -> Result<()> {
    let before = bridge_state(files)?;
    if before == BridgeState::NotRunning {
        println!("{}", summary(&before));
        return Ok(());
    }
    // asked directly when it answers; the file for one that does not (it may only be slow)
    if rpc::ask(files, "stop").is_err() {
        fs::write(files.path(bridge::STOP_FILE), "")?;
    }
    match settle(files, |state| *state == BridgeState::NotRunning)? {
        BridgeState::NotRunning => {
            println!("Stopped the bridge.");
            Ok(())
        },
        state => {
            let pid = match &state {
                BridgeState::Running(status) => status["pid"].as_u64(),
                BridgeState::Unresponsive { pid, .. } => *pid,
                BridgeState::NotRunning => None,
            };
            // It hangs: end it. (The pid is the one the lock holder wrote, and the lock is still
            // held, so it is that bridge's, not a process that got its number since.)
            let Some(pid) = pid else {
                bail!(
                    "the bridge did not stop within {} s: {}",
                    SETTLE_TIMEOUT.as_secs(),
                    kill_hint(None)
                );
            };
            kill(pid)?;
            let until = std::time::Instant::now() + Duration::from_secs(3);
            while lock(files)?.is_none() {
                if std::time::Instant::now() >= until {
                    bail!(
                        "the bridge (pid {}) did not stop, and could not be ended: {}",
                        pid,
                        kill_hint(Some(pid))
                    );
                }
                std::thread::sleep(SETTLE_POLL);
            }
            let _ = fs::remove_file(files.path(STATUS_FILE));
            rpc::remove(files);
            let _ = fs::remove_file(files.path(bridge::STOP_FILE));
            println!(
                "The bridge (pid {}) did not stop within {} s, so it was ended.",
                pid,
                SETTLE_TIMEOUT.as_secs()
            );
            Ok(())
        },
    }
}

/// Stops the bridge if it runs, then starts it (belonging to no session: the session that owned it
/// cannot own it again from here).
fn restart(files: &Files) -> Result<()> {
    files.load_config()?;
    stop(files)?;
    println!("{}", start(files, None)?);
    Ok(())
}

/// The options of `bridge.json` the user may change (the rest come from registering), with what
/// they do.
const OPTIONS: &[(&str, &str)] = &[
    (
        "allow_pane_input",
        "devices may type into panes, open tabs and message agents",
    ),
    (
        "allow_task_changes",
        "devices may add, change, delete and run tasks",
    ),
    (
        "notify_sessions",
        "tell about Claude sessions that are not AI tasks too",
    ),
    (
        "push_content",
        "what pushes say: full, generic (only what happened) or off",
    ),
    ("autostart", "the palette starts the bridge with Zellij"),
    (
        "keep_running",
        "the bridge keeps running once the session that started it exits",
    ),
    (
        "allow_forwarding",
        "devices may forward this computer's ports to their own localhost",
    ),
    (
        "forward_any_host",
        "forwarded ports may be on other machines this one reaches, not only localhost",
    ),
    (
        "allow_files",
        "devices may open the images, videos and text files whose paths a pane shows",
    ),
];

fn option_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The value `text` sets `option` to (now `current`), or why it cannot.
fn parse_option(option: &str, current: &Value, text: &str) -> Result<Value> {
    let text = text.trim().to_ascii_lowercase();
    if current.is_boolean() {
        return match text.as_str() {
            "true" | "on" | "yes" | "1" => Ok(Value::Bool(true)),
            "false" | "off" | "no" | "0" => Ok(Value::Bool(false)),
            _ => bail!("{} is true or false (or on/off), not {}", option, text),
        };
    }
    match (option, text.as_str()) {
        ("push_content", "full" | "generic" | "off") => Ok(Value::String(text)),
        ("push_content", _) => bail!("push_content is full, generic or off, not {}", text),
        _ => bail!("{} cannot be set", option),
    }
}

/// Lists the options (none given), shows one, or sets one.
fn config_command(files: &Files, option: Option<&str>, value: Option<&str>) -> Result<()> {
    let config = files.load_config()?;
    // (the file as it is, which a change keeps but for the option, as the palette does)
    let path = files.path(config::CONFIG_FILE);
    let mut file: Value = serde_json::from_str(&fs::read_to_string(&path)?)?;
    let values = serde_json::to_value(&config)?;
    let Some(option) = option else {
        let width = OPTIONS
            .iter()
            .map(|(name, _)| name.len())
            .max()
            .unwrap_or(0);
        for (name, about) in OPTIONS {
            let value = option_text(&values[*name]);
            println!("{:<width$}  {:<7}  {}", name, value, about, width = width);
        }
        println!("\n(in {})", files.path(config::CONFIG_FILE).display());
        return Ok(());
    };
    let option = option.replace('-', "_");
    if !OPTIONS.iter().any(|(name, _)| *name == option) {
        let names: Vec<&str> = OPTIONS.iter().map(|(name, _)| *name).collect();
        bail!("no option {} (the options: {})", option, names.join(", "));
    }
    let Some(value) = value else {
        println!("{}", option_text(&values[&option]));
        return Ok(());
    };
    let new = parse_option(&option, &values[&option], value)?;
    let unchanged = values[&option] == new;
    if !unchanged {
        file[&option] = new.clone();
        // (still a configuration the bridge reads)
        serde_json::from_value::<Config>(file.clone())?;
        config::write_private(&path, &serde_json::to_string_pretty(&file)?)?;
    }
    let running = !matches!(bridge_state(files)?, BridgeState::NotRunning);
    let applies = match option.as_str() {
        "keep_running" => "",
        "autostart" => " (from the next time Zellij starts)",
        _ if running => " (the running bridge sees it once restarted: zellij bridge restart)",
        _ => "",
    };
    println!(
        "{} {} {}{}",
        option,
        if unchanged { "is already" } else { "is now" },
        option_text(&new),
        applies
    );
    Ok(())
}

/// Prints the last `lines` lines of the bridge's log, then what is added to it if `follow`.
fn show_log(files: &Files, follow: bool, lines: Result<Option<usize>>) -> Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    let lines = lines?.unwrap_or(40);
    let path = files.path(LOG_FILE);
    let text = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound && follow => Vec::new(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            println!(
                "No log yet ({} is written once the bridge runs).",
                path.display()
            );
            return Ok(());
        },
        Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
    };
    let text = String::from_utf8_lossy(&text);
    let all: Vec<&str> = text.lines().collect();
    for line in &all[all.len().saturating_sub(lines)..] {
        println!("{}", line);
    }
    if !follow {
        return Ok(());
    }
    let mut read = text.len() as u64;
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let Ok(mut file) = File::open(&path) else {
            continue;
        };
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        // (started again from nothing: the log was removed or truncated)
        if size < read {
            read = 0;
        }
        if size == read {
            continue;
        }
        file.seek(SeekFrom::Start(read))?;
        let mut added = Vec::new();
        file.take(size - read).read_to_end(&mut added)?;
        read = size;
        let mut out = io::stdout().lock();
        out.write_all(&added)?;
        out.flush()?;
    }
}

fn status(files: &Files) -> Result<()> {
    let config = files.load_config()?;
    let state = bridge_state(files)?;
    println!("Zellij Remote");
    println!("  server         {}", config.server);
    println!("  this machine   {}", config.name);
    println!("  bridge         {}", summary(&state));
    println!(
        "  devices may    {}{}",
        if config.allow_pane_input {
            "type into panes, "
        } else {
            ""
        },
        if config.allow_task_changes {
            "change tasks"
        } else {
            "not change tasks"
        }
    );
    println!("  pushes say     {:?}", config.push_content);
    // (only a live bridge's: a hung one's file says what was, not what is)
    let connected = match &state {
        BridgeState::Running(status) => status["devices"].as_object().cloned().unwrap_or_default(),
        _ => Default::default(),
    };
    println!("\nPaired devices:");
    let devices = files.load_devices();
    if devices.is_empty() {
        println!("  none (\"Zellij Remote: Pair a device\" in the command palette)");
    }
    for device in devices {
        let link = match connected.get(&device.id) {
            Some(peer) if peer["path"] == "direct" => "connected, direct (peer to peer)".to_owned(),
            Some(_) => "connected, relayed through the server (slower, still end-to-end encrypted)"
                .to_owned(),
            None => "not connected".to_owned(),
        };
        println!(
            "  {:<24} {:<8} {}  [{}]",
            device.name, device.platform, link, device.id
        );
    }
    Ok(())
}

/// Everything `status` says, as JSON (for the palette's Zellij Remote panel): the settings, the
/// bridge's state and its one-line summary, and the paired devices with how each is connected and
/// what it forwards. Not set up, it says only that.
fn status_json(files: &Files) -> Result<()> {
    println!("{}", status_value(files));
    Ok(())
}

fn status_value(files: &Files) -> Value {
    let Ok(config) = files.load_config() else {
        return json!({"set_up": false});
    };
    let state = match bridge_state(files) {
        Ok(state) => state,
        Err(e) => BridgeState::Unresponsive {
            pid: None,
            why: format!("{:#}", e),
        },
    };
    let (bridge, live) = match &state {
        BridgeState::NotRunning => (json!({"state": "stopped"}), Value::Null),
        BridgeState::Running(status) => (
            json!({"state": "running", "status": status}),
            status["devices"].clone(),
        ),
        BridgeState::Unresponsive { pid, why } => (
            json!({"state": "not responding", "pid": pid, "why": why}),
            Value::Null,
        ),
    };
    let devices: Vec<Value> = files
        .load_devices()
        .into_iter()
        .map(|device| {
            json!({
                "id": device.id,
                "name": device.name,
                "platform": device.platform,
                "paired": device.paired,
                "connected": live.get(&device.id).cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    json!({
        "set_up": true,
        "server": config.server,
        "name": config.name,
        "summary": summary(&state),
        "bridge": bridge,
        "devices": devices,
    })
}

/// Ends a connected device's session (it stays paired, and connects again from its app).
fn disconnect(files: &Files, id: &str) -> Result<()> {
    let answer = rpc::ask(files, &format!("disconnect {}", id))
        .map_err(|e| anyhow!("the bridge did not disconnect it: {:#}", e))?;
    println!("Disconnected {}.", answer["name"].as_str().unwrap_or(id));
    Ok(())
}

fn devices(files: &Files) -> Result<()> {
    for device in files.load_devices() {
        println!("{}  {:<8} {}", device.id, device.platform, device.name);
    }
    Ok(())
}

fn revoke(files: &Files, id: &str) -> Result<()> {
    let config = files.load_config()?;
    let known = files.remove_device(id)?;
    let result = http_json(
        crate::wire::http()
            .delete(&format!("{}/v1/hosts/me/devices/{}", config.server, id))
            .header("authorization", &format!("Bearer {}", config.token))
            .call(),
    );
    // (a connected one is disconnected too: its session would otherwise go on until it ends)
    let _ = rpc::ask(files, &format!("disconnect {}", id));
    match (known, result) {
        (_, Ok(_)) | (true, Err(_)) => {
            println!("Unpaired {}.", id);
            Ok(())
        },
        (false, Err(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridge_that_does_not_answer_is_not_responding() {
        let dir =
            std::env::temp_dir().join(format!("zellij-remote-unresponsive-{}", std::process::id()));
        let files = Files {
            cache_dir: dir.clone(),
        };
        fs::create_dir_all(files.dir()).unwrap();
        // a bridge that hung: its rpc.json names a port nothing answers on
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        fs::write(
            files.path(rpc::RPC_FILE),
            json!({"port": port, "token": "t", "pid": 7}).to_string(),
        )
        .unwrap();
        let state = ask_status(&files);
        assert!(
            matches!(state, BridgeState::Unresponsive { pid: Some(7), .. }),
            "{:?}",
            state
        );
        assert!(summary(&state).contains("not responding, pid 7"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_summary_says_how_it_is_connected() {
        let running = |status: Value| summary(&BridgeState::Running(status));
        let connected = json!({"pid": 7, "session": "s1", "server": "https://s", "connected": true, "ping_ms": 42,
            "devices": {"d": {"name": "Phone", "path": "direct"}}});
        assert_eq!(running(connected), "The bridge is running (owned by session s1, pid 7), connected to https://s (ping 42 ms): Phone (direct).");
        let down = json!({"pid": 7, "server": "https://s", "connected": false, "error": "refused",
            "phase": "waiting to reconnect", "reconnect_in": 8});
        assert_eq!(running(down), "The bridge is running (pid 7) but not connected to https://s: refused - reconnecting in 8s.");
        assert!(started(
            &BridgeState::Running(json!({"pid": 7, "connected": false, "error": "x"})),
            Some(7)
        ));
        assert!(!started(
            &BridgeState::Running(json!({"pid": 6, "connected": true})),
            Some(7)
        ));
        assert!(!started(
            &BridgeState::Running(json!({"pid": 7, "connected": false})),
            Some(7)
        ));
    }
}
