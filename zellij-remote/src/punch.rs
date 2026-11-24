//! TCP hole punching, the way RustDesk does it with its rendezvous server (hbbs):
//!
//! 1. The device connects to the server's rendezvous port from a port it can reuse (`SO_REUSEADDR`,
//!    and `SO_REUSEPORT` on Unix), and sends its ticket. The server sees the address its NAT maps
//!    that port to, and tells the bridge (over its WebSocket).
//! 2. The bridge does the same with its own ticket, but first sends one connection attempt from that
//!    port to the device's address: the SYN opens a mapping in the bridge's NAT that lets the
//!    device's SYNs in (it is usually refused or dropped by the device's NAT, which is fine). The
//!    server then tells each side the other's address.
//! 3. Both sides listen on the port they used, and keep connecting from it to the other's
//!    addresses (the one the server saw, and the one on its own network, for when both are behind
//!    the same NAT) until one connection gets through: either an outgoing one meets the other's
//!    open mapping, or both SYNs cross (TCP simultaneous open).
//!
//! What comes out are plain TCP streams, possibly more than one, and not authenticated: the caller
//! claims one with the session keys (see `crypto::Kind::PathHello`).

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout, Instant};

use crate::wire::{read_frame, write_frame};

/// How long the punch keeps trying (both sides), once the addresses are known.
pub const PUNCH_WINDOW: Duration = Duration::from_secs(8);
/// How long the bridge's first, mapping opening, attempt is given (as RustDesk's 30 ms).
const OPENING_ATTEMPT: Duration = Duration::from_millis(30);
const RENDEZVOUS_TIMEOUT: Duration = Duration::from_secs(10);

/// The other side's addresses, as the server tells them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerAddresses {
    /// As the server saw it (after the other side's NAT).
    pub public: SocketAddr,
    /// As the other side sees it on its own network.
    pub local: Option<SocketAddr>,
}

impl PeerAddresses {
    fn candidates(&self) -> Vec<SocketAddr> {
        let mut candidates = vec![self.public];
        if let Some(local) = self.local {
            if local != self.public && !local.ip().is_unspecified() && local.port() != 0 {
                candidates.push(local);
            }
        }
        candidates
    }
}

/// A socket bound so that other sockets can bind the same address (to listen, and to connect to
/// other peers, from the port the NAT mapped).
fn reusable_socket(local: SocketAddr) -> io::Result<TcpSocket> {
    let socket = if local.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    #[cfg(unix)]
    socket.set_reuseport(true)?;
    socket.bind(local)?;
    Ok(socket)
}

fn unspecified(peer: SocketAddr) -> SocketAddr {
    let ip = match peer.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    SocketAddr::new(ip, 0)
}

/// Connects to `peer` from `local` (any port when not given).
pub async fn connect_from(
    peer: SocketAddr,
    local: Option<SocketAddr>,
    limit: Duration,
) -> io::Result<TcpStream> {
    let socket = reusable_socket(local.unwrap_or_else(|| unspecified(peer)))?;
    match timeout(limit, socket.connect(peer)).await {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "connect timed out")),
    }
}

/// Listens on the port of `local`, on every interface (so that the other side reaches it on
/// whichever of this machine's addresses it tries).
pub fn listen_on(local: SocketAddr) -> io::Result<TcpListener> {
    reusable_socket(SocketAddr::new(unspecified(local).ip(), local.port()))?.listen(16)
}

/// The address this machine has on its network (the one it would reach the internet from), for
/// when it reached the server over loopback - the other side cannot use a loopback address.
fn lan_ip() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    // (connecting a UDP socket sends nothing: it only picks the route)
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// The local address to tell the other side.
fn reported_local(local: SocketAddr) -> SocketAddr {
    if local.ip().is_loopback() {
        if let Some(ip) = lan_ip() {
            return SocketAddr::new(ip, local.port());
        }
    }
    local
}

#[derive(Deserialize)]
struct RendezvousReply {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    peer: Option<PeerAddresses>,
}

/// Connects to the rendezvous port from a reusable port, and hands in a ticket. Returns the
/// stream (for the server's answer) and the local address it was made from.
async fn rendezvous(server_host: &str, port: u16, ticket: &str) -> Result<(TcpStream, SocketAddr)> {
    let server = tokio::net::lookup_host((server_host, port))
        .await?
        .next()
        .ok_or_else(|| anyhow!("{} has no address", server_host))?;
    let mut stream = connect_from(server, None, RENDEZVOUS_TIMEOUT)
        .await
        .with_context(|| format!("failed to reach the rendezvous port {}", server))?;
    let local = stream.local_addr()?;
    let hello = json!({"ticket": ticket, "local": reported_local(local).to_string()});
    write_frame(&mut stream, hello.to_string().as_bytes()).await?;
    Ok((stream, local))
}

async fn read_reply(stream: &mut TcpStream) -> Result<RendezvousReply> {
    let frame = timeout(RENDEZVOUS_TIMEOUT, read_frame(stream))
        .await
        .map_err(|_| anyhow!("the rendezvous server did not answer"))??;
    let reply: RendezvousReply = serde_json::from_slice(&frame)?;
    if let Some(error) = reply.error {
        bail!("rendezvous: {}", error);
    }
    Ok(reply)
}

/// The device's side (the one that asked for the punch). Returns the bridge's addresses and the
/// streams that get through, as they do, until `PUNCH_WINDOW` is over.
pub async fn punch_as_device(
    server_host: &str,
    port: u16,
    ticket: &str,
) -> Result<(PeerAddresses, mpsc::Receiver<TcpStream>)> {
    let (mut stream, local) = rendezvous(server_host, port, ticket).await?;
    let reply = read_reply(&mut stream).await?;
    let peer = reply
        .peer
        .ok_or_else(|| anyhow!("rendezvous: no address"))?;
    // (the rendezvous connection is kept until the punch is over, so that its mapping stays)
    let streams = punch(local, peer.clone(), Some(stream));
    Ok((peer, streams))
}

/// The bridge's side, once the server told it the device's addresses (and gave it a ticket).
pub async fn punch_as_host(
    server_host: &str,
    port: u16,
    ticket: &str,
    peer: PeerAddresses,
) -> Result<mpsc::Receiver<TcpStream>> {
    let server = tokio::net::lookup_host((server_host, port))
        .await?
        .next()
        .ok_or_else(|| anyhow!("{} has no address", server_host))?;
    let mut stream = connect_from(server, None, RENDEZVOUS_TIMEOUT)
        .await
        .with_context(|| format!("failed to reach the rendezvous port {}", server))?;
    let local = stream.local_addr()?;
    // the key step: a SYN from this port to the device, so that this side's NAT lets the
    // device's SYNs in - before the server tells the device where to send them
    let _ = connect_from(peer.public, Some(local), OPENING_ATTEMPT).await;
    let hello = json!({"ticket": ticket, "local": reported_local(local).to_string()});
    write_frame(&mut stream, hello.to_string().as_bytes()).await?;
    read_reply(&mut stream).await?;
    // (the listener takes the address over)
    drop(stream);
    Ok(punch(local, peer, None))
}

/// Listens on `local` and connects from it to the peer's addresses, until a stream gets through
/// or the window is over. `keep` is held as long as the punch lasts.
fn punch(
    local: SocketAddr,
    peer: PeerAddresses,
    keep: Option<TcpStream>,
) -> mpsc::Receiver<TcpStream> {
    let (found, streams) = mpsc::channel(4);
    let until = Instant::now() + PUNCH_WINDOW;
    // accepting: the other side's SYN through the mapping our attempts opened
    if let Ok(listener) = listen_on(local) {
        let found = found.clone();
        tokio::spawn(async move {
            let _keep = keep;
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                match timeout(left, listener.accept()).await {
                    Ok(Ok((stream, _))) => {
                        if found.send(stream).await.is_err() {
                            return;
                        }
                    },
                    Ok(Err(_)) => sleep(Duration::from_millis(100)).await,
                    Err(_) => return,
                }
            }
        });
    }
    // connecting: until one gets through (or crosses the other side's)
    for candidate in peer.candidates() {
        let found = found.clone();
        tokio::spawn(async move {
            loop {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() || found.is_closed() {
                    return;
                }
                match connect_from(candidate, Some(local), left.min(Duration::from_secs(1))).await {
                    Ok(stream) => {
                        let _ = found.send(stream).await;
                        return;
                    },
                    // refused (no mapping yet) or timed out: again, a little later
                    Err(_) => sleep(Duration::from_millis(150)).await,
                }
            }
        });
    }
    streams
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sockets_share_a_port() {
        // a connection, then a listener and more connections on the port it was made from
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let first = connect_from(server_addr, None, Duration::from_secs(2))
            .await
            .unwrap();
        let local = first.local_addr().unwrap();
        let _listener = listen_on(local).unwrap();
        let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = connect_from(
            other.local_addr().unwrap(),
            Some(local),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(second.local_addr().unwrap(), local);
    }

    #[tokio::test]
    async fn two_sides_meet() {
        // both sides punch at each other's (local) address, as after a rendezvous
        let a = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        let b = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap();
        // (the probe listeners above are dropped, freeing the ports)
        let mut from_a = punch(
            a,
            PeerAddresses {
                public: b,
                local: None,
            },
            None,
        );
        let mut from_b = punch(
            b,
            PeerAddresses {
                public: a,
                local: Some(a),
            },
            None,
        );
        let stream = tokio::select! {
            Some(stream) = from_a.recv() => stream,
            Some(stream) = from_b.recv() => stream,
        };
        let ends = (stream.local_addr().unwrap(), stream.peer_addr().unwrap());
        assert!(ends == (a, b) || ends == (b, a));
    }
}
