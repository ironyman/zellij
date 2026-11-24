//! The running bridge's control channel: `status`, `start` and `stop` ask the bridge itself,
//! rather than read files that a hung bridge would leave as they were.
//!
//! The bridge listens on loopback, on a port it picks, and writes the port and a random token to
//! `rpc.json` in its folder (in the user's profile, which other users cannot read). A request is
//! one line of JSON, `{"token": ..., "command": "status" | "stop"}`, and so is the answer.
//!
//! Its main loop answers, so an answer also says that the loop is not stuck. For `status`, while it
//! is connected, it first pings the server over its WebSocket and answers once the pong comes back
//! (with the round trip), so "connected" means the server answered just now - not merely that
//! no error came yet, which a connection that a NAT dropped silently would not give.

use std::io::{BufRead, BufReader as StdBufReader, Write};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::config::Files;

pub const RPC_FILE: &str = "rpc.json";
/// How long the bridge waits for the server's pong, for `status`.
pub const PING_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a client waits for an answer: a ping, and some.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(6);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_REQUEST: usize = 4096;

/// A request for the bridge's loop, which answers on `reply`.
pub struct Request {
    pub command: String,
    pub reply: oneshot::Sender<Value>,
}

/// Listens for requests (until the returned receiver is dropped); writes `rpc.json`.
pub async fn listen(files: &Files) -> Result<mpsc::Receiver<Request>> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let mut token = [0u8; 24];
    OsRng.fill_bytes(&mut token);
    let token: String = token.iter().map(|b| format!("{:02x}", b)).collect();
    let info = json!({"port": port, "token": token, "pid": std::process::id()});
    std::fs::write(files.path(RPC_FILE), info.to_string()).context("could not write rpc.json")?;
    let (requests, received) = mpsc::channel(16);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                continue;
            };
            let requests: mpsc::Sender<Request> = requests.clone();
            if requests.is_closed() {
                return;
            }
            let token = token.clone();
            tokio::spawn(async move {
                let _ = serve_one(stream, &token, requests).await;
            });
        }
    });
    Ok(received)
}

async fn serve_one(
    stream: tokio::net::TcpStream,
    token: &str,
    requests: mpsc::Sender<Request>,
) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(MAX_REQUEST as u64));
    tokio::time::timeout(CONNECT_TIMEOUT * 2, reader.read_line(&mut line)).await??;
    let request: Value = serde_json::from_str(&line)?;
    let given = request["token"].as_str().unwrap_or("");
    let answer = if !bool::from(given.as_bytes().ct_eq(token.as_bytes())) {
        json!({"error": "wrong token"})
    } else {
        let command = request["command"].as_str().unwrap_or("").to_owned();
        let (reply, answer) = oneshot::channel();
        requests
            .send(Request { command, reply })
            .await
            .map_err(|_| anyhow!("the bridge is stopping"))?;
        // (the loop gives up a ping after PING_TIMEOUT, and answers then)
        match tokio::time::timeout(ANSWER_TIMEOUT, answer).await {
            Ok(Ok(answer)) => answer,
            _ => return Ok(()),
        }
    };
    write.write_all(format!("{}\n", answer).as_bytes()).await?;
    Ok(())
}

/// Asks the running bridge (blocking). An error means it did not answer.
pub fn ask(files: &Files, command: &str) -> Result<Value> {
    let text = std::fs::read_to_string(files.path(RPC_FILE)).context("no rpc.json")?;
    let info: Value = serde_json::from_str(&text)?;
    let port = info["port"]
        .as_u64()
        .ok_or_else(|| anyhow!("no port in rpc.json"))? as u16;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
        .with_context(|| format!("nothing listens on {}", address))?;
    stream.set_read_timeout(Some(ANSWER_TIMEOUT + Duration::from_secs(1)))?;
    let request = json!({"token": info["token"], "command": command});
    stream.write_all(format!("{}\n", request).as_bytes())?;
    let mut line = String::new();
    StdBufReader::new(stream)
        .read_line(&mut line)
        .map_err(|e| anyhow!("no answer in {} s ({})", ANSWER_TIMEOUT.as_secs(), e))?;
    if line.trim().is_empty() {
        bail!("no answer in {} s", ANSWER_TIMEOUT.as_secs());
    }
    let answer: Value = serde_json::from_str(&line)?;
    if let Some(error) = answer["error"].as_str() {
        bail!("{}", error);
    }
    Ok(answer)
}

/// The pid in `rpc.json`, if there is one (for a bridge that does not answer).
pub fn pid(files: &Files) -> Option<u64> {
    let text = std::fs::read_to_string(files.path(RPC_FILE)).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["pid"].as_u64()
}

/// Removes `rpc.json`, when the bridge stops.
pub fn remove(files: &Files) {
    let _ = std::fs::remove_file(files.path(RPC_FILE));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn the_loop_answers_with_the_token_only() {
        let dir = std::env::temp_dir().join(format!("zellij-remote-rpc-{}", std::process::id()));
        let files = Files {
            cache_dir: dir.clone(),
        };
        std::fs::create_dir_all(files.dir()).unwrap();
        let mut requests = listen(&files).await.unwrap();
        tokio::spawn(async move {
            while let Some(request) = requests.recv().await {
                let _ = request.reply.send(json!({"command": request.command}));
            }
        });
        let asked = {
            let files = files.clone();
            tokio::task::spawn_blocking(move || ask(&files, "status"))
                .await
                .unwrap()
        };
        assert_eq!(asked.unwrap()["command"], "status");
        // a wrong token gets nothing
        let text = std::fs::read_to_string(files.path(RPC_FILE)).unwrap();
        let mut info: Value = serde_json::from_str(&text).unwrap();
        info["token"] = json!("nope");
        std::fs::write(files.path(RPC_FILE), info.to_string()).unwrap();
        let wrong = tokio::task::spawn_blocking(move || ask(&files, "status"))
            .await
            .unwrap();
        assert!(wrong.unwrap_err().to_string().contains("wrong token"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
