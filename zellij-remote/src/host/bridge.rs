//! The running bridge: watches the palette's files, keeps an end-to-end encrypted session with
//! each connected device - over a hole punched TCP stream when it can, through the server's relay
//! otherwise - sends them the state and what happened, and answers their requests (see
//! remote/docs/PROTOCOL.md). It reconnects for as long as it runs, and keeps watching (and remembering what
//! happened) while it is disconnected.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::config::{Config, Files, PairedDevice, PushContent, STATUS_FILE};
use super::console_input;
use super::files::{self as screen_files, Offers};
use super::notify::{self, Notification};
use super::rpc;
use super::state::{self, Session as ClaudeSession, SessionInput, Task, TaskInput, Titles};
use super::transcript;
use super::zellij::{self, PaneSize, Zellij};
use crate::crypto::{host_handshake, Identity, Kind, Reassembler, Session};
use crate::forward::{self, Tunnels};
use crate::link::{self, Candidate, DirectPath, Path};
use crate::punch::{self, PeerAddresses};
use crate::wire::{self, decode, decode_key, encode};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// The state is sent again this often even when the files did not change, since what it says
/// about scheduled tasks changes with time (eg. a task is missed).
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);
/// The server pings every 30 s: this long without hearing from it, the connection is dead (a NAT
/// or network change can drop it without a FIN, and an idle bridge would never write to notice).
const SERVER_SILENCE: Duration = Duration::from_secs(95);
const RENDER_INTERVAL: Duration = Duration::from_millis(100);
/// Attached panes and followed transcripts, per device.
const MAX_SUBSCRIPTIONS_PER_DEVICE: usize = 8;
/// How often a followed transcript is looked at (a look is a `stat`, until it grows).
const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);
/// Forwarded connections open at once, per device (a browser opens several per page).
const MAX_TUNNELS_PER_DEVICE: usize = 64;
const KEPT_NOTIFICATIONS: usize = 50;
/// The most files a chat message offers (the paths it mentions).
const MAX_FILES_PER_MESSAGE: usize = 8;
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A file the bridge stops for (see `stop`).
pub const STOP_FILE: &str = "stop";

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        $crate::host::log_line(&format!("[{}] {}", $crate::host::timestamp(), format!($($arg)*)))
    };
}

/// Told when the session that owns the bridge ended (see `stop_with_owner`).
static OWNER_GONE: tokio::sync::Notify = tokio::sync::Notify::const_new();
/// The session that owns the bridge, while one does (see `status.json`).
static OWNER: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// Why the last connection to the server failed, until one works (for `status`).
static LAST_ERROR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_last_error(error: Option<String>) {
    if let Ok(mut last) = LAST_ERROR.lock() {
        *last = error;
    }
}

fn last_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|error| error.clone())
}

/// How long connecting to the server may take, before it is tried again.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long after a direct path is taken messages that the device sent through the relay before
/// it knew of the path may still arrive. After that, one means the device has no direct path.
const RELAY_AFTER_DIRECT_GRACE: Duration = Duration::from_secs(10);

/// The connected devices, as `status` shows them, with what each forwards (see`Bridge::forwards`).
fn devices_json(peers: &HashMap<String, Peer>, forwards: &HashMap<String, Value>) -> Value {
    let devices: serde_json::Map<String, Value> = peers
        .iter()
        .filter(|(_, peer)| peer.confirmed)
        .map(|(id, peer)| {
            (
                id.clone(),
                json!({
                    "name": peer.device.name,
                    "path": peer.path(),
                    "since": peer.since,
                    "forwards": forwards.get(id).cloned().unwrap_or_else(|| json!([])),
                }),
            )
        })
        .collect();
    Value::Object(devices)
}

/// An answer to `status` (see `rpc`): what is always said, and `extra` for the phase it is in.
fn status_answer(
    config: &Config,
    connected: bool,
    peers: &HashMap<String, Peer>,
    forwards: &HashMap<String, Value>,
    extra: Value,
) -> Value {
    let mut answer = json!({
        "pid": std::process::id(),
        "session": OWNER.lock().ok().and_then(|owner| owner.clone()),
        "server": config.server,
        "version": env!("CARGO_PKG_VERSION"),
        "connected": connected,
        "error": last_error(),
        "devices": devices_json(peers, forwards),
    });
    if let (Some(answer), Value::Object(extra)) = (answer.as_object_mut(), extra) {
        answer.extend(extra);
    }
    answer
}

/// Answers a request while not connected (connecting, or waiting to reconnect). Returns whether
/// it asked the bridge to stop.
fn answer_unconnected(config: &Config, request: rpc::Request, phase: Value) -> bool {
    match request.command.as_str() {
        "status" => {
            let _ = request.reply.send(status_answer(
                config,
                false,
                &HashMap::new(),
                &HashMap::new(),
                phase,
            ));
            false
        },
        "stop" => {
            log!("stopping, as asked");
            let _ = request.reply.send(json!({"stopping": true}));
            true
        },
        command if command.starts_with("disconnect ") => {
            let _ = request
                .reply
                .send(json!({"error": "no device is connected: the bridge is not connected to the server"}));
            false
        },
        other => {
            let _ = request
                .reply
                .send(json!({"error": format!("unknown command {}", other)}));
            false
        },
    }
}

pub fn set_owner(session: Option<String>) {
    if let Ok(mut owner) = OWNER.lock() {
        *owner = session;
    }
}

/// What the bridge knows about the tasks and sessions.
struct Watch {
    files: state::Files,
    /// Claude Code's sessions, from its own files (see `claude_live`)
    live: Option<super::claude_live::LiveSessions>,
    host: Value,
    notify_sessions: bool,
    modified: (Option<SystemTime>, Option<SystemTime>),
    tasks: Vec<Task>,
    sessions: Vec<ClaudeSession>,
    titles: Titles,
    loaded: bool,
    found: Vec<Notification>,
}

impl Watch {
    /// Reads the files again if they changed (or `force`).
    fn poll(&mut self, force: bool) {
        let modified = self.files.modified();
        if !force && self.loaded && modified == self.modified {
            // (Claude's own files are not among the palette's: they are read each time)
            if self.live.is_some() {
                let tasks = self.tasks.clone();
                let sessions = self.load_sessions(&tasks);
                if sessions != self.sessions {
                    self.sessions_changed(sessions);
                }
            }
            return;
        }
        self.modified = modified;
        let tasks = self.files.load_tasks().unwrap_or_else(|e| {
            log!("{:#}", e);
            self.tasks.clone()
        });
        let sessions = self.load_sessions(&tasks);
        if self.loaded {
            self.found.extend(notify::task_changes(&self.tasks, &tasks));
            if self.notify_sessions {
                let titles = &mut self.titles;
                self.found.extend(notify::session_changes(
                    &self.sessions,
                    &sessions,
                    &mut |s| titles.get(s),
                ));
            }
        }
        self.titles.forget_others(&sessions);
        self.tasks = tasks;
        self.sessions = sessions;
        self.loaded = true;
    }

    /// Claude Code's sessions, from its own files, as the palette lists them: those running in a
    /// Zellij pane, and those that ended lately (see `claude_live`).
    fn load_sessions(&mut self, tasks: &[Task]) -> Vec<ClaudeSession> {
        let Some(live) = self.live.as_mut() else {
            return vec![];
        };
        let mut sessions = live.load();
        super::claude_live::link_task_runs(&mut sessions, tasks);
        sessions
    }

    fn sessions_changed(&mut self, sessions: Vec<ClaudeSession>) {
        if self.notify_sessions {
            let titles = &mut self.titles;
            self.found.extend(notify::session_changes(
                &self.sessions,
                &sessions,
                &mut |s| titles.get(s),
            ));
        }
        self.titles.forget_others(&sessions);
        self.sessions = sessions;
    }

    fn state(&mut self) -> Value {
        state::state_json(
            &self.host,
            &self.tasks,
            &self.sessions,
            &mut self.titles,
            state::now(),
        )
    }
}

fn without_time(state: &Value) -> Value {
    let mut state = state.clone();
    if let Some(object) = state.as_object_mut() {
        object.remove("updated");
    }
    state
}

/// Runs the bridge until it is asked to stop (`stop`, Ctrl+C).
pub async fn run(files: Files, zellij: String) -> Result<()> {
    let config = files.load_config()?;
    let identity = config.identity()?;
    log!("watching {}", files.cache_dir.display());
    let mut watch = Watch {
        files: state::Files {
            cache_dir: files.cache_dir.clone(),
        },
        live: super::claude_live::LiveSessions::default_dir()
            .filter(|dir| dir.join("sessions").is_dir())
            .map(super::claude_live::LiveSessions::new),
        host: json!({"name": config.name, "os": std::env::consts::OS, "version": env!("CARGO_PKG_VERSION")}),
        notify_sessions: config.notify_sessions,
        modified: (None, None),
        tasks: vec![],
        sessions: vec![],
        titles: Titles::default(),
        loaded: false,
        found: vec![],
    };
    watch.poll(true);
    let mut history: VecDeque<Value> = VecDeque::new();
    let mut backoff = Duration::from_secs(1);
    write_status(&files, &config, false, &HashMap::new());
    // (without the control channel, `status` says it does not answer, and `stop` uses the file)
    let (_no_rpc, mut requests) = match rpc::listen(&files).await {
        Ok(requests) => (None, requests),
        Err(e) => {
            log!("no control channel: {:#}", e);
            let (keep, requests) = mpsc::channel(1);
            (Some(keep), requests)
        },
    };
    loop {
        if take_stop(&files) {
            return Ok(());
        }
        let mut bridge = Bridge::new(&files, &config, &identity, &zellij);
        match bridge.serve(&mut watch, &mut history, &mut requests).await {
            Ok(Stop::Asked) => return Ok(()),
            Ok(Stop::Lost) => {
                log!("disconnected");
                set_last_error(Some("the server closed the connection".to_owned()));
                backoff = Duration::from_secs(1);
            },
            Err(e) => {
                log!("disconnected: {:#}", e);
                set_last_error(Some(format!("{:#}", e)));
            },
        }
        drop(bridge);
        write_status(&files, &config, false, &HashMap::new());
        // keep watching while waiting to reconnect
        let until = Instant::now() + backoff;
        while Instant::now() < until {
            tokio::select! {
                _ = tokio::time::sleep(POLL_INTERVAL) => {},
                _ = tokio::signal::ctrl_c() => return Ok(()),
                _ = OWNER_GONE.notified() => return Ok(()),
                Some(request) = requests.recv() => {
                    let left = until.saturating_duration_since(Instant::now()).as_secs();
                    if answer_unconnected(&config, request, json!({"phase": "waiting to reconnect", "reconnect_in": left})) {
                        return Ok(());
                    }
                },
            }
            if take_stop(&files) {
                return Ok(());
            }
            watch.poll(false);
            for notification in watch.found.drain(..) {
                remember(&mut history, &notification);
            }
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

/// For an owned bridge: waits for its stdin to close - which the session that owns it does when
/// it ends (and which happens anyway when the server is gone) - then stops the bridge, unless
/// `keep_running` is on: then it says `detached`, so that the session does not kill it.
pub async fn stop_with_owner(files: Files, session: Option<String>) {
    let mut stdin = tokio::io::stdin();
    let mut buffer = [0u8; 64];
    // (nothing is sent on it: it only closes)
    while matches!(stdin.read(&mut buffer).await, Ok(n) if n > 0) {}
    let session = session.unwrap_or_else(|| "that owns it".to_owned());
    if files
        .load_config()
        .map_or(false, |config| config.keep_running)
    {
        log!(
            "session {} ended, keeping running (keep_running is on)",
            session
        );
        set_owner(None);
        // (no session owns it now)
        let path = files.path(STATUS_FILE);
        if let Some(mut status) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        {
            status["session"] = Value::Null;
            let _ = fs::write(&path, status.to_string());
        }
        let mut stdout = std::io::stdout();
        let _ = writeln!(stdout, "detached");
        let _ = stdout.flush();
        return;
    }
    log!("session {} ended, stopping", session);
    OWNER_GONE.notify_one();
    // Whatever the loop is stuck on, the bridge must not outlive its session: the session kills it
    // when it ends properly, but not when it crashed or was killed (its stdin closes then too).
    let files = files.clone();
    std::thread::spawn(move || {
        std::thread::sleep(OWNER_GONE_EXIT);
        log!(
            "still running {} s after the session ended: exiting",
            OWNER_GONE_EXIT.as_secs()
        );
        let _ = fs::remove_file(files.path(STATUS_FILE));
        rpc::remove(&files);
        std::process::exit(1);
    });
}

/// How long a bridge whose session ended has to stop by itself, before it exits regardless.
const OWNER_GONE_EXIT: Duration = Duration::from_secs(10);

fn take_stop(files: &Files) -> bool {
    let path = files.path(STOP_FILE);
    if path.exists() {
        let _ = fs::remove_file(path);
        log!("stopping, as asked");
        return true;
    }
    false
}

fn remember(history: &mut VecDeque<Value>, notification: &Notification) {
    let mut value = notification.to_json();
    value["time"] = json!(state::now());
    history.push_front(value);
    history.truncate(KEPT_NOTIFICATIONS);
}

/// How the devices are connected, for `status` and the palette.
fn write_status(files: &Files, config: &Config, connected: bool, peers: &HashMap<String, Peer>) {
    let devices = devices_json(peers, &HashMap::new());
    let owner = OWNER.lock().ok().and_then(|owner| owner.clone());
    let error = last_error();
    let status = json!({
        "pid": std::process::id(),
        "session": owner,
        "server": config.server,
        "connected": connected,
        "error": error,
        "updated": state::now(),
        "devices": devices,
    });
    let _ = fs::write(files.path(STATUS_FILE), status.to_string());
}

enum Stop {
    Asked,
    Lost,
}

/// A connected device: its session, and how its frames travel.
struct Peer {
    device: PairedDevice,
    session: Option<Session>,
    /// Whether the device proved it has the session (its first message opened).
    confirmed: bool,
    relay_parts: Reassembler,
    direct: Option<DirectPath>,
    direct_parts: Reassembler,
    punch: Option<(String, JoinHandle<()>)>,
    since: u64,
}

impl Peer {
    fn path(&self) -> Path {
        if self.direct.is_some() {
            Path::Direct
        } else {
            Path::Relay
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        if let Some((_, task)) = self.punch.take() {
            task.abort();
        }
    }
}

struct Subscription {
    device: String,
    /// When it was made (the higher, the newer), see `make_room`.
    number: u64,
    task: JoinHandle<()>,
    /// (only when attached with a size)
    resize: Option<mpsc::UnboundedSender<PaneSize>>,
}

/// What is typed into a pane, waiting for its turn, and who to tell once it is written.
type Typed = (Vec<u8>, tokio::sync::oneshot::Sender<Result<(), String>>);

/// Typing into panes, one Zellij command at a time per pane: what is typed while one runs goes
/// in the next one, all together. Each command takes a while (half a second on Windows), so
/// that typing fast neither starts a dozen at once - which can stall the session until they
/// time out - nor lets keys overtake each other.
#[derive(Clone, Default)]
struct Typist {
    panes: Arc<std::sync::Mutex<HashMap<(String, String), mpsc::UnboundedSender<Typed>>>>,
}

impl Typist {
    async fn write(&self, zellij: &Zellij, session: &str, pane: &str, data: Vec<u8>) -> Result<()> {
        let (done, written) = tokio::sync::oneshot::channel();
        let key = (session.to_owned(), pane.to_owned());
        {
            let mut panes = self.panes.lock().expect("not poisoned");
            let queue = panes
                .entry(key.clone())
                .or_insert_with(|| spawn_typist(zellij.clone(), key.clone()));
            if let Err(mpsc::error::SendError((data, done))) = queue.send((data, done)) {
                // (its writer ended: a new one)
                let queue = spawn_typist(zellij.clone(), key.clone());
                let _ = queue.send((data, done));
                panes.insert(key, queue);
            }
        }
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => bail!("{}", e),
            Err(_) => bail!("the bridge stopped"),
        }
    }
}

fn spawn_typist(zellij: Zellij, (session, pane): (String, String)) -> mpsc::UnboundedSender<Typed> {
    let (queue, mut typed) = mpsc::unbounded_channel::<Typed>();
    tokio::spawn(async move {
        while let Some(first) = typed.recv().await {
            let mut batch = vec![first];
            while let Ok(more) = typed.try_recv() {
                batch.push(more);
            }
            let data: Vec<u8> = batch
                .iter()
                .flat_map(|(data, _)| data.iter().copied())
                .collect();
            let result = zellij
                .write(&session, &pane, &data)
                .await
                .map_err(|e| format!("{:#}", e));
            for (_, done) in batch {
                let _ = done.send(result.clone());
            }
        }
    });
    queue
}

/// What request handlers need, cheap to clone into their tasks.
#[derive(Clone)]
struct Shared {
    zellij: Zellij,
    typist: Typist,
    allow_pane_input: bool,
    allow_task_changes: bool,
    allow_forwarding: bool,
    forward_any_host: bool,
    allow_files: bool,
    /// the files offered to devices (see `files`)
    offers: Offers,
    home: String,
}

type Outgoing = (String, Value);

struct Bridge<'a> {
    files: &'a Files,
    config: &'a Config,
    identity: &'a Identity,
    shared: Shared,
    server_host: String,
    peers: HashMap<String, Peer>,
    subscriptions: HashMap<String, Subscription>,
    next_subscription: u64,
    next_path: u64,
    /// direct path id -> device
    paths: HashMap<u64, String>,
    /// each device's forwarded connections (see `forward`)
    tunnels: HashMap<String, Tunnels>,
    /// where each of them goes (`host:port`), by device and connection id
    forward_targets: HashMap<String, HashMap<u64, String>>,
}

impl<'a> Bridge<'a> {
    fn new(files: &'a Files, config: &'a Config, identity: &'a Identity, zellij: &str) -> Self {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_else(|_| ".".to_owned());
        Bridge {
            files,
            config,
            identity,
            shared: Shared {
                zellij: Zellij {
                    program: zellij.to_owned(),
                },
                typist: Typist::default(),
                allow_pane_input: config.allow_pane_input,
                allow_task_changes: config.allow_task_changes,
                allow_forwarding: config.allow_forwarding,
                forward_any_host: config.forward_any_host,
                allow_files: config.allow_files,
                offers: Offers::default(),
                home,
            },
            server_host: url::Url::parse(&config.server)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_else(|| "localhost".to_owned()),
            peers: HashMap::new(),
            subscriptions: HashMap::new(),
            next_subscription: 0,
            next_path: 0,
            paths: HashMap::new(),
            tunnels: HashMap::new(),
            forward_targets: HashMap::new(),
        }
    }

    async fn serve(
        &mut self,
        watch: &mut Watch,
        history: &mut VecDeque<Value>,
        requests: &mut mpsc::Receiver<rpc::Request>,
    ) -> Result<Stop> {
        let url = wire::ws_url(&self.config.server, &self.config.token, &[])?;
        // (answering requests meanwhile, and giving up after a while rather than hang)
        let connecting = tokio_tungstenite::connect_async_tls_with_config(
            url.as_str(),
            None,
            false,
            Some(wire::tls_connector()),
        );
        tokio::pin!(connecting);
        let deadline = tokio::time::sleep(CONNECT_TIMEOUT);
        tokio::pin!(deadline);
        let (socket, _) = loop {
            tokio::select! {
                result = &mut connecting => {
                    break result.with_context(|| format!("failed to connect to {}", self.config.server))?;
                },
                _ = &mut deadline => bail!("could not connect to {} within {} s", self.config.server, CONNECT_TIMEOUT.as_secs()),
                Some(request) = requests.recv() => {
                    if answer_unconnected(self.config, request, json!({"phase": "connecting"})) {
                        return Ok(Stop::Asked);
                    }
                },
            }
        };
        log!("connected to {}", self.config.server);
        set_last_error(None);
        let connected_at = state::now();
        let mut registered = Value::Null;
        // `status` requests waiting for the server's pong: (payload, when sent, reply)
        let mut probes: Vec<(Vec<u8>, Instant, tokio::sync::oneshot::Sender<Value>)> = vec![];
        let mut next_probe: u64 = 0;
        let (mut sink, mut stream) = socket.split();
        let (out, mut outgoing) = mpsc::unbounded_channel::<Outgoing>();
        let (reload, mut reloads) = mpsc::unbounded_channel::<()>();
        let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<(u64, Option<Vec<u8>>)>();
        let (candidate_tx, mut candidate_rx) =
            mpsc::unbounded_channel::<(String, String, Candidate)>();
        let mut poll = tokio::time::interval(POLL_INTERVAL);
        let mut refresh = tokio::time::interval(REFRESH_INTERVAL);
        let mut sent_state = Value::Null;
        let mut punch_port: Option<u16> = None;
        let mut heard = Instant::now();
        write_status(self.files, self.config, true, &self.peers);

        loop {
            // the state, if it changed (`updated` aside), and what happened, to every device
            let state = watch.state();
            if without_time(&state) != without_time(&sent_state) {
                let message = json!({"t": "state", "state": state});
                for device in self.confirmed() {
                    self.send(&mut sink, &device, &message).await?;
                }
                sent_state = state;
            }
            for notification in std::mem::take(&mut watch.found) {
                log!("notify: {} - {}", notification.title, notification.body);
                remember(history, &notification);
                let message = json!({"t": "notify", "notification": history[0]});
                for device in self.confirmed() {
                    self.send(&mut sink, &device, &message).await?;
                }
                if let Some(push) = push_message(&notification, self.config.push_content) {
                    sink.send(Message::text(push.to_string())).await?;
                }
            }

            tokio::select! {
                _ = poll.tick() => {
                    if take_stop(self.files) {
                        return Ok(Stop::Asked);
                    }
                    if heard.elapsed() > SERVER_SILENCE {
                        bail!("nothing from the server for {} s (not even its pings): the connection is dead", heard.elapsed().as_secs());
                    }
                    if probes.iter().any(|(_, sent, _)| sent.elapsed() > rpc::PING_TIMEOUT) {
                        let error = format!(
                            "the server did not answer a ping within {} s: the connection is dead, reconnecting",
                            rpc::PING_TIMEOUT.as_secs()
                        );
                        set_last_error(Some(error.clone()));
                        for (_, _, reply) in probes.drain(..) {
                            let _ = reply.send(status_answer(self.config, false, &HashMap::new(), &HashMap::new(), json!({"phase": "connection lost"})));
                        }
                        bail!("{}", error);
                    }
                    watch.poll(false);
                },
                _ = refresh.tick() => {
                    sent_state = Value::Null;
                    // (the pid and devices, for a bridge that does not answer `status`)
                    write_status(self.files, self.config, true, &self.peers);
                },
                _ = tokio::signal::ctrl_c() => return Ok(Stop::Asked),
                _ = OWNER_GONE.notified() => return Ok(Stop::Asked),
                Some(()) = reloads.recv() => watch.poll(true),
                Some(request) = requests.recv() => match request.command.as_str() {
                    // answered once the pong is back (or not, see `poll`)
                    "status" => {
                        next_probe += 1;
                        let payload = format!("status {}", next_probe).into_bytes();
                        sink.send(Message::Ping(payload.clone().into())).await?;
                        probes.push((payload, Instant::now(), request.reply));
                    },
                    "stop" => {
                        log!("stopping, as asked");
                        let _ = request.reply.send(json!({"stopping": true}));
                        return Ok(Stop::Asked);
                    },
                    command if command.starts_with("disconnect ") => {
                        let device = command["disconnect ".len()..].trim().to_owned();
                        let answer = self.disconnect(&mut sink, &device).await;
                        let _ = request.reply.send(answer);
                    },
                    other => {
                        let _ = request.reply.send(json!({"error": format!("unknown command {}", other)}));
                    },
                },
                Some((device, message)) = outgoing.recv() => {
                    self.send(&mut sink, &device, &message).await?;
                },
                Some((device, punch_id, candidate)) = candidate_rx.recv() => {
                    if self.claim(&device, &punch_id, candidate, direct_tx.clone()).await {
                        log!("{} is connected directly (hole punched)", self.name(&device));
                        write_status(self.files, self.config, true, &self.peers);
                    }
                },
                Some((path_id, frame)) = direct_rx.recv() => {
                    let Some(device) = self.paths.get(&path_id).cloned() else { continue };
                    match frame {
                        Some(frame) => {
                            for message in self.open(&device, Path::Direct, &frame) {
                                self.handle(&mut sink, &device, message, watch, history, &out, &reload).await?;
                            }
                        },
                        None => {
                            self.paths.remove(&path_id);
                            if let Some(peer) = self.peers.get_mut(&device) {
                                if peer.direct.as_ref().map(|d| d.id) == Some(path_id) {
                                    peer.direct = None;
                                    log!("{}: the direct connection was lost, relaying", self.name(&device));
                                    write_status(self.files, self.config, true, &self.peers);
                                }
                            }
                        },
                    }
                },
                message = stream.next() => {
                    // (pings too: tungstenite answers them, and they are what an idle link hears)
                    heard = Instant::now();
                    let text = match message {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Pong(payload))) => {
                            if let Some(index) = probes.iter().position(|(sent, _, _)| sent.as_slice() == payload.as_ref()) {
                                let (_, sent, reply) = probes.remove(index);
                                let forwards = self.forwards();
                                let _ = reply.send(status_answer(self.config, true, &self.peers, &forwards, json!({
                                    "phase": "connected",
                                    "ping_ms": sent.elapsed().as_millis() as u64,
                                    "connected_since": connected_at,
                                    "host": registered,
                                    "punch_port": punch_port,
                                })));
                            }
                            continue;
                        },
                        Some(Ok(Message::Close(frame))) => {
                            bail!("closed by the server{}", frame.map(|f| format!(": {}", f.reason)).unwrap_or_default());
                        },
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => return Err(e.into()),
                        None => return Ok(Stop::Lost),
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                    match message["t"].as_str().unwrap_or("") {
                        "welcome" => {
                            punch_port = message["punch_port"].as_u64().map(|p| p as u16);
                            registered = json!({"id": message["id"], "name": message["host"]["name"]});
                            log!("registered as {} ({}){}", message["host"]["name"], message["id"],
                                if punch_port.is_some() { "" } else { ", the server does not do hole punching" });
                        },
                        "relay" => {
                            let Some(device) = message["from"].as_str().map(str::to_owned) else { continue };
                            if message["hs"] == "init" {
                                match self.handshake(&device, &message) {
                                    Ok(answer) => sink.send(Message::text(answer.to_string())).await?,
                                    Err(e) => log!("handshake with {} failed: {:#}", device, e),
                                }
                            } else if let Some(data) = message["d"].as_str() {
                                let Ok(frame) = decode(data) else { continue };
                                let messages = self.open(&device, Path::Relay, &frame);
                                // (a device sends through the relay only without a direct path;
                                // only what opened counts, so that the server cannot fake it)
                                if !messages.is_empty()
                                    && self.peers.get(&device).and_then(|p| p.direct.as_ref())
                                        .map_or(false, |direct| direct.opened.elapsed() > RELAY_AFTER_DIRECT_GRACE)
                                {
                                    self.drop_direct(&device, "it sends through the relay");
                                }
                                for message in messages {
                                    self.handle(&mut sink, &device, message, watch, history, &out, &reload).await?;
                                }
                            }
                        },
                        "punch" => self.punch(&message, punch_port, candidate_tx.clone()),
                        "device.offline" => {
                            let device = message["device_id"].as_str().unwrap_or("").to_owned();
                            if self.peers.remove(&device).is_some() {
                                log!("{} went away", device);
                                self.end_subscriptions(&device);
                                write_status(self.files, self.config, true, &self.peers);
                            }
                        },
                        "error" => log!("server: {}", message["error"]),
                        _ => {},
                    }
                },
            }
        }
    }

    fn name(&self, device: &str) -> String {
        self.peers
            .get(device)
            .map_or_else(|| device.to_owned(), |peer| peer.device.name.clone())
    }

    /// What each device forwards now: its open connections, counted by where they go, as
    /// `[{"target": "localhost:3000", "connections": 2}]`.
    fn forwards(&mut self) -> HashMap<String, Value> {
        let mut all = HashMap::new();
        for (device, tunnels) in self.tunnels.iter_mut() {
            tunnels.reap();
            let Some(targets) = self.forward_targets.get_mut(device) else {
                continue;
            };
            targets.retain(|id, _| tunnels.contains(*id));
            let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
            for target in targets.values() {
                *counts.entry(target).or_default() += 1;
            }
            let list: Vec<Value> = counts
                .into_iter()
                .map(|(target, connections)| json!({"target": target, "connections": connections}))
                .collect();
            all.insert(device.clone(), Value::Array(list));
        }
        all
    }

    /// Ends a device's session, as asked (`disconnect <device id>`): it is told why first, and
    /// stays disconnected until it reconnects (its app's Reconnect).
    async fn disconnect<S>(&mut self, sink: &mut S, device: &str) -> Value
    where
        S: SinkExt<Message> + Unpin,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        if !self.peers.contains_key(device) {
            return json!({"error": format!("{} is not connected", device)});
        }
        let name = self.name(device);
        let bye = json!({"t": "bye", "reason": "disconnected by the computer"});
        // (over the relay: a direct path goes with the peer right below, its writer stopped
        // before it would get to the message - and the device, seeing only that the direct
        // connection was lost, would go on relaying to a bridge that no longer knows it)
        if let Err(e) = self.send_by(sink, device, &bye, false).await {
            log!("{}: could not say goodbye: {:#}", name, e);
        }
        self.peers.remove(device);
        self.paths.retain(|_, of| of != device);
        self.end_subscriptions(device);
        log!("{} was disconnected, as asked", name);
        write_status(self.files, self.config, true, &self.peers);
        json!({"disconnected": device, "name": name})
    }

    fn confirmed(&self) -> Vec<String> {
        self.peers
            .iter()
            .filter(|(_, peer)| peer.confirmed)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Ends what a device had going (its session is over): attached panes, forwarded connections.
    fn end_subscriptions(&mut self, device: &str) {
        self.tunnels.remove(device);
        self.forward_targets.remove(device);
        self.subscriptions.retain(|_, subscription| {
            let keep = subscription.device != device;
            if !keep {
                subscription.task.abort();
            }
            keep
        });
    }

    /// Answers a device's handshake (a new session replaces its last one).
    fn handshake(&mut self, device_id: &str, message: &Value) -> Result<Value> {
        // (read each time: devices pair while the bridge runs)
        let device = self
            .files
            .load_devices()
            .into_iter()
            .find(|d| d.id == device_id)
            .ok_or_else(|| anyhow!("not a paired device"))?;
        let public = decode_key(&device.public)?;
        let ephemeral = decode_key(message["e"].as_str().unwrap_or(""))?;
        let (session, host_ephemeral, confirm) = host_handshake(self.identity, public, ephemeral)?;
        self.end_subscriptions(device_id);
        self.peers.insert(
            device_id.to_owned(),
            Peer {
                device,
                session: Some(session),
                confirmed: false,
                relay_parts: Reassembler::default(),
                direct: None,
                direct_parts: Reassembler::default(),
                punch: None,
                since: state::now(),
            },
        );
        Ok(
            json!({"t": "relay", "to": device_id, "hs": "resp", "e": encode(&host_ephemeral), "c": encode(&confirm)}),
        )
    }

    /// Opens a frame from a device; returns the messages it completes.
    fn open(&mut self, device: &str, path: Path, frame: &[u8]) -> Vec<Value> {
        let Some(peer) = self.peers.get_mut(device) else {
            return vec![];
        };
        let Some(session) = peer.session.as_mut() else {
            return vec![];
        };
        let Ok((kind, payload)) = session.open(frame) else {
            return vec![];
        };
        let parts = match path {
            Path::Relay => &mut peer.relay_parts,
            Path::Direct => &mut peer.direct_parts,
        };
        match parts.push(kind, payload) {
            Ok(Some(message)) => serde_json::from_slice(&message).into_iter().collect(),
            _ => vec![],
        }
    }

    /// Sends a message to a device: on its direct stream if it has one, else through the relay.
    async fn send<S>(&mut self, sink: &mut S, device: &str, message: &Value) -> Result<()>
    where
        S: SinkExt<Message> + Unpin,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        self.send_by(sink, device, message, true).await
    }

    /// Sends a message to a device, over its direct path if it has one and `direct`, else
    /// through the relay.
    async fn send_by<S>(
        &mut self,
        sink: &mut S,
        device: &str,
        message: &Value,
        direct: bool,
    ) -> Result<()>
    where
        S: SinkExt<Message> + Unpin,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        let Some(peer) = self.peers.get_mut(device) else {
            return Ok(());
        };
        let Some(session) = peer.session.as_mut() else {
            return Ok(());
        };
        for frame in session.seal_message(message.to_string().as_bytes()) {
            let sent = direct
                && peer
                    .direct
                    .as_ref()
                    .map_or(false, |path| path.send(frame.clone()));
            if !sent {
                let relayed = json!({"t": "relay", "to": device, "d": encode(&frame)});
                sink.send(Message::text(relayed.to_string())).await?;
            }
        }
        Ok(())
    }

    /// Forgets a device's direct path that the device no longer uses: the stream went away
    /// without this side hearing of it (eg. a mobile network dropped it), and what is sent on it
    /// would never arrive - and no new direct path could be taken while it is held.
    fn drop_direct(&mut self, device: &str, why: &str) {
        let Some(peer) = self.peers.get_mut(device) else {
            return;
        };
        let Some(direct) = peer.direct.take() else {
            return;
        };
        self.paths.remove(&direct.id);
        log!(
            "{}: the direct connection is gone ({}), relaying",
            peer.device.name,
            why
        );
        write_status(self.files, self.config, true, &self.peers);
    }

    /// The server asks for a punch (a device wants a direct connection): the target's side.
    fn punch(
        &mut self,
        message: &Value,
        punch_port: Option<u16>,
        candidates: mpsc::UnboundedSender<(String, String, Candidate)>,
    ) {
        let device = message["device_id"].as_str().unwrap_or("").to_owned();
        let punch_id = message["punch_id"].as_str().unwrap_or("").to_owned();
        let ticket = message["ticket"].as_str().unwrap_or("").to_owned();
        let port = message["port"].as_u64().map(|p| p as u16).or(punch_port);
        let peer_addresses: Option<PeerAddresses> =
            serde_json::from_value(message["peer"].clone()).ok();
        // (a device asks for a punch only without a direct path: the one here is gone)
        self.drop_direct(&device, "it asked for a new one");
        let (Some(peer), Some(port), Some(addresses)) =
            (self.peers.get_mut(&device), port, peer_addresses)
        else {
            return;
        };
        if peer.session.is_none() || ticket.is_empty() {
            return;
        }
        if let Some((_, task)) = peer.punch.take() {
            task.abort();
        }
        log!(
            "punching a hole to {} at {}",
            peer.device.name,
            addresses.public
        );
        let host = self.server_host.clone();
        let id = punch_id.clone();
        let task = tokio::spawn(async move {
            match punch::punch_as_host(&host, port, &ticket, addresses).await {
                Ok(streams) => {
                    let (found, mut claimed) = mpsc::unbounded_channel();
                    let claiming = link::claim_as_host(streams, found);
                    while let Some(candidate) = claimed.recv().await {
                        if candidates
                            .send((device.clone(), id.clone(), candidate))
                            .is_err()
                        {
                            break;
                        }
                    }
                    claiming.abort();
                },
                Err(e) => log!("hole punching failed: {:#}", e),
            }
        });
        peer.punch = Some((punch_id, task));
    }

    /// A punched stream the device claimed: answered and taken if the claim is genuine.
    async fn claim(
        &mut self,
        device: &str,
        punch_id: &str,
        mut candidate: Candidate,
        inbound: mpsc::UnboundedSender<(u64, Option<Vec<u8>>)>,
    ) -> bool {
        let Some(peer) = self.peers.get_mut(device) else {
            return false;
        };
        if peer.direct.is_some() || peer.punch.as_ref().map(|(id, _)| id.as_str()) != Some(punch_id)
        {
            return false;
        }
        let Some(session) = peer.session.as_mut() else {
            return false;
        };
        match session.open(&candidate.frame) {
            Ok((Kind::PathHello, payload)) if payload == punch_id.as_bytes() => {},
            _ => return false,
        }
        let answer = session.seal(Kind::PathOk, punch_id.as_bytes());
        if link::answer_claim(&mut candidate.stream, &answer)
            .await
            .is_err()
        {
            return false;
        }
        self.next_path += 1;
        let path = DirectPath::spawn(self.next_path, candidate.stream, inbound);
        self.paths.insert(self.next_path, device.to_owned());
        peer.direct_parts = Reassembler::default();
        peer.direct = Some(path);
        if let Some((_, task)) = peer.punch.take() {
            task.abort();
        }
        true
    }

    /// A message from a device.
    #[allow(clippy::too_many_arguments)]
    async fn handle<S>(
        &mut self,
        sink: &mut S,
        device: &str,
        message: Value,
        watch: &mut Watch,
        history: &VecDeque<Value>,
        out: &mpsc::UnboundedSender<Outgoing>,
        reload: &mpsc::UnboundedSender<()>,
    ) -> Result<()>
    where
        S: SinkExt<Message> + Unpin,
        S::Error: std::error::Error + Send + Sync + 'static,
    {
        if let Some(peer) = self.peers.get_mut(device) {
            if !peer.confirmed {
                peer.confirmed = true;
                log!("{} connected (end-to-end encrypted)", peer.device.name);
                write_status(self.files, self.config, true, &self.peers);
            }
        }
        match message["t"].as_str().unwrap_or("") {
            "hello" => {
                let state = json!({"t": "state", "state": watch.state()});
                self.send(sink, device, &state).await?;
                let notifications = json!({"t": "notifications", "notifications": history});
                self.send(sink, device, &notifications).await?;
            },
            "req" => {
                let id = message["id"].clone();
                let method = message["method"].as_str().unwrap_or("").to_owned();
                let params = message["params"].clone();
                let answer = match method.as_str() {
                    "state.get" => Some(Ok(watch.state())),
                    "pane.attach" => Some(self.attach(device, &params, out)),
                    "session.follow" => Some(self.follow(device, &params, &watch.sessions, out)),
                    "pane.detach" => Some(self.detach(device, &params)),
                    "pane.resize" => Some(self.resize(device, &params)),
                    _ => None,
                };
                match answer {
                    Some(result) => self.send(sink, device, &response(id, result)).await?,
                    None => {
                        let (shared, out, reload) =
                            (self.shared.clone(), out.clone(), reload.clone());
                        let (tasks, sessions) = (watch.tasks.clone(), watch.sessions.clone());
                        let files = state::Files {
                            cache_dir: self.files.cache_dir.clone(),
                        };
                        let device = device.to_owned();
                        tokio::spawn(async move {
                            let result = handle(
                                &shared, &files, &tasks, &sessions, &device, &method, &params,
                            )
                            .await;
                            if result.is_ok() && method.starts_with("task.") {
                                let _ = reload.send(());
                            }
                            if let Err(e) = &result {
                                log!("{} from {} failed: {:#}", method, device, e);
                            }
                            let _ = out.send((device, response(id, result)));
                        });
                    },
                }
            },
            kind if kind.starts_with("fwd.") => self.forward(device, &message, out),
            _ => {},
        }
        Ok(())
    }

    /// A forwarded connection's message: `fwd.open` connects to the port asked for (if allowed),
    /// the others go to the connection's tunnel.
    fn forward(&mut self, device: &str, message: &Value, out: &mpsc::UnboundedSender<Outgoing>) {
        if message["t"] != "fwd.open" {
            if let Some(tunnels) = self.tunnels.get_mut(device) {
                tunnels.handle(message);
            }
            return;
        }
        let Some(id) = message["id"].as_u64() else {
            return;
        };
        let name = self
            .peers
            .get(device)
            .map_or(device, |peer| peer.device.name.as_str())
            .to_owned();
        let refuse = |error: &str| {
            log!(
                "{} asked to forward {}:{}: refused, {}",
                name,
                message["host"],
                message["port"],
                error
            );
            let _ = out.send((
                device.to_owned(),
                json!({"t": "fwd.close", "id": id, "error": error}),
            ));
        };
        let host = message["host"]
            .as_str()
            .unwrap_or("localhost")
            .trim()
            .to_owned();
        let Some(port) = message["port"].as_u64().filter(|p| (1..=65535).contains(p)) else {
            return refuse("invalid port");
        };
        if !self.shared.allow_forwarding {
            return refuse("port forwarding is turned off on this computer");
        }
        if host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return refuse("invalid host");
        }
        if !self.shared.forward_any_host && !forward::is_loopback(&host) {
            return refuse("only this computer's own ports (localhost) can be forwarded");
        }
        let tunnels = self.tunnels.entry(device.to_owned()).or_default();
        tunnels.reap();
        if tunnels.contains(id) {
            return;
        }
        if tunnels.len() >= MAX_TUNNELS_PER_DEVICE {
            return refuse("too many forwarded connections");
        }
        let (out, device_id) = (out.clone(), device.to_owned());
        let send: forward::Out =
            Arc::new(move |message| out.send((device_id.clone(), message)).is_ok());
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let target = if host.contains(':') {
            format!("[{}]:{}", host, port)
        } else {
            format!("{}:{}", host, port)
        };
        self.forward_targets
            .entry(device.to_owned())
            .or_default()
            .insert(id, target);
        let tunnels = self.tunnels.entry(device.to_owned()).or_default();
        tunnels.start(
            id,
            0,
            forward::connect_to(host, port as u16),
            send,
            forward::WINDOW,
            true,
        );
    }

    fn attach(
        &mut self,
        device: &str,
        params: &Value,
        out: &mpsc::UnboundedSender<Outgoing>,
    ) -> Result<Value> {
        let session = param(params, "session")?;
        let pane = pane_param(params)?;
        let scrollback = params["scrollback"]
            .as_u64()
            .map(|lines| lines.min(10_000) as usize);
        // (a size changes the tab's size on the host, for everyone: like typing into it)
        let size = PaneSize::from_params(params)?;
        if size.is_some() && !self.shared.allow_pane_input {
            bail!("changing panes is turned off on this computer");
        }
        self.make_room(device, out);
        let mut subscription = self
            .shared
            .zellij
            .subscribe(session, &pane, scrollback, size)?;
        let (resize, mut resizes) = mpsc::unbounded_channel::<PaneSize>();
        self.next_subscription += 1;
        let sub = format!("s{}", self.next_subscription);
        let (out, device_id, sub_id) = (out.clone(), device.to_owned(), sub.clone());
        let task = tokio::spawn(async move {
            let stream = |mut body: Value| {
                body["t"] = json!("stream");
                body["sub"] = json!(sub_id);
                out.send((device_id.clone(), body)).is_ok()
            };
            let render = |event: &Value| json!({"kind": "render", "viewport": event["viewport"], "scrollback": event["scrollback"], "initial": event["is_initial"], "cursor": event["cursor"]});
            // renders can come much faster than a phone needs them: the last one at most every
            // `RENDER_INTERVAL` (the first one, which has the scrollback, right away)
            let mut latest: Option<Value> = None;
            let mut tick = tokio::time::interval(RENDER_INTERVAL);
            loop {
                tokio::select! {
                    event = subscription.next() => match event {
                        Some(event) if event["event"] == "pane_update" => {
                            if event["is_initial"].as_bool().unwrap_or(false) {
                                if !stream(render(&event)) { return; }
                            } else {
                                latest = Some(event);
                            }
                        },
                        Some(event) if event["event"] == "pane_closed" => break,
                        Some(_) => {},
                        None => break,
                    },
                    _ = tick.tick() => {
                        if let Some(event) = latest.take() {
                            if !stream(render(&event)) { return; }
                        }
                    },
                    Some(size) = resizes.recv() => {
                        if subscription.resize(size).await.is_err() { break; }
                    },
                }
            }
            if let Some(event) = latest.take() {
                stream(render(&event));
            }
            stream(json!({"kind": "closed"}));
        });
        let resize = size.map(|_| resize);
        self.subscriptions.insert(
            sub.clone(),
            Subscription {
                device: device.to_owned(),
                number: self.next_subscription,
                task,
                resize,
            },
        );
        Ok(json!({"sub": sub}))
    }

    /// Follows a transcript (`session.follow`): what is written to it after `after` comes as
    /// `{kind: "transcript", messages, start, end, size}` streams, within [`FOLLOW_INTERVAL`] of
    /// being written; `{kind: "reset"}` when it is no longer what it was (it got shorter).
    fn follow(
        &mut self,
        device: &str,
        params: &Value,
        sessions: &[ClaudeSession],
        out: &mpsc::UnboundedSender<Outgoing>,
    ) -> Result<Value> {
        let (path, context) = chat_source(&self.shared, sessions, device, params)?;
        let limits = transcript::Limits::brief(params["everything"].as_bool().unwrap_or(false));
        let mut end = params["after"].as_u64().unwrap_or(0);
        self.make_room(device, out);
        self.next_subscription += 1;
        let sub = format!("s{}", self.next_subscription);
        let (out, device_id, sub_id) = (out.clone(), device.to_owned(), sub.clone());
        let task = tokio::spawn(async move {
            let stream = |mut body: Value| {
                body["t"] = json!("stream");
                body["sub"] = json!(sub_id);
                out.send((device_id.clone(), body)).is_ok()
            };
            loop {
                let size = tokio::fs::metadata(&path).await.map(|m| m.len()).ok();
                match size {
                    Some(size) if size < end => {
                        stream(json!({"kind": "reset"}));
                        return;
                    },
                    Some(size) if size > end => {
                        let (path, context) = (path.clone(), context.clone());
                        let read = tokio::task::spawn_blocking(move || {
                            transcript::read(&path, transcript::Range::After(end), limits)
                                .map(|piece| (context.messages(&piece.messages), piece))
                        })
                        .await;
                        if let Ok(Ok((messages, piece))) = read {
                            // (lines with nothing to show are not worth a message: the device
                            // follows again from its last `end`, which reads them again)
                            if !messages.is_empty()
                                && !stream(
                                    json!({"kind": "transcript", "messages": messages, "start": piece.start, "end": piece.end, "size": piece.size}),
                                )
                            {
                                return;
                            }
                            let moved = piece.end != end;
                            end = piece.end;
                            if piece.more && moved {
                                continue;
                            }
                        }
                    },
                    _ => {},
                }
                tokio::time::sleep(FOLLOW_INTERVAL).await;
            }
        });
        self.subscriptions.insert(
            sub.clone(),
            Subscription {
                device: device.to_owned(),
                number: self.next_subscription,
                task,
                resize: None,
            },
        );
        Ok(json!({"sub": sub}))
    }

    fn resize(&mut self, device: &str, params: &Value) -> Result<Value> {
        let sub = param(params, "sub")?;
        let size =
            PaneSize::from_params(params)?.ok_or_else(|| anyhow!("missing columns and rows"))?;
        match self.subscriptions.get(sub) {
            Some(subscription) if subscription.device == device => {
                let resize = subscription
                    .resize
                    .as_ref()
                    .ok_or_else(|| anyhow!("not attached with a size"))?;
                resize.send(size).map_err(|_| anyhow!("the pane closed"))?;
                Ok(json!({}))
            },
            _ => bail!("no such subscription"),
        }
    }

    /// Makes room for one more subscription of a device: past `MAX_SUBSCRIPTIONS_PER_DEVICE`, its
    /// oldest ones end (it is told they closed). A device can lose track of a subscription - the
    /// answer to its attach lost when the link went, or a pane closed on it while it was
    /// reconnecting - and those were never detached: they added up until it could attach nothing
    /// ("too many attached panes"), short of reconnecting.
    fn make_room(&mut self, device: &str, out: &mpsc::UnboundedSender<Outgoing>) {
        self.subscriptions.retain(|_, s| !s.task.is_finished());
        loop {
            let of_device = self
                .subscriptions
                .iter()
                .filter(|(_, s)| s.device == device);
            if of_device.clone().count() < MAX_SUBSCRIPTIONS_PER_DEVICE {
                return;
            }
            let Some(oldest) = of_device
                .min_by_key(|(_, s)| s.number)
                .map(|(sub, _)| sub.clone())
            else {
                return;
            };
            if let Some(subscription) = self.subscriptions.remove(&oldest) {
                subscription.task.abort();
            }
            let _ = out.send((
                device.to_owned(),
                json!({"t": "stream", "sub": oldest, "kind": "closed", "error": "replaced by a newer one (too many attached panes)"}),
            ));
        }
    }

    fn detach(&mut self, device: &str, params: &Value) -> Result<Value> {
        let sub = param(params, "sub")?;
        match self.subscriptions.get(sub) {
            Some(subscription) if subscription.device == device => {
                self.subscriptions
                    .remove(sub)
                    .expect("present")
                    .task
                    .abort();
                Ok(json!({}))
            },
            _ => bail!("no such subscription"),
        }
    }
}

impl Drop for Bridge<'_> {
    fn drop(&mut self) {
        for (_, subscription) in self.subscriptions.drain() {
            subscription.task.abort();
        }
    }
}

/// What the server pushes (the only thing that is not end-to-end encrypted), as configured.
fn push_message(notification: &Notification, content: PushContent) -> Option<Value> {
    let mut value = notification.to_json();
    match content {
        PushContent::Off => return None,
        PushContent::Full => {},
        PushContent::Generic => {
            value["body"] = json!("Open Zellij Remote to see it");
        },
    }
    Some(json!({"t": "notify", "notification": value}))
}

fn response(id: Value, result: Result<Value>) -> Value {
    match result {
        Ok(result) => json!({"t": "res", "id": id, "ok": true, "result": result}),
        Err(e) => json!({"t": "res", "id": id, "ok": false, "error": format!("{:#}", e)}),
    }
}

fn param<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| anyhow!("missing {}", key))
}

/// A pane param: `terminal_3`, `plugin_2`, or a bare number (which Zellij takes for a terminal).
fn pane_param(params: &Value) -> Result<String> {
    match &params["pane"] {
        Value::String(pane) => Ok(pane.clone()),
        Value::Number(pane) => Ok(format!("terminal_{}", pane)),
        _ => bail!("missing pane"),
    }
}

/// The transcript a chat request is about - a Claude session's, or (with `agent`) one of its sub
/// agents' - and how to show its messages to `device`.
fn chat_source(
    shared: &Shared,
    sessions: &[ClaudeSession],
    device: &str,
    params: &Value,
) -> Result<(std::path::PathBuf, ChatContext)> {
    let id = param(params, "id")?;
    let session = sessions
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| anyhow!("no such session"))?;
    let path = session.transcript.as_deref().ok_or_else(|| {
        anyhow!("Claude Code has not said where this session's transcript is (yet)")
    })?;
    let mut path = std::path::PathBuf::from(path);
    if let Some(agent) = params["agent"].as_str() {
        path = transcript::agent_path(&path, agent)?;
    }
    let context = ChatContext {
        offers: shared.offers.clone(),
        device: device.to_owned(),
        home: shared.home.clone(),
        cwd: session.cwd.clone(),
        allow_files: shared.allow_files,
    };
    Ok((path, context))
}

/// How chat messages are sent to a device: with the files they mention, offered.
#[derive(Clone)]
struct ChatContext {
    offers: Offers,
    device: String,
    home: String,
    cwd: String,
    allow_files: bool,
}

impl ChatContext {
    fn messages(&self, messages: &[transcript::Message]) -> Vec<Value> {
        let home = std::path::Path::new(&self.home);
        messages
            .iter()
            .map(|message| {
                let mut value = message.to_json();
                // (what the user and Claude say, and the file a tool or note is about)
                let text = match (&message.file, message.role) {
                    (Some(file), _) => file.as_str(),
                    (None, "user" | "assistant") => message.text.as_str(),
                    _ => "",
                };
                if self.allow_files && !text.is_empty() {
                    let cwd = std::path::PathBuf::from(message.cwd.as_deref().unwrap_or(&self.cwd));
                    let found = screen_files::find_in_text(
                        &self.offers,
                        &self.device,
                        text,
                        Some(&cwd),
                        home,
                        MAX_FILES_PER_MESSAGE,
                    );
                    if !found.is_empty() {
                        value["files"] = json!(found);
                    }
                }
                value
            })
            .collect()
    }
}

fn task_id(params: &Value) -> Result<u64> {
    param(params, "id")?
        .parse()
        .map_err(|_| anyhow!("invalid task id"))
}

async fn handle(
    shared: &Shared,
    files: &state::Files,
    tasks: &[Task],
    sessions: &[ClaudeSession],
    device: &str,
    method: &str,
    params: &Value,
) -> Result<Value> {
    let types_into_panes = matches!(
        method,
        "task.send"
            | "session.send"
            | "pane.input"
            | "pane.keys"
            | "session.key"
            | "pane.focus"
            | "zellij.new_tab"
            | "zellij.new_agent_tab"
            | "zellij.start_session"
    );
    if types_into_panes && !shared.allow_pane_input {
        bail!("not allowed");
    }
    if matches!(method, "task.upsert" | "task.delete" | "task.run") && !shared.allow_task_changes {
        bail!("not allowed");
    }
    if method.starts_with("file.") && !shared.allow_files {
        bail!("opening files is turned off on this computer");
    }
    let zellij = &shared.zellij;
    let submit = params["submit"].as_bool().unwrap_or(true);
    match method {
        "task.upsert" => {
            let input: TaskInput =
                serde_json::from_value(params["task"].clone()).context("invalid task")?;
            let id = files.update_tasks(|doc| state::upsert_task(doc, &input, &shared.home))?;
            Ok(json!({"id": id.to_string()}))
        },
        "task.delete" => {
            let id = task_id(params)?;
            files.update_tasks(|doc| state::delete_task(doc, id))?;
            Ok(json!({}))
        },
        "task.run" => {
            let id = task_id(params)?;
            files.update_tasks(|doc| state::run_task_now(doc, id, state::now()))?;
            Ok(json!({}))
        },
        "task.send" => {
            let id = task_id(params)?;
            let task = tasks
                .iter()
                .find(|task| task.id == id)
                .ok_or_else(|| anyhow!("no such task"))?;
            // the pane of its last run (as the palette recorded it, or as its session reported)
            let session = sessions
                .iter()
                .find(|s| s.task_run == task.last_run.map(|run| (id, run)) && s.is_live());
            let zellij_session = task
                .last_session
                .clone()
                .or_else(|| session.and_then(|s| s.zellij_session.clone()));
            let pane = task.last_pane.or_else(|| session.and_then(|s| s.pane));
            let (Some(zellij_session), Some(pane)) = (zellij_session, pane) else {
                bail!("the task is not running");
            };
            if task.run_status.as_deref() == Some("exited") {
                bail!("the task is not running");
            }
            zellij
                .send_message(
                    &zellij_session,
                    &format!("terminal_{}", pane),
                    param(params, "text")?,
                    submit,
                )
                .await?;
            Ok(json!({}))
        },
        "session.send" | "session.key" => {
            let id = param(params, "id")?;
            let session = sessions
                .iter()
                .find(|s| s.id == id)
                .ok_or_else(|| anyhow!("no such session"))?;
            let (text, keys) = if method == "session.key" {
                ("", vec![param(params, "key")?.to_owned()])
            } else {
                let text = param(params, "text")?;
                (
                    text,
                    if submit {
                        vec!["Enter".to_owned()]
                    } else {
                        vec![]
                    },
                )
            };
            match session.input() {
                Some(SessionInput::Pane(zellij_session, pane)) => {
                    let pane = format!("terminal_{}", pane);
                    if method == "session.key" {
                        zellij.send_keys(zellij_session, &pane, &keys).await?;
                    } else {
                        zellij
                            .send_message(zellij_session, &pane, text, submit)
                            .await?;
                    }
                },
                // (a Claude in a terminal outside Zellij, eg. Windows Terminal: typed into its
                // console)
                Some(SessionInput::Console(pid)) => {
                    if text.chars().count() > zellij::MAX_MESSAGE_CHARS {
                        bail!("the message is too long");
                    }
                    let input = console_input::ConsoleInput {
                        text: text.to_owned(),
                        keys,
                    };
                    console_input::type_into(&zellij.program, &files.cache_dir, pid, &input)
                        .await?;
                },
                None if session.is_live() => bail!("the session is not running in Zellij"),
                None => bail!("the session ended"),
            }
            Ok(json!({}))
        },
        "zellij.sessions" => Ok(json!({"sessions": zellij.sessions().await?})),
        "zellij.panes" => Ok(json!({"panes": zellij.panes(param(params, "session")?).await?})),
        "zellij.start_session" => {
            // (no name: one made up, as Zellij would)
            let session = match params["session"].as_str().map(str::trim) {
                Some(name) if !name.is_empty() => name.to_owned(),
                _ => new_session_name(),
            };
            zellij.start_session(&session).await?;
            Ok(json!({"session": session}))
        },
        "zellij.new_tab" | "zellij.new_agent_tab" => {
            let text = |key: &str| {
                params[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
            };
            // (`~` is the home folder, as in a shell)
            let cwd = text("cwd").map(|cwd| match cwd.strip_prefix('~') {
                Some(rest) => format!("{}{}", shared.home, rest),
                None => cwd.to_owned(),
            });
            let session = param(params, "session")?;
            let panes = if method == "zellij.new_agent_tab" {
                zellij
                    .new_agent_tab(session, param(params, "agent")?, cwd.as_deref())
                    .await?
            } else {
                zellij
                    .new_tab(session, text("name"), cwd.as_deref())
                    .await?
            };
            Ok(json!({"panes": panes}))
        },
        "pane.input" => {
            let data = param(params, "data")?;
            let (session, pane) = (param(params, "session")?, pane_param(params)?);
            shared
                .typist
                .write(zellij, session, &pane, data.as_bytes().to_vec())
                .await?;
            Ok(json!({}))
        },
        "pane.keys" => {
            let keys: Vec<String> =
                serde_json::from_value(params["keys"].clone()).context("invalid keys")?;
            zellij
                .send_keys(param(params, "session")?, &pane_param(params)?, &keys)
                .await?;
            Ok(json!({}))
        },
        "pane.focus" => {
            zellij
                .focus(param(params, "session")?, &pane_param(params)?)
                .await?;
            Ok(json!({}))
        },
        "file.find" => {
            let (session, pane) = (param(params, "session")?, pane_param(params)?);
            let (lines, cwd) = tokio::try_join!(
                zellij.screen(session, &pane),
                zellij.pane_cwd(session, &pane)
            )?;
            let at = match (params["row"].as_u64(), params["column"].as_u64()) {
                (Some(row), Some(column)) => Some((row as usize, column as usize)),
                _ => None,
            };
            let (offers, device, home) = (
                shared.offers.clone(),
                device.to_owned(),
                shared.home.clone(),
            );
            // (it stats and reads files: off the bridge's threads)
            let files = tokio::task::spawn_blocking(move || {
                let cwd = cwd.map(std::path::PathBuf::from);
                screen_files::find(
                    &offers,
                    &device,
                    &lines,
                    at,
                    cwd.as_deref(),
                    std::path::Path::new(&home),
                )
            })
            .await?;
            Ok(json!({"files": files}))
        },
        "session.transcript" => {
            // (a session that has just started may not have said where its transcript is: it
            // has nothing in it yet)
            let unsaid = sessions
                .iter()
                .any(|s| s.id == params["id"].as_str().unwrap_or("") && s.transcript.is_none());
            if unsaid && params["agent"].is_null() {
                return Ok(json!({"messages": [], "start": 0, "end": 0, "size": 0, "more": false}));
            }
            let (path, context) = chat_source(shared, sessions, device, params)?;
            let range = match (params["after"].as_u64(), params["before"].as_u64()) {
                (Some(after), _) => transcript::Range::After(after),
                (None, Some(before)) => transcript::Range::Before(before),
                (None, None) => transcript::Range::Last,
            };
            let limits = transcript::Limits::brief(params["everything"].as_bool().unwrap_or(false));
            // (it reads files, and looks up the paths the messages mention: off the bridge's threads)
            tokio::task::spawn_blocking(move || {
                let piece = transcript::read(&path, range, limits)?;
                Ok::<_, anyhow::Error>(json!({
                    "messages": context.messages(&piece.messages),
                    "start": piece.start,
                    "end": piece.end,
                    "size": piece.size,
                    "more": piece.more,
                }))
            })
            .await?
        },
        "session.entry" => {
            let (path, context) = chat_source(shared, sessions, device, params)?;
            let offset = params["offset"]
                .as_u64()
                .ok_or_else(|| anyhow!("missing offset"))?;
            tokio::task::spawn_blocking(move || {
                let messages = transcript::entry(&path, offset)?;
                Ok::<_, anyhow::Error>(json!({"messages": context.messages(&messages)}))
            })
            .await?
        },
        "fs.list" => {
            let text = params["path"].as_str().unwrap_or("").to_owned();
            let home = shared.home.clone();
            // (it reads a folder: off the bridge's threads)
            tokio::task::spawn_blocking(move || {
                super::folders::list(&text, std::path::Path::new(&home))
            })
            .await?
        },
        "file.read" => {
            let token = param(params, "token")?.to_owned();
            let offset = params["offset"].as_u64().unwrap_or(0);
            let length = params["length"]
                .as_u64()
                .unwrap_or(screen_files::MAX_READ as u64) as usize;
            let (offers, device) = (shared.offers.clone(), device.to_owned());
            tokio::task::spawn_blocking(move || {
                screen_files::read(&offers, &device, &token, offset, length)
            })
            .await?
        },
        _ => bail!("unknown method {}", method),
    }
}

/// A name for a session started from a device without one: `phone-` and four letters or digits.
fn new_session_name() -> String {
    use rand_core::{OsRng, RngCore};
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let suffix: String = (0..4)
        .map(|_| CHARS[(OsRng.next_u32() as usize) % CHARS.len()] as char)
        .collect();
    format!("phone-{}", suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_up_session_name_is_one_zellij_takes() {
        let name = new_session_name();
        assert!(name.starts_with("phone-") && name.len() == 10, "{}", name);
        assert!(super::super::zellij::check_session_name(&name).is_ok());
        assert_ne!(name, new_session_name());
    }

    #[test]
    fn pushes_say_only_what_is_allowed() {
        let notification = Notification {
            id: "n".into(),
            title: "AI task done".into(),
            body: "Fix the secret bug".into(),
            kind: "done",
            task_id: Some(7),
            session_id: None,
        };
        assert!(push_message(&notification, PushContent::Off).is_none());
        let full = push_message(&notification, PushContent::Full).unwrap();
        assert_eq!(full["notification"]["body"], "Fix the secret bug");
        let generic = push_message(&notification, PushContent::Generic).unwrap();
        assert_eq!(generic["notification"]["title"], "AI task done");
        assert!(!generic.to_string().contains("secret"));
    }
}
