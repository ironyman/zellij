//! What goes over the wires: base64 for frames inside the server's JSON messages, length prefixed
//! frames on direct streams and on the rendezvous port, and TLS for the server (its API and
//! WebSocket), trusting only Zellij Remote's own root CA.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{bail, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The biggest frame a stream takes (an encrypted fragment, or a rendezvous message).
const MAX_FRAME: usize = 64 * 1024;

pub fn encode(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub fn decode(text: &str) -> Result<Vec<u8>> {
    Ok(STANDARD.decode(text.trim())?)
}

pub fn decode_key(text: &str) -> Result<[u8; 32]> {
    let bytes = decode(text)?;
    match <[u8; 32]>::try_from(bytes.as_slice()) {
        Ok(key) => Ok(key),
        Err(_) => bail!("a key is 32 bytes"),
    }
}

pub async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, frame: &[u8]) -> Result<()> {
    if frame.len() > MAX_FRAME {
        bail!("frame too big");
    }
    writer
        .write_all(&(frame.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(frame).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncReadExt + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length).await?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_FRAME {
        bail!("frame too big");
    }
    let mut frame = vec![0u8; length];
    reader.read_exact(&mut frame).await?;
    Ok(frame)
}

/// Zellij Remote's root CA (DER), pinned at build time (see build.rs): the only one the clients
/// trust for the server's TLS.
pub const ROOT_CA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/root_ca.der"));

fn root_store() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(rustls::pki_types::CertificateDer::from(ROOT_CA))
        .expect("the pinned root CA is a valid certificate");
    roots
}

/// TLS for `wss://` (ring, so that it builds the same for Android), trusting only the root CA.
pub fn tls_connector() -> tokio_tungstenite::Connector {
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default versions")
    .with_root_certificates(root_store())
    .with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(config))
}

/// The HTTP client for the server's API (`https://`, trusting only the root CA; `http://` for
/// a server on a local network).
pub fn http() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::Specific(Arc::new(vec![
                ureq::tls::Certificate::from_der(ROOT_CA).to_owned(),
            ])))
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(90)))
            .build()
            .new_agent()
    })
}

/// The WebSocket URL of a server (`https://host` -> `wss://host/v1/ws`).
pub fn ws_url(server: &str, token: &str, query: &[(&str, &str)]) -> Result<url::Url> {
    let mut url = url::Url::parse(server)?;
    let scheme = if matches!(url.scheme(), "https" | "wss") {
        "wss"
    } else {
        "ws"
    };
    url.set_scheme(scheme)
        .map_err(|_| anyhow::anyhow!("invalid server URL"))?;
    url.set_path("/v1/ws");
    {
        let mut pairs = url.query_pairs_mut();
        pairs.clear().append_pair("token", token);
        for (key, value) in query {
            pairs.append_pair(key, value);
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(1024);
        write_frame(&mut a, b"hello").await.unwrap();
        write_frame(&mut a, b"").await.unwrap();
        assert_eq!(read_frame(&mut b).await.unwrap(), b"hello");
        assert_eq!(read_frame(&mut b).await.unwrap(), b"");
        assert!(write_frame(&mut a, &vec![0u8; MAX_FRAME + 1])
            .await
            .is_err());
    }

    #[test]
    fn urls_and_keys() {
        assert_eq!(
            ws_url("https://example.com/", "d.a.b", &[("purpose", "pair")])
                .unwrap()
                .as_str(),
            "wss://example.com/v1/ws?token=d.a.b&purpose=pair"
        );
        assert_eq!(decode_key(&encode(&[7u8; 32])).unwrap(), [7u8; 32]);
        assert!(decode_key(&encode(&[7u8; 31])).is_err());
    }
}
