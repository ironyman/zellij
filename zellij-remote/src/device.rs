//! The device side (the mobile app, through its native library): pairs with a bridge, then keeps
//! an end-to-end encrypted session with it - directly over a hole punched TCP stream when the
//! NATs on the way allow it, through the server's relay when they do not (which the app is told,
//! so that it can say the link is slower but just as private).
//!
//! The app talks to it with JSON: what it sends goes to the bridge (requests, see remote/docs/PROTOCOL.md),
//! and it gets back what the bridge sends plus `link` and `presence` events.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::time::{sleep_until, Instant};
use tokio_tungstenite::tungstenite::Message;

use crate::crypto::{DeviceHandshake, Identity, Kind, Reassembler, Session};
use crate::link::{self, Candidate, DirectPath, Path};
use crate::pairing;
use crate::punch;
use crate::wire::{self, decode, decode_key, encode};

/// What a device keeps after pairing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevicePairing {
    pub server: String,
    pub token: String,
    pub device_id: String,
    pub host_id: String,
    pub host_name: String,
    /// The bridge's public key (base64).
    pub host_public: String,
    /// This device's secret key (base64).
    pub device_secret: String,
}

/// Pairs with the bridge that shows `code` (blocking).
pub fn pair(server: &str, code: &str, name: &str, platform: &str, push: Option<Value>) -> Result<DevicePairing> {
    let server = server.trim().trim_end_matches('/').to_owned();
    let (code_id, secret) = pairing::split(code)?;
    let identity = Identity::generate();
    let device_public = identity.public_bytes();
    let mut body = json!({
        "code_id": code_id,
        "name": name,
        "platform": platform,
        "device_public": encode(&device_public),
        "device_proof": encode(&pairing::device_proof(&secret, &device_public)),
    });
    if let Some(push) = push {
        body["push"] = push;
    }
    let answer: Value = match crate::wire::http().post(&format!("{}/v1/pair", server)).send_json(&body) {
        Ok(mut response) => response.body_mut().read_json()?,
        Err(ureq::Error::StatusCode(403)) => bail!("the code is wrong or expired"),
        Err(ureq::Error::StatusCode(504)) => bail!("the bridge did not answer"),
        Err(ureq::Error::StatusCode(status)) => bail!("the server said {}", status),
        Err(e) => return Err(e).context(format!("could not reach {}", server)),
    };
    let field = |key: &str| {
        answer[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("the server's answer has no {}", key))
    };
    let host_public = decode_key(&field("host_public")?)?;
    let host_proof = decode(&field("host_proof")?)?;
    // the bridge proves it saw the same secret: no one in the middle swapped the keys
    if !pairing::check_host_proof(&secret, &host_public, &device_public, &host_proof) {
        bail!("the bridge's answer does not match the code: pairing refused");
    }
    Ok(DevicePairing {
        server,
        token: field("token")?,
        device_id: field("device_id")?,
        host_id: answer["host"]["id"].as_str().unwrap_or("").to_owned(),
        host_name: answer["host"]["name"].as_str().unwrap_or("").to_owned(),
        host_public: encode(&host_public),
        device_secret: encode(&identity.secret_bytes()),
    })
}

/// What the app asks of the client.
pub enum Command {
    /// A message for the bridge (eg. a request).
    Send(Value),
    /// Try the direct connection again now.
    RetryDirect,
    Stop,
}

/// A running client: send it commands, read its events.
pub struct Client {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::UnboundedReceiver<Value>,
}

/// Starts the client (on the current tokio runtime).
pub fn start(pairing: DevicePairing) -> Result<Client> {
    let identity = Identity::from_secret(decode_key(&pairing.device_secret)?);
    let host_public = decode_key(&pairing.host_public)?;
    let (commands, command_rx) = mpsc::unbounded_channel();
    let (event_tx, events) = mpsc::unbounded_channel();
    tokio::spawn(run(pairing, identity, host_public, command_rx, event_tx));
    Ok(Client { commands, events })
}

fn link_event(status: &str, detail: Option<&str>) -> Value {
    json!({"t": "link", "status": status, "detail": detail})
}

const MAX_QUEUED: usize = 100;
const MAX_BACKOFF: Duration = Duration::from_secs(60);

async fn run(
    pairing: DevicePairing,
    identity: Identity,
    host_public: [u8; 32],
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: mpsc::UnboundedSender<Value>,
) {
    let mut backoff = Duration::from_secs(1);
    let mut queued: VecDeque<Value> = VecDeque::new();
    loop {
        let _ = events.send(link_event("connecting", None));
        let outcome = connect_once(&pairing, &identity, host_public, &mut commands, &events, &mut queued).await;
        match outcome {
            Ok(Outcome::Stopped) => return,
            Ok(Outcome::Unpaired) => {
                let _ = events.send(json!({"t": "unpaired"}));
                return;
            },
            Ok(Outcome::Lost) => backoff = Duration::from_secs(1),
            // (the server refused the token: revoked)
            Err(e) if e.to_string() == "unpaired" => {
                let _ = events.send(json!({"t": "unpaired"}));
                return;
            },
            Err(e) => {
                let _ = events.send(link_event("offline", Some(&format!("{:#}", e))));
            },
        }
        let _ = events.send(json!({"t": "presence", "online": false}));
        // wait, but keep taking commands (and stop when asked)
        let wake = Instant::now() + backoff;
        loop {
            tokio::select! {
                _ = sleep_until(wake) => break,
                command = commands.recv() => match command {
                    None | Some(Command::Stop) => return,
                    Some(Command::Send(message)) => {
                        if queued.len() < MAX_QUEUED { queued.push_back(message); }
                    },
                    Some(Command::RetryDirect) => break,
                },
            }
        }
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

enum Outcome {
    Stopped,
    Unpaired,
    Lost,
}

/// One connection to the server, for as long as it lasts.
async fn connect_once(
    pairing: &DevicePairing,
    identity: &Identity,
    host_public: [u8; 32],
    commands: &mut mpsc::UnboundedReceiver<Command>,
    events: &mpsc::UnboundedSender<Value>,
    queued: &mut VecDeque<Value>,
) -> Result<Outcome> {
    let url = wire::ws_url(&pairing.server, &pairing.token, &[])?;
    let (socket, _) = tokio_tungstenite::connect_async_tls_with_config(
        url.as_str(),
        None,
        false,
        Some(wire::tls_connector()),
    )
    .await
    .map_err(|e| match e {
        tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 401 => {
            anyhow!("unpaired")
        },
        e => anyhow!(e),
    })?;
    let server_host = url::Url::parse(&pairing.server)?
        .host_str()
        .unwrap_or("localhost")
        .to_owned();
    let (mut sink, mut stream) = socket.split();
    let mut state = DeviceLink::new(identity.clone(), host_public);
    let (direct_tx, mut direct_rx) = mpsc::unbounded_channel::<(u64, Option<Vec<u8>>)>();
    let (candidate_tx, mut candidate_rx) = mpsc::unbounded_channel::<Candidate>();
    let mut punch_port: Option<u16> = None;
    // when to try the direct path (again), and when a running try is over
    let mut punch_at: Option<Instant> = None;
    let mut punch_deadline: Option<Instant> = None;
    let mut punch_tasks: Vec<tokio::task::JoinHandle<()>> = vec![];
    // Whether data may flow: only once the direct path is up, or known not to be possible - so
    // that nothing goes through the relay while a direct connection may still come.
    let mut ready = false;
    let far = || Instant::now() + Duration::from_secs(3600);

    loop {
        // what to send now: queued messages once there is a session and a path
        if state.session.is_some() && ready {
            while let Some(message) = queued.pop_front() {
                for out in state.seal(&message) {
                    if let Some(relayed) = out {
                        sink.send(Message::text(relayed.to_string())).await?;
                    }
                }
            }
        }
        tokio::select! {
            message = stream.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Close(frame))) => {
                        if frame.as_ref().map_or(false, |f| u16::from(f.code) == 4001) {
                            return Ok(Outcome::Unpaired);
                        }
                        return Ok(Outcome::Lost);
                    },
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(e.into()),
                    None => return Ok(Outcome::Lost),
                };
                let Ok(message) = serde_json::from_str::<Value>(&text) else { continue };
                match message["t"].as_str().unwrap_or("") {
                    "welcome" => {
                        punch_port = message["punch_port"].as_u64().map(|p| p as u16);
                        let online = message["host"]["online"].as_bool().unwrap_or(false);
                        let _ = events.send(json!({"t": "presence", "online": online}));
                        if online {
                            sink.send(Message::text(state.start_handshake().to_string())).await?;
                            let _ = events.send(link_event("securing", None));
                        } else {
                            let _ = events.send(link_event("offline", Some("the bridge is not running")));
                        }
                    },
                    "presence" => {
                        let online = message["online"].as_bool().unwrap_or(false);
                        let _ = events.send(json!({"t": "presence", "online": online}));
                        state.reset();
                        ready = false;
                        punch_tasks.drain(..).for_each(|task| task.abort());
                        punch_at = None;
                        punch_deadline = None;
                        if online {
                            sink.send(Message::text(state.start_handshake().to_string())).await?;
                            let _ = events.send(link_event("securing", None));
                        } else {
                            let _ = events.send(link_event("offline", Some("the bridge is not running")));
                        }
                    },
                    "relay" => {
                        if message["hs"] == "resp" {
                            match state.finish_handshake(&message) {
                                Ok(()) => {
                                    // first: what the bridge has (state, notifications)
                                    queued.push_front(json!({"t": "hello"}));
                                    punch_at = Some(Instant::now());
                                    let _ = events.send(link_event("punching", None));
                                },
                                Err(e) => {
                                    let _ = events.send(link_event("offline", Some(&format!("{:#}", e))));
                                },
                            }
                        } else if let Some(data) = message["d"].as_str() {
                            for message in state.open(Path::Relay, &decode(data)?) {
                                let _ = events.send(message);
                            }
                        }
                    },
                    "punch.ticket" => {
                        let (Some(port), Some(ticket), Some(punch_id)) = (
                            message["port"].as_u64().or(punch_port.map(u64::from)),
                            message["ticket"].as_str(),
                            message["punch_id"].as_str(),
                        ) else { continue };
                        let Some(hello) = state.seal_hello(punch_id) else { continue };
                        state.punch_id = Some(punch_id.to_owned());
                        let (host, ticket) = (server_host.clone(), ticket.to_owned());
                        let candidates = candidate_tx.clone();
                        punch_tasks.push(tokio::spawn(async move {
                            if let Ok((_, streams)) = punch::punch_as_device(&host, port as u16, &ticket).await {
                                let _ = link::claim_as_device(streams, hello, candidates).await;
                            }
                        }));
                    },
                    "punch.error" => {
                        // (the deadline below reports it and falls back to the relay)
                        punch_deadline = Some(Instant::now());
                    },
                    _ => {},
                }
            },
            Some(candidate) = candidate_rx.recv() => {
                if state.accept_candidate(candidate, direct_tx.clone()) {
                    ready = true;
                    punch_deadline = None;
                    punch_tasks.drain(..).for_each(|task| task.abort());
                    let _ = events.send(link_event("direct", None));
                }
            },
            Some((path_id, frame)) = direct_rx.recv() => match frame {
                Some(frame) => {
                    if state.direct.as_ref().map(|d| d.id) == Some(path_id) {
                        for message in state.open(Path::Direct, &frame) {
                            let _ = events.send(message);
                        }
                    }
                },
                None => {
                    if state.direct.as_ref().map(|d| d.id) == Some(path_id) {
                        state.direct = None;
                        let _ = events.send(link_event("relay", Some("the direct connection was lost")));
                        punch_at = Some(Instant::now() + link::RETRY_LOST_AFTER);
                    }
                },
            },
            _ = sleep_until(punch_at.unwrap_or_else(far)), if punch_at.is_some() => {
                punch_at = None;
                if state.session.is_some() && state.direct.is_none() {
                    if punch_port.is_none() {
                        ready = true;
                        let _ = events.send(link_event("relay", Some("the server does not do hole punching")));
                    } else {
                        sink.send(Message::text(json!({"t": "punch.start"}).to_string())).await?;
                        punch_deadline = Some(Instant::now() + punch::PUNCH_WINDOW + Duration::from_secs(4));
                    }
                }
            },
            _ = sleep_until(punch_deadline.unwrap_or_else(far)), if punch_deadline.is_some() => {
                punch_deadline = None;
                punch_tasks.drain(..).for_each(|task| task.abort());
                if state.direct.is_none() {
                    ready = true;
                    let _ = events.send(link_event(
                        "relay",
                        Some("hole punching failed: the networks on the way do not allow a direct connection"),
                    ));
                    punch_at = Some(Instant::now() + link::RETRY_DIRECT_AFTER);
                }
            },
            command = commands.recv() => match command {
                None | Some(Command::Stop) => return Ok(Outcome::Stopped),
                Some(Command::RetryDirect) => {
                    if state.direct.is_none() && punch_deadline.is_none() {
                        punch_at = Some(Instant::now());
                        let _ = events.send(link_event("punching", None));
                    }
                },
                Some(Command::Send(message)) => {
                    if state.session.is_none() || !ready {
                        if queued.len() < MAX_QUEUED { queued.push_back(message); }
                        continue;
                    }
                    for out in state.seal(&message) {
                        if let Some(relayed) = out {
                            sink.send(Message::text(relayed.to_string())).await?;
                        }
                    }
                },
            },
        }
    }
}

/// The session with the bridge, and how its frames travel.
struct DeviceLink {
    identity: Identity,
    host_public: [u8; 32],
    handshake: Option<DeviceHandshake>,
    session: Option<Session>,
    relay_parts: Reassembler,
    direct: Option<DirectPath>,
    direct_parts: Reassembler,
    punch_id: Option<String>,
    next_path: u64,
}

impl DeviceLink {
    fn new(identity: Identity, host_public: [u8; 32]) -> Self {
        DeviceLink {
            identity,
            host_public,
            handshake: None,
            session: None,
            relay_parts: Reassembler::default(),
            direct: None,
            direct_parts: Reassembler::default(),
            punch_id: None,
            next_path: 0,
        }
    }

    fn reset(&mut self) {
        self.handshake = None;
        self.session = None;
        self.direct = None;
        self.punch_id = None;
        self.relay_parts = Reassembler::default();
        self.direct_parts = Reassembler::default();
    }

    /// The relay message that starts a handshake.
    fn start_handshake(&mut self) -> Value {
        self.reset();
        let handshake = DeviceHandshake::start(&self.identity, self.host_public);
        let message = json!({"t": "relay", "hs": "init", "e": encode(&handshake.ephemeral_public())});
        self.handshake = Some(handshake);
        message
    }

    fn finish_handshake(&mut self, message: &Value) -> Result<()> {
        let handshake = self.handshake.take().ok_or_else(|| anyhow!("unexpected handshake"))?;
        let ephemeral = decode_key(message["e"].as_str().unwrap_or(""))?;
        let confirm = decode(message["c"].as_str().unwrap_or(""))?;
        self.session = Some(handshake.finish(ephemeral, &confirm)?);
        Ok(())
    }

    fn seal_hello(&mut self, punch_id: &str) -> Option<Vec<u8>> {
        Some(self.session.as_mut()?.seal(Kind::PathHello, punch_id.as_bytes()))
    }

    /// Seals a message: frames go on the direct stream when there is one (`None` in the result),
    /// or come back as relay messages to send.
    fn seal(&mut self, message: &Value) -> Vec<Option<Value>> {
        let Some(session) = self.session.as_mut() else {
            return vec![];
        };
        let frames = session.seal_message(message.to_string().as_bytes());
        frames
            .into_iter()
            .map(|frame| match &self.direct {
                Some(direct) if direct.send(frame.clone()) => None,
                _ => Some(json!({"t": "relay", "d": encode(&frame)})),
            })
            .collect()
    }

    /// Opens a frame; returns the messages it completes.
    fn open(&mut self, path: Path, frame: &[u8]) -> Vec<Value> {
        let Some(session) = self.session.as_mut() else {
            return vec![];
        };
        let Ok((kind, payload)) = session.open(frame) else {
            return vec![];
        };
        let parts = match path {
            Path::Relay => &mut self.relay_parts,
            Path::Direct => &mut self.direct_parts,
        };
        match parts.push(kind, payload) {
            Ok(Some(message)) => serde_json::from_slice(&message).into_iter().collect(),
            _ => vec![],
        }
    }

    /// Takes a punched stream if the bridge answered the claim on it.
    fn accept_candidate(&mut self, candidate: Candidate, inbound: mpsc::UnboundedSender<(u64, Option<Vec<u8>>)>) -> bool {
        if self.direct.is_some() {
            return false;
        }
        let (Some(session), Some(punch_id)) = (self.session.as_mut(), self.punch_id.as_ref()) else {
            return false;
        };
        match session.open(&candidate.frame) {
            Ok((Kind::PathOk, payload)) if payload == punch_id.as_bytes() => {
                self.next_path += 1;
                self.direct_parts = Reassembler::default();
                self.direct = Some(DirectPath::spawn(self.next_path, candidate.stream, inbound));
                true
            },
            _ => false,
        }
    }
}
