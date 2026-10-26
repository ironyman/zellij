//! What the bridge and the devices share about carrying a session: the direct (hole punched)
//! stream once it is claimed, and how it is claimed. Frames are the same on both paths (see
//! `crypto`); only how they travel differs - length prefixed on the stream, base64 in the server's
//! `relay` messages otherwise.

use std::time::Duration;

use anyhow::{bail, Result};
use serde::Serialize;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::wire::{read_frame, write_frame};

/// How long the other side has to answer on a stream it is being claimed on.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(3);
/// While relayed, how often a direct connection is tried again.
pub const RETRY_DIRECT_AFTER: Duration = Duration::from_secs(120);
/// After a direct connection was lost, how soon it is tried again.
pub const RETRY_LOST_AFTER: Duration = Duration::from_secs(5);

/// How a session's frames travel, as the apps show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    /// Peer to peer, over the hole punched TCP stream.
    Direct,
    /// Through the server (still end-to-end encrypted).
    Relay,
}

/// A claimed direct stream: frames to it go through `send`, frames from it arrive (with this
/// path's id) on the channel given to `spawn`, and `None` tells it closed.
pub struct DirectPath {
    pub id: u64,
    send: mpsc::UnboundedSender<Vec<u8>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl DirectPath {
    pub fn spawn(id: u64, stream: TcpStream, inbound: mpsc::UnboundedSender<(u64, Option<Vec<u8>>)>) -> Self {
        let _ = stream.set_nodelay(true);
        let (read_half, mut write_half) = stream.into_split();
        let (send, mut outgoing) = mpsc::unbounded_channel::<Vec<u8>>();
        let reader = tokio::spawn(async move {
            let mut reader = BufReader::new(read_half);
            while let Ok(frame) = read_frame(&mut reader).await {
                if inbound.send((id, Some(frame))).is_err() {
                    return;
                }
            }
            let _ = inbound.send((id, None));
        });
        let writer = tokio::spawn(async move {
            while let Some(frame) = outgoing.recv().await {
                if write_frame(&mut write_half, &frame).await.is_err() {
                    break;
                }
            }
            let _ = write_half.shutdown().await;
        });
        DirectPath {
            id,
            send,
            reader,
            writer,
        }
    }

    /// Queues a frame; false when the stream is gone.
    pub fn send(&self, frame: Vec<u8>) -> bool {
        self.send.send(frame).is_ok()
    }
}

impl Drop for DirectPath {
    fn drop(&mut self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// A punched stream and the first frame the other side sent on it, for the session's owner to
/// check (a `PathHello` on the bridge, a `PathOk` on the device).
pub struct Candidate {
    pub stream: TcpStream,
    pub frame: Vec<u8>,
}

/// The device's claim: sends the (sealed) hello on each stream that gets through, and passes on
/// those that answer.
pub fn claim_as_device(
    mut streams: mpsc::Receiver<TcpStream>,
    hello: Vec<u8>,
    candidates: mpsc::UnboundedSender<Candidate>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(mut stream) = streams.recv().await {
            let hello = hello.clone();
            let candidates = candidates.clone();
            tokio::spawn(async move {
                if let Ok(frame) = exchange(&mut stream, Some(&hello)).await {
                    let _ = candidates.send(Candidate { stream, frame });
                }
            });
        }
    })
}

/// The bridge's side of a claim: passes on the streams that start with a frame.
pub fn claim_as_host(
    mut streams: mpsc::Receiver<TcpStream>,
    candidates: mpsc::UnboundedSender<Candidate>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(mut stream) = streams.recv().await {
            let candidates = candidates.clone();
            tokio::spawn(async move {
                if let Ok(frame) = exchange(&mut stream, None).await {
                    let _ = candidates.send(Candidate { stream, frame });
                }
            });
        }
    })
}

async fn exchange(stream: &mut TcpStream, send: Option<&[u8]>) -> Result<Vec<u8>> {
    if let Some(frame) = send {
        write_frame(stream, frame).await?;
    }
    match timeout(CLAIM_TIMEOUT, read_frame(stream)).await {
        Ok(frame) => frame,
        Err(_) => bail!("no answer on the stream"),
    }
}

/// Writes the bridge's answer on a stream it accepted the claim of.
pub async fn answer_claim(stream: &mut TcpStream, frame: &[u8]) -> Result<()> {
    write_frame(stream, frame).await
}
