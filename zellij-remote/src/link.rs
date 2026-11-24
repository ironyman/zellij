//! What the bridge and the devices share about carrying a session: the direct (hole punched)
//! stream once it is claimed, and how it is claimed. Frames are the same on both paths (see
//! `crypto`); only how they travel differs - length prefixed on the stream, base64 in the server's
//! `relay` messages otherwise.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use serde::Serialize;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{interval, timeout, MissedTickBehavior};

use crate::wire::{read_frame, write_frame};

/// How long the other side has to answer on a stream it is being claimed on.
pub const CLAIM_TIMEOUT: Duration = Duration::from_secs(3);
/// While relayed, how often a direct connection is tried again.
pub const RETRY_DIRECT_AFTER: Duration = Duration::from_secs(120);
/// After a direct connection was lost, how soon it is tried again.
pub const RETRY_LOST_AFTER: Duration = Duration::from_secs(5);

/// How often each side sends a heartbeat on a direct stream: an empty frame, which carries
/// nothing (a side from before heartbeats takes it for a frame that does not open, and drops it).
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
/// A direct stream that heard nothing for this long is taken to be gone: a mobile network can
/// drop a stream without either side hearing of it, which would otherwise leave one side sending
/// into it forever. Only once the other side is known to send heartbeats (it sent one), so that a
/// quiet stream to a side from before them is kept. Writes that get stuck this long (nothing
/// acknowledges them) end the stream too.
pub const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(35);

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
/// path's id) on the channel given to `spawn`, and `None` tells it closed - when the other side
/// closed it, a write failed, or the heartbeats stopped (see [`HEARTBEAT_TIMEOUT`]).
pub struct DirectPath {
    pub id: u64,
    /// When it was claimed.
    pub opened: Instant,
    send: mpsc::UnboundedSender<Vec<u8>>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl DirectPath {
    pub fn spawn(
        id: u64,
        stream: TcpStream,
        inbound: mpsc::UnboundedSender<(u64, Option<Vec<u8>>)>,
    ) -> Self {
        let _ = stream.set_nodelay(true);
        let (read_half, mut write_half) = stream.into_split();
        let (send, mut outgoing) = mpsc::unbounded_channel::<Vec<u8>>();
        let closed = inbound.clone();
        let reader = tokio::spawn(async move {
            let mut reader = BufReader::new(read_half);
            let mut heartbeats = false;
            loop {
                let frame = if heartbeats {
                    match timeout(HEARTBEAT_TIMEOUT, read_frame(&mut reader)).await {
                        Ok(frame) => frame,
                        Err(_) => break,
                    }
                } else {
                    read_frame(&mut reader).await
                };
                let Ok(frame) = frame else { break };
                if frame.is_empty() {
                    heartbeats = true;
                    continue;
                }
                if inbound.send((id, Some(frame))).is_err() {
                    return;
                }
            }
            let _ = inbound.send((id, None));
        });
        let writer = tokio::spawn(async move {
            let mut beat = interval(HEARTBEAT_INTERVAL);
            beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                let frame = tokio::select! {
                    frame = outgoing.recv() => match frame {
                        Some(frame) => frame,
                        None => break,
                    },
                    _ = beat.tick() => vec![],
                };
                match timeout(HEARTBEAT_TIMEOUT, write_frame(&mut write_half, &frame)).await {
                    Ok(Ok(())) => {},
                    _ => {
                        let _ = closed.send((id, None));
                        return;
                    },
                }
            }
            let _ = write_half.shutdown().await;
        });
        DirectPath {
            id,
            opened: Instant::now(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (connected, accepted) = tokio::join!(TcpStream::connect(address), listener.accept());
        (connected.unwrap(), accepted.unwrap().0)
    }

    #[tokio::test(start_paused = true)]
    async fn heartbeats_are_not_frames_and_keep_a_quiet_stream() {
        let (a, b) = pair().await;
        let (a_in, mut a_rx) = mpsc::unbounded_channel();
        let (b_in, mut b_rx) = mpsc::unbounded_channel();
        let a = DirectPath::spawn(1, a, a_in);
        let _b = DirectPath::spawn(2, b, b_in);
        // quiet for longer than the timeout: the heartbeats keep it
        tokio::time::sleep(HEARTBEAT_TIMEOUT * 3).await;
        assert!(a.send(b"hi".to_vec()));
        assert_eq!(b_rx.recv().await, Some((2, Some(b"hi".to_vec()))));
        assert!(a_rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_whose_heartbeats_stop_is_gone() {
        let (a, mut silent) = pair().await;
        let (a_in, mut a_rx) = mpsc::unbounded_channel();
        let _a = DirectPath::spawn(1, a, a_in);
        // the other side sends heartbeats, then nothing (as if the network dropped it)
        write_frame(&mut silent, &[]).await.unwrap();
        let gone = timeout(HEARTBEAT_TIMEOUT * 2, a_rx.recv()).await;
        assert_eq!(gone.unwrap(), Some((1, None)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_side_from_before_heartbeats_is_kept() {
        let (a, _old) = pair().await;
        let (a_in, mut a_rx) = mpsc::unbounded_channel();
        let _a = DirectPath::spawn(1, a, a_in);
        // (it never sends a heartbeat: nothing tells whether it is there)
        assert!(timeout(HEARTBEAT_TIMEOUT * 3, a_rx.recv()).await.is_err());
    }
}
