//! Port forwarding through a session: a TCP connection on one side is carried, end-to-end
//! encrypted, to a TCP connection on the other. A device listens on its own loopback (eg.
//! `127.0.0.1:3000`), and for each connection to it the bridge connects to a port on its
//! computer (eg. `localhost:3000`, a web server being worked on), so that the phone's browser can
//! open it.
//!
//! Each connection is a tunnel with an id the device picks, and these messages, in the session
//! like any other (see remote/docs/PROTOCOL.md):
//!
//! - `{t: "fwd.open", id, host, port}` (device -> bridge), answered with `{t: "fwd.opened", id}`
//!   once connected, or `{t: "fwd.close", id, error}`;
//! - `{t: "fwd.data", id, s, d}`: the bytes `d` (base64), the `s`th piece in this direction;
//! - `{t: "fwd.ack", id, n}`: `n` more bytes were written out, so as many more may be sent;
//! - `{t: "fwd.end", id, s}`: nothing more comes after the `s` pieces sent (a half close);
//! - `{t: "fwd.close", id, error?}`: the tunnel is gone (either side, at any time).
//!
//! A side never has more than [`WINDOW`] bytes on the way that the other has not written out, so
//! that a fast download does not pile up in memory. Pieces carry their number because a session
//! can move from the relay to the direct path while some are still on the way: they are put
//! back in order.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Semaphore};
use tokio::task::JoinHandle;

use crate::wire::{decode, encode};

/// How many bytes may be on the way, in each direction of a tunnel.
pub const WINDOW: usize = 256 * 1024;
/// The biggest piece (well under a frame, once in base64 and JSON).
pub const CHUNK: usize = 16 * 1024;
/// How many pieces may arrive ahead of one still missing.
const MAX_OUT_OF_ORDER: usize = WINDOW / CHUNK * 2;
/// How long the bridge tries to connect to the target.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the device waits for `fwd.opened` (a bridge from before port forwarding never says it).
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(CONNECT_TIMEOUT.as_secs() + 5);
/// What the device says when the bridge did not answer in time.
pub const NO_ANSWER: &str = "the bridge did not answer: it may be from before port forwarding (update Zellij and restart the bridge)";

/// A port a device forwards: connections to `local_port` on its loopback go to `host:port` as
/// the bridge's computer sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub local_port: u16,
    #[serde(default = "localhost")]
    pub host: String,
    pub port: u16,
}

fn localhost() -> String {
    "localhost".to_owned()
}

/// Whether `host` is the computer itself (which is all a bridge forwards to by default).
pub fn is_loopback(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().map_or(false, |ip| ip.is_loopback())
}

/// Where a tunnel's messages go (into the session); false once that is gone.
pub type Out = Arc<dyn Fn(Value) -> bool + Send + Sync>;

enum Input {
    Data(u64, Vec<u8>),
    End(u64),
}

struct Tunnel {
    /// (the device's forwarded port, to count connections by)
    tag: u16,
    input: mpsc::UnboundedSender<Input>,
    credit: Arc<Semaphore>,
    task: JoinHandle<()>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The tunnels of one session.
#[derive(Default)]
pub struct Tunnels {
    tunnels: HashMap<u64, Tunnel>,
}

impl Tunnels {
    pub fn len(&self) -> usize {
        self.tunnels.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tunnels.is_empty()
    }

    pub fn contains(&self, id: u64) -> bool {
        self.tunnels.contains_key(&id)
    }

    /// The tag a tunnel was started with.
    pub fn tag(&self, id: u64) -> Option<u16> {
        self.tunnels.get(&id).map(|t| t.tag)
    }

    /// How many are open per tag.
    pub fn count(&self, tag: u16) -> usize {
        self.tunnels
            .values()
            .filter(|t| t.tag == tag && !t.task.is_finished())
            .count()
    }

    /// Forgets the tunnels that ended; whether there were any.
    pub fn reap(&mut self) -> bool {
        let before = self.tunnels.len();
        self.tunnels.retain(|_, tunnel| !tunnel.task.is_finished());
        before != self.tunnels.len()
    }

    pub fn close_all(&mut self) {
        self.tunnels.clear();
    }

    /// Starts a tunnel over the stream `connect` gives. The device starts its tunnels without
    /// credit (it sends nothing until the bridge said `fwd.opened`, see [`Tunnels::handle`]); the
    /// bridge, which says `fwd.opened` once connected (`announce`), with a full window.
    pub fn start<F>(
        &mut self,
        id: u64,
        tag: u16,
        connect: F,
        out: Out,
        credit: usize,
        announce: bool,
    ) where
        F: Future<Output = io::Result<TcpStream>> + Send + 'static,
    {
        self.reap();
        let (input, inputs) = mpsc::unbounded_channel();
        let credit = Arc::new(Semaphore::new(credit));
        let task = tokio::spawn(run(id, connect, out, inputs, credit.clone(), announce));
        self.tunnels.insert(
            id,
            Tunnel {
                tag,
                input,
                credit,
                task,
            },
        );
    }

    /// Takes a `fwd.*` message (other than `fwd.open`) for one of these tunnels. Returns false
    /// for a message that is not one.
    pub fn handle(&mut self, message: &Value) -> bool {
        let kind = message["t"].as_str().unwrap_or("");
        if !kind.starts_with("fwd.") || kind == "fwd.open" {
            return false;
        }
        let Some(id) = message["id"].as_u64() else {
            return true;
        };
        let Some(tunnel) = self.tunnels.get(&id) else {
            return true;
        };
        match kind {
            "fwd.data" => {
                let (Some(piece), Ok(bytes)) = (
                    message["s"].as_u64(),
                    decode(message["d"].as_str().unwrap_or("")),
                ) else {
                    self.tunnels.remove(&id);
                    return true;
                };
                let _ = tunnel.input.send(Input::Data(piece, bytes));
            },
            "fwd.end" => {
                let _ = tunnel
                    .input
                    .send(Input::End(message["s"].as_u64().unwrap_or(0)));
            },
            "fwd.ack" => {
                let n = message["n"].as_u64().unwrap_or(0) as usize;
                // (never more than a window, whatever the other side says)
                let room = WINDOW.saturating_sub(tunnel.credit.available_permits());
                tunnel.credit.add_permits(n.min(room));
            },
            "fwd.opened" => {
                let room = WINDOW.saturating_sub(tunnel.credit.available_permits());
                tunnel.credit.add_permits(room);
            },
            "fwd.close" => {
                self.tunnels.remove(&id);
            },
            _ => {},
        }
        true
    }
}

async fn run<F>(
    id: u64,
    connect: F,
    out: Out,
    mut inputs: mpsc::UnboundedReceiver<Input>,
    credit: Arc<Semaphore>,
    announce: bool,
) where
    F: Future<Output = io::Result<TcpStream>> + Send + 'static,
{
    let stream = match connect.await {
        Ok(stream) => stream,
        Err(e) => {
            out(json!({"t": "fwd.close", "id": id, "error": e.to_string()}));
            return;
        },
    };
    let _ = stream.set_nodelay(true);
    if announce && !out(json!({"t": "fwd.opened", "id": id})) {
        return;
    }
    // the device: nothing is sent before the bridge said it connected (its credit), and a bridge
    // that never says so is given up on
    if !announce {
        match tokio::time::timeout(OPEN_TIMEOUT, credit.acquire_many(1)).await {
            Ok(Ok(permit)) => drop(permit),
            _ => {
                out(json!({"t": "fwd.close", "id": id, "error": NO_ANSWER}));
                return;
            },
        }
    }
    let (mut reader, mut writer) = stream.into_split();
    let gone = || io::Error::new(io::ErrorKind::BrokenPipe, "the session is gone");

    let reading = async {
        let mut piece: u64 = 0;
        let mut buffer = vec![0u8; CHUNK];
        loop {
            // (room for a whole piece first: what is not used of it is given back)
            let permit = credit
                .acquire_many(CHUNK as u32)
                .await
                .map_err(|_| gone())?;
            permit.forget();
            let n = reader.read(&mut buffer).await?;
            credit.add_permits(CHUNK - n);
            if n == 0 {
                if !out(json!({"t": "fwd.end", "id": id, "s": piece})) {
                    return Err(gone());
                }
                return Ok(());
            }
            if !out(json!({"t": "fwd.data", "id": id, "s": piece, "d": encode(&buffer[..n])})) {
                return Err(gone());
            }
            piece += 1;
        }
    };

    let writing = async {
        let mut next: u64 = 0;
        let mut ahead: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        let mut end: Option<u64> = None;
        while let Some(input) = inputs.recv().await {
            match input {
                Input::Data(piece, bytes) if piece >= next => {
                    ahead.insert(piece, bytes);
                },
                Input::Data(..) => {},
                Input::End(pieces) => end = Some(pieces),
            }
            while let Some(bytes) = ahead.remove(&next) {
                writer.write_all(&bytes).await?;
                next += 1;
                if !out(json!({"t": "fwd.ack", "id": id, "n": bytes.len()})) {
                    return Err(gone());
                }
            }
            if end == Some(next) {
                writer.shutdown().await?;
                return Ok(());
            }
            if ahead.len() > MAX_OUT_OF_ORDER {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "pieces went missing",
                ));
            }
        }
        Err(gone())
    };

    if let Err(e) = tokio::try_join!(reading, writing) {
        out(json!({"t": "fwd.close", "id": id, "error": e.to_string()}));
    }
}

/// The bridge's side of `fwd.open`: connects to `host:port` (which the caller checked it may).
pub fn connect_to(
    host: String,
    port: u16,
) -> impl Future<Output = io::Result<TcpStream>> + Send + 'static {
    async move {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port))).await
        {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(e)) => Err(io::Error::new(
                e.kind(),
                format!("could not connect to {}:{}: {}", host, port, e),
            )),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{}:{} did not answer", host, port),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[test]
    fn loopback_hosts() {
        assert!(is_loopback("localhost"));
        assert!(is_loopback("LOCALHOST"));
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("127.1.2.3"));
        assert!(is_loopback("::1"));
        assert!(is_loopback("[::1]"));
        assert!(!is_loopback("10.0.0.2"));
        assert!(!is_loopback("example.com"));
        assert!(!is_loopback("localhost.example.com"));
    }

    /// Carries messages between two sides' tunnels, shuffling some pieces as a path change would.
    fn pipe(tunnels: Arc<std::sync::Mutex<Tunnels>>) -> (Out, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let task = tokio::spawn(async move {
            let mut held: Option<Value> = None;
            while let Some(message) = rx.recv().await {
                // every 5th data piece overtakes the one after it
                if message["t"] == "fwd.data"
                    && message["s"].as_u64().unwrap() % 5 == 0
                    && held.is_none()
                {
                    held = Some(message);
                    continue;
                }
                tunnels.lock().unwrap().handle(&message);
                if let Some(held) = held.take() {
                    tunnels.lock().unwrap().handle(&held);
                }
            }
        });
        (Arc::new(move |value| tx.send(value).is_ok()), task)
    }

    #[tokio::test]
    async fn a_tunnel_carries_bytes_both_ways_in_order() {
        // the target: echoes everything back, then closes
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            let mut all = vec![];
            socket.read_to_end(&mut all).await.unwrap();
            socket.write_all(&all).await.unwrap();
            socket.shutdown().await.unwrap();
        });
        // the device's listener
        let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local_port = local.local_addr().unwrap().port();

        let device = Arc::new(std::sync::Mutex::new(Tunnels::default()));
        let bridge = Arc::new(std::sync::Mutex::new(Tunnels::default()));
        let (to_bridge, _a) = pipe(bridge.clone());
        let (to_device, _b) = pipe(device.clone());

        let client = tokio::spawn(async move {
            let mut socket = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
            let sent: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
            let (mut r, mut w) = socket.split();
            let write = async {
                w.write_all(&sent).await.unwrap();
                w.shutdown().await.unwrap();
            };
            let mut got = vec![];
            let read = r.read_to_end(&mut got);
            let (_, n) = tokio::join!(write, read);
            n.unwrap();
            assert_eq!(got.len(), sent.len());
            assert!(got == sent);
        });

        let (accepted, _) = local.accept().await.unwrap();
        device.lock().unwrap().start(
            1,
            local_port,
            async move { Ok(accepted) },
            to_bridge.clone(),
            0,
            false,
        );
        // what the bridge does with the device's fwd.open
        bridge.lock().unwrap().start(
            1,
            0,
            connect_to("localhost".into(), target_port),
            to_device,
            WINDOW,
            true,
        );
        tokio::time::timeout(Duration::from_secs(20), client)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_refused_connection_closes_the_tunnel() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = unused.local_addr().unwrap().port();
        drop(unused);
        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let mut tunnels = Tunnels::default();
        tunnels.start(
            7,
            0,
            connect_to("127.0.0.1".into(), port),
            Arc::new(move |v| tx.send(v).is_ok()),
            WINDOW,
            true,
        );
        let message = rx.recv().await.unwrap();
        assert_eq!(message["t"], "fwd.close");
        assert_eq!(message["id"], 7);
        assert!(message["error"]
            .as_str()
            .unwrap()
            .contains("could not connect"));
    }
}
