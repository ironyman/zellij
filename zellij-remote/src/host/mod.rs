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
//! - `status`, `devices`, `revoke <device id>`.

pub mod bridge;
pub mod config;
pub mod notify;
pub mod state;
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
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

/// Runs a command; returns the exit code.
pub fn main(args: &[String]) -> i32 {
    let (Some(cache_dir), command) = (args.first(), args.get(1).map(String::as_str)) else {
        eprintln!("usage: zellij --remote <palette cache folder> setup|pair|run|start|stop|status|devices|revoke <id> [--session <name>]");
        return 2;
    };
    let files = Files {
        cache_dir: PathBuf::from(cache_dir),
    };
    let no_bridge = args.iter().skip(2).any(|arg| arg == "--no-bridge");
    let result = match command.unwrap_or("status") {
        "setup" => setup(&files, option(&args[2..], "--server"), !no_bridge),
        "pair" => pair(&files, !no_bridge),
        "run" => run(&files, starting_session(&args[2..]), args[2..].iter().any(|a| a == "--owned")),
        "start" => start(&files, starting_session(&args[2..])).map(|message| println!("{}", message)),
        "stop" => stop(&files),
        "status" => status(&files),
        // (the palette asks this first, to know that the zellij it runs has Zellij Remote)
        "check" => {
            println!("zellij-remote {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        },
        "devices" => devices(&files),
        "revoke" => match args.get(2) {
            Some(id) => revoke(&files, id),
            None => Err(anyhow!("revoke needs a device id (see `devices`)")),
        },
        other => Err(anyhow!("unknown command {}", other)),
    };
    let interactive = matches!(command, Some("setup" | "pair" | "status"));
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
    args.iter().position(|arg| arg == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// The server to register with: `--server`, else `ZELLIJ_REMOTE_SERVER`, else the default one.
fn server_url(flag: Option<&str>) -> String {
    let server = flag
        .map(str::to_owned)
        .or_else(|| std::env::var("ZELLIJ_REMOTE_SERVER").ok())
        .filter(|server| !server.trim().is_empty())
        .unwrap_or_else(|| config::DEFAULT_SERVER.to_owned());
    let server = server.trim();
    let server = if server.contains("://") { server.to_owned() } else { format!("http://{}", server) };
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
        .or_else(|| fs::read_to_string("/etc/hostname").ok().map(|name| name.trim().to_owned()))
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
                answer["token"].as_str().context("no token in the answer")?.to_owned(),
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
        crate::wire::http().post(&format!("{}/v1/hosts/me/pair-codes", config.server))
            .header("authorization", &format!("Bearer {}", config.token))
            .send_empty(),
    )?;
    let code_id = created["code_id"].as_str().context("no code in the answer")?.to_owned();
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
    let (mut socket, _) =
        tokio_tungstenite::connect_async_tls_with_config(url.as_str(), None, false, Some(wire::tls_connector()))
            .await
            .context("could not reach the server")?;
    let wait = async {
        while let Some(message) = socket.next().await {
            let Message::Text(text) = message? else { continue };
            let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
            if message["t"] != "pair.request" || message["code_id"] != code_id {
                continue;
            }
            let request = message["req"].clone();
            let device_public = decode_key(message["device_public"].as_str().unwrap_or(""))?;
            let proof = decode(message["device_proof"].as_str().unwrap_or(""))?;
            if !pairing::check_device_proof(secret, &device_public, &proof) {
                let reject = json!({"t": "pair.reject", "req": request, "error": "wrong code"});
                socket.send(Message::text(reject.to_string())).await?;
                bail!("a device tried to pair with the wrong code: the code is used up, pair again");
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
                id: message["device_id"].as_str().context("no device id")?.to_owned(),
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
        if owned {
            // (not a failure: the session that owns it stops it)
            println!("{}", running_message(files));
            return Ok(());
        }
        bail!("the bridge is already running");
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
            println!("Started the bridge (log: {}).", files.path(LOG_FILE).display());
            let _ = io::stdout().flush();
            bridge::set_owner(session.clone());
            tokio::spawn(bridge::stop_with_owner(files.clone(), session.clone()));
        }
        bridge::run(files.clone(), zellij_program()).await
    });
    let _ = fs::remove_file(files.path(STATUS_FILE));
    result
}

/// What to say when the bridge already runs: and for which session, if it is owned.
fn running_message(files: &Files) -> String {
    let session = fs::read_to_string(files.path(STATUS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|status| status["session"].as_str().map(str::to_owned));
    match session {
        Some(session) => format!("The bridge is running (owned by session {}).", session),
        None => "The bridge is running.".to_owned(),
    }
}

/// Starts the bridge in the background, unless it runs. Returns what happened.
fn start(files: &Files, session: Option<String>) -> Result<String> {
    files.load_config()?;
    match lock(files)? {
        // (released right away: the bridge takes it)
        Some(lock) => drop(lock),
        None => return Ok(running_message(files)),
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(files.path(LOG_FILE))?;
    let mut command = std::process::Command::new(zellij_program());
    command
        .arg("--remote")
        .arg(&files.cache_dir)
        .arg("run");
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
    command.spawn().context("could not start the bridge")?;
    Ok(format!(
        "Started the bridge (log: {}).",
        files.path(LOG_FILE).display()
    ))
}

fn stop(files: &Files) -> Result<()> {
    if lock(files)?.is_some() {
        println!("The bridge is not running.");
        return Ok(());
    }
    fs::write(files.path(bridge::STOP_FILE), "")?;
    println!("Asked the bridge to stop.");
    Ok(())
}

fn status(files: &Files) -> Result<()> {
    let config = files.load_config()?;
    let running = lock(files)?.is_none();
    println!("Zellij Remote");
    println!("  server         {}", config.server);
    println!("  this machine   {}", config.name);
    println!("  bridge         {}", if running { "running" } else { "not running" });
    println!(
        "  devices may    {}{}",
        if config.allow_pane_input { "type into panes, " } else { "" },
        if config.allow_task_changes { "change tasks" } else { "not change tasks" }
    );
    println!("  pushes say     {:?}", config.push_content);
    let status: Value = fs::read_to_string(files.path(STATUS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    let connected = status["devices"].as_object().cloned().unwrap_or_default();
    println!("\nPaired devices:");
    let devices = files.load_devices();
    if devices.is_empty() {
        println!("  none (\"Zellij Remote: Pair a device\" in the command palette)");
    }
    for device in devices {
        let link = match connected.get(&device.id) {
            Some(peer) if peer["path"] == "direct" => "connected, direct (peer to peer)".to_owned(),
            Some(_) => "connected, relayed through the server (slower, still end-to-end encrypted)".to_owned(),
            None => "not connected".to_owned(),
        };
        println!("  {:<24} {:<8} {}  [{}]", device.name, device.platform, link, device.id);
    }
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
        crate::wire::http().delete(&format!("{}/v1/hosts/me/devices/{}", config.server, id))
            .header("authorization", &format!("Bearer {}", config.token))
            .call(),
    );
    match (known, result) {
        (_, Ok(_)) | (true, Err(_)) => {
            println!("Unpaired {}.", id);
            Ok(())
        },
        (false, Err(e)) => Err(e),
    }
}
