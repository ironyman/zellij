//! End-to-end encryption between the bridge (host) and a device, whatever carries the bytes: the
//! direct (hole punched) TCP stream, or the server's relay. The server never has the keys.
//!
//! Only NaCl primitives are used, so that the Pebble app can do the same with TweetNaCl in
//! PebbleKit JS: X25519, XSalsa20-Poly1305 (`secretbox`) and SHA-512.
//!
//! - **Identities**: each side has a long-term X25519 key pair. They learn each other's public key
//!   when pairing, authenticated by the pairing secret (see `pairing_proof`), which the user carries
//!   from the bridge to the device and which never goes to the server.
//! - **Sessions**: every connection starts with a fresh handshake (in the spirit of Noise KK): both
//!   sides send an ephemeral key, and the session keys hash the four Diffie-Hellman results
//!   (ephemeral-ephemeral for forward secrecy, the static ones for authentication) with the
//!   transcript. Each direction has its own key.
//! - **Frames**: `[counter: u64 LE][secretbox(kind byte ++ payload)]`, with the counter as the
//!   nonce. The receiver refuses counters it saw (or that are too old), so frames cannot be
//!   replayed, even when a session moves from the relay to the direct path.
//! - **Sizes**: messages are padded (with spaces, which JSON ignores) to a few sizes before they
//!   are sealed, so that what's on the wire doesn't tell how much was typed (see `padded_length`).
//!
//! Side channels: the primitives are constant time (curve25519-dalek, RustCrypto's salsa20 and
//! poly1305, whose tag check uses `subtle`); secrets are compared with `subtle`; and the
//! Diffie-Hellman results and derived keys are wiped once the session has its ciphers.

use anyhow::{anyhow, bail, Result};
use crypto_secretbox::aead::{Aead, KeyInit};
use crypto_secretbox::{Key, Nonce, XSalsa20Poly1305};
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

pub const KEY_LENGTH: usize = 32;
const PROTOCOL: &[u8] = b"zellij-remote-v1";
const CONFIRM: &[u8] = b"zellij-remote-confirm";
/// Bigger payloads are cut into fragments (a TCP frame and a relayed message stay small).
pub const MAX_FRAGMENT: usize = 32 * 1024;
/// How far behind the newest counter a frame may be (frames can overtake each other when a
/// session changes paths).
const REPLAY_WINDOW: u64 = 1024;
/// Messages are padded to at least this size, then to the next power of two up to `PAD_STEP`, then
/// to a multiple of `PAD_STEP`.
const PAD_MIN: usize = 256;
const PAD_STEP: usize = 4096;

/// What a frame is (the first byte of what it encrypts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The last (or only) part of a message (JSON).
    Message = 1,
    /// A part of a message, more follow.
    Fragment = 2,
    /// Sent by the device on a direct stream to claim it for the session (payload: punch id).
    PathHello = 3,
    /// The bridge's answer to `PathHello` (payload: punch id).
    PathOk = 4,
    /// The bridge's proof that it has the session keys (in the handshake answer).
    Confirm = 5,
}

impl Kind {
    fn from_byte(byte: u8) -> Option<Kind> {
        Some(match byte {
            1 => Kind::Message,
            2 => Kind::Fragment,
            3 => Kind::PathHello,
            4 => Kind::PathOk,
            5 => Kind::Confirm,
            _ => return None,
        })
    }
}

/// A long-term key pair.
#[derive(Clone)]
pub struct Identity {
    secret: StaticSecret,
    public: PublicKey,
}

impl Identity {
    pub fn generate() -> Self {
        Identity::from_secret(random_bytes())
    }

    pub fn from_secret(bytes: [u8; KEY_LENGTH]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);
        Identity { secret, public }
    }

    pub fn secret_bytes(&self) -> [u8; KEY_LENGTH] {
        self.secret.to_bytes()
    }

    pub fn public_bytes(&self) -> [u8; KEY_LENGTH] {
        self.public.to_bytes()
    }

    fn agree(&self, public: &[u8; KEY_LENGTH]) -> Result<Zeroizing<[u8; KEY_LENGTH]>> {
        let shared = self.secret.diffie_hellman(&PublicKey::from(*public));
        // a low order point gives an all-zero secret, which would make the session key public
        if !shared.was_contributory() {
            bail!("invalid public key");
        }
        Ok(Zeroizing::new(shared.to_bytes()))
    }
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

/// HMAC-SHA512 (cut to 32 bytes) of `label` and `parts`, keyed with the pairing secret: proves to
/// the other side that a public key comes from whoever has the secret.
pub fn pairing_proof(secret: &[u8], label: &str, parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(secret).expect("any key length");
    mac.update(label.as_bytes());
    for part in parts {
        mac.update(part);
    }
    let full = mac.finalize().into_bytes();
    let mut proof = [0u8; 32];
    proof.copy_from_slice(&full[..32]);
    proof
}

/// Compares in constant time (the lengths aside, which are public).
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.ct_eq(b).into()
}

/// The size a message of `length` bytes is padded to: 256 bytes hides up to about 150 typed
/// characters in a `pane.input` request; bigger messages (pane renders) only show their size
/// roughly, for at most 4 KiB of padding.
pub fn padded_length(length: usize) -> usize {
    if length <= PAD_MIN {
        PAD_MIN
    } else if length <= PAD_STEP {
        length.next_power_of_two()
    } else {
        length.div_ceil(PAD_STEP) * PAD_STEP
    }
}

/// The session keys: (device to host, host to device). They are wiped when dropped.
#[allow(clippy::too_many_arguments)]
fn derive_keys(
    device_static: &[u8; 32],
    host_static: &[u8; 32],
    device_ephemeral: &[u8; 32],
    host_ephemeral: &[u8; 32],
    ee: &[u8; 32],
    es: &[u8; 32],
    se: &[u8; 32],
    ss: &[u8; 32],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let mut hash = Sha512::new();
    for part in [
        PROTOCOL,
        device_static,
        host_static,
        device_ephemeral,
        host_ephemeral,
        ee,
        es,
        se,
        ss,
    ] {
        hash.update(part);
    }
    let mut out = hash.finalize();
    let (mut to_host, mut to_device) = (Zeroizing::new([0u8; 32]), Zeroizing::new([0u8; 32]));
    to_host.copy_from_slice(&out[..32]);
    to_device.copy_from_slice(&out[32..64]);
    out.as_mut_slice().zeroize();
    (to_host, to_device)
}

/// The device's half of a handshake, until the bridge answers.
pub struct DeviceHandshake {
    identity: Identity,
    host_public: [u8; 32],
    ephemeral: Identity,
}

impl DeviceHandshake {
    /// Starts a handshake: send `ephemeral_public()` to the bridge.
    pub fn start(identity: &Identity, host_public: [u8; 32]) -> Self {
        DeviceHandshake {
            identity: identity.clone(),
            host_public,
            ephemeral: Identity::generate(),
        }
    }

    pub fn ephemeral_public(&self) -> [u8; 32] {
        self.ephemeral.public_bytes()
    }

    /// Takes the bridge's answer: its ephemeral key, and a confirmation sealed with the session
    /// key, which proves it has the bridge's static key.
    pub fn finish(self, host_ephemeral: [u8; 32], confirm: &[u8]) -> Result<Session> {
        let ee = self.ephemeral.agree(&host_ephemeral)?;
        let es = self.ephemeral.agree(&self.host_public)?;
        let se = self.identity.agree(&host_ephemeral)?;
        let ss = self.identity.agree(&self.host_public)?;
        let (to_host, to_device) = derive_keys(
            &self.identity.public_bytes(),
            &self.host_public,
            &self.ephemeral.public_bytes(),
            &host_ephemeral,
            &ee,
            &es,
            &se,
            &ss,
        );
        let mut session = Session::new(&to_host, &to_device);
        match session.open(confirm)? {
            (Kind::Confirm, payload) if payload == CONFIRM => Ok(session),
            _ => bail!("the bridge could not prove who it is"),
        }
    }
}

/// The bridge's side of a handshake: the session, its ephemeral key and the confirmation to send
/// back.
pub fn host_handshake(
    identity: &Identity,
    device_public: [u8; 32],
    device_ephemeral: [u8; 32],
) -> Result<(Session, [u8; 32], Vec<u8>)> {
    let ephemeral = Identity::generate();
    let ee = ephemeral.agree(&device_ephemeral)?;
    let es = identity.agree(&device_ephemeral)?;
    let se = ephemeral.agree(&device_public)?;
    let ss = identity.agree(&device_public)?;
    let (to_host, to_device) = derive_keys(
        &device_public,
        &identity.public_bytes(),
        &device_ephemeral,
        &ephemeral.public_bytes(),
        &ee,
        &es,
        &se,
        &ss,
    );
    let mut session = Session::new(&to_device, &to_host);
    let confirm = session.seal(Kind::Confirm, CONFIRM);
    Ok((session, ephemeral.public_bytes(), confirm))
}

/// The counters seen recently, to refuse replays.
struct ReplayWindow {
    newest: Option<u64>,
    // bit i: `newest - i` was seen
    seen: [u64; (REPLAY_WINDOW / 64) as usize],
}

impl ReplayWindow {
    fn new() -> Self {
        ReplayWindow {
            newest: None,
            seen: [0; (REPLAY_WINDOW / 64) as usize],
        }
    }

    fn bit(&self, offset: u64) -> bool {
        self.seen[(offset / 64) as usize] & (1 << (offset % 64)) != 0
    }

    fn set(&mut self, offset: u64) {
        self.seen[(offset / 64) as usize] |= 1 << (offset % 64);
    }

    /// Whether the counter may be accepted (not checked off yet: see `accept`).
    fn check(&self, counter: u64) -> bool {
        match self.newest {
            None => true,
            Some(newest) if counter > newest => true,
            Some(newest) => {
                let offset = newest - counter;
                offset < REPLAY_WINDOW && !self.bit(offset)
            },
        }
    }

    fn accept(&mut self, counter: u64) {
        match self.newest {
            Some(newest) if counter <= newest => self.set(newest - counter),
            _ => {
                let shift = self.newest.map_or(REPLAY_WINDOW, |newest| counter - newest);
                if shift >= REPLAY_WINDOW {
                    self.seen = [0; (REPLAY_WINDOW / 64) as usize];
                } else {
                    // move every bit `shift` places up
                    for offset in (0..REPLAY_WINDOW).rev() {
                        let value = offset >= shift && self.bit(offset - shift);
                        let word = &mut self.seen[(offset / 64) as usize];
                        if value {
                            *word |= 1 << (offset % 64);
                        } else {
                            *word &= !(1 << (offset % 64));
                        }
                    }
                }
                self.newest = Some(counter);
                self.set(0);
            },
        }
    }
}

/// Encrypts what goes out and decrypts what comes in, for one session.
pub struct Session {
    send: XSalsa20Poly1305,
    receive: XSalsa20Poly1305,
    send_counter: u64,
    window: ReplayWindow,
}

fn nonce(counter: u64) -> Nonce {
    let mut bytes = [0u8; 24];
    bytes[..8].copy_from_slice(&counter.to_le_bytes());
    Nonce::from(bytes)
}

impl Session {
    fn new(send_key: &[u8; 32], receive_key: &[u8; 32]) -> Self {
        Session {
            send: XSalsa20Poly1305::new(Key::from_slice(send_key)),
            receive: XSalsa20Poly1305::new(Key::from_slice(receive_key)),
            send_counter: 0,
            window: ReplayWindow::new(),
        }
    }

    pub fn seal(&mut self, kind: Kind, payload: &[u8]) -> Vec<u8> {
        let counter = self.send_counter;
        self.send_counter += 1;
        let mut plain = Vec::with_capacity(payload.len() + 1);
        plain.push(kind as u8);
        plain.extend_from_slice(payload);
        let sealed = self
            .send
            .encrypt(&nonce(counter), plain.as_slice())
            .expect("encryption does not fail");
        let mut frame = Vec::with_capacity(8 + sealed.len());
        frame.extend_from_slice(&counter.to_le_bytes());
        frame.extend_from_slice(&sealed);
        frame
    }

    /// A JSON message, as the frames that carry it: padded with spaces to `padded_length`, so that
    /// its size says little about what it holds.
    pub fn seal_message(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        let mut padded = Zeroizing::new(Vec::with_capacity(padded_length(message.len())));
        padded.extend_from_slice(message);
        padded.resize(padded_length(message.len()), b' ');
        let message = padded.as_slice();
        if message.len() <= MAX_FRAGMENT {
            return vec![self.seal(Kind::Message, message)];
        }
        let parts: Vec<&[u8]> = message.chunks(MAX_FRAGMENT).collect();
        let last = parts.len() - 1;
        parts
            .into_iter()
            .enumerate()
            .map(|(i, part)| {
                let kind = if i == last {
                    Kind::Message
                } else {
                    Kind::Fragment
                };
                self.seal(kind, part)
            })
            .collect()
    }

    pub fn open(&mut self, frame: &[u8]) -> Result<(Kind, Vec<u8>)> {
        if frame.len() < 8 + 16 + 1 {
            bail!("frame too short");
        }
        let counter = u64::from_le_bytes(frame[..8].try_into().expect("8 bytes"));
        if !self.window.check(counter) {
            bail!("replayed frame");
        }
        let plain = self
            .receive
            .decrypt(&nonce(counter), &frame[8..])
            .map_err(|_| anyhow!("frame failed authentication"))?;
        // (only checked off once it is known to be genuine)
        self.window.accept(counter);
        let kind = Kind::from_byte(plain[0]).ok_or_else(|| anyhow!("unknown frame kind"))?;
        Ok((kind, plain[1..].to_vec()))
    }
}

/// Puts fragmented messages back together (one per path: a message never changes paths midway).
#[derive(Default)]
pub struct Reassembler {
    parts: Vec<u8>,
}

/// The biggest message accepted (eg. a pane render with its scrollback).
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

impl Reassembler {
    /// Takes a frame's kind and payload; returns a whole message once it has one.
    pub fn push(&mut self, kind: Kind, payload: Vec<u8>) -> Result<Option<Vec<u8>>> {
        match kind {
            Kind::Fragment => {
                if self.parts.len() + payload.len() > MAX_MESSAGE {
                    self.parts.clear();
                    bail!("message too big");
                }
                self.parts.extend_from_slice(&payload);
                Ok(None)
            },
            Kind::Message if self.parts.is_empty() => Ok(Some(payload)),
            Kind::Message => {
                let mut message = std::mem::take(&mut self.parts);
                message.extend_from_slice(&payload);
                Ok(Some(message))
            },
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Session, Session) {
        let device = Identity::generate();
        let host = Identity::generate();
        let handshake = DeviceHandshake::start(&device, host.public_bytes());
        let (host_session, host_ephemeral, confirm) =
            host_handshake(&host, device.public_bytes(), handshake.ephemeral_public()).unwrap();
        let device_session = handshake.finish(host_ephemeral, &confirm).unwrap();
        (device_session, host_session)
    }

    #[test]
    fn both_sides_agree_and_talk() {
        let (mut device, mut host) = pair();
        let frame = device.seal(Kind::Message, b"{\"t\":\"req\"}");
        assert_eq!(
            host.open(&frame).unwrap(),
            (Kind::Message, b"{\"t\":\"req\"}".to_vec())
        );
        let frame = host.seal(Kind::PathOk, b"p1");
        assert_eq!(device.open(&frame).unwrap(), (Kind::PathOk, b"p1".to_vec()));
    }

    #[test]
    fn frames_cannot_be_replayed_tampered_or_reflected() {
        let (mut device, mut host) = pair();
        let first = device.seal(Kind::Message, b"one");
        let second = device.seal(Kind::Message, b"two");
        // out of order is fine, twice is not
        assert!(host.open(&second).is_ok());
        assert!(host.open(&first).is_ok());
        assert!(host.open(&first).is_err());
        let mut tampered = device.seal(Kind::Message, b"three");
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(host.open(&tampered).is_err());
        // a frame sent back to its sender does not open (each direction has its own key)
        let frame = device.seal(Kind::Message, b"four");
        assert!(device.open(&frame).is_err());
        // too old
        for _ in 0..REPLAY_WINDOW + 5 {
            let frame = device.seal(Kind::Message, b"x");
            host.open(&frame).unwrap();
        }
        let old = {
            let mut frame = first.clone();
            frame[..8].copy_from_slice(&3u64.to_le_bytes());
            frame
        };
        assert!(host.open(&old).is_err());
    }

    #[test]
    fn a_wrong_key_fails_the_handshake() {
        let device = Identity::generate();
        let host = Identity::generate();
        let impostor = Identity::generate();
        // the device expects `host`, `impostor` answers (eg. a server in the middle)
        let handshake = DeviceHandshake::start(&device, host.public_bytes());
        let (_, ephemeral, confirm) = host_handshake(
            &impostor,
            device.public_bytes(),
            handshake.ephemeral_public(),
        )
        .unwrap();
        assert!(handshake.finish(ephemeral, &confirm).is_err());
        // a low order point is refused
        let handshake = DeviceHandshake::start(&device, host.public_bytes());
        assert!(handshake.finish([0u8; 32], &confirm).is_err());
    }

    #[test]
    fn big_messages_are_fragmented() {
        let (mut device, mut host) = pair();
        let message = serde_json::to_vec(&"x".repeat(MAX_FRAGMENT * 2 + 10)).unwrap();
        let frames = host.seal_message(&message);
        assert_eq!(frames.len(), 3);
        let mut reassembler = Reassembler::default();
        let mut whole = None;
        for frame in frames {
            let (kind, payload) = device.open(&frame).unwrap();
            whole = reassembler.push(kind, payload).unwrap();
        }
        let whole = whole.unwrap();
        assert_eq!(whole.len(), padded_length(message.len()));
        assert_eq!(&whole[..message.len()], message.as_slice());
        let parsed: String = serde_json::from_slice(&whole).unwrap();
        assert_eq!(parsed.len(), MAX_FRAGMENT * 2 + 10);
    }

    #[test]
    fn sizes_do_not_tell_how_much_was_typed() {
        let (mut device, _) = pair();
        let mut typed = |data: &str| {
            let request = serde_json::json!({"t": "req", "id": 12, "method": "pane.input",
                "params": {"session": "my-session", "pane": "terminal_3", "data": data}});
            device.seal_message(request.to_string().as_bytes())[0].len()
        };
        let sizes = [typed("y"), typed("hunter2"), typed(&"z".repeat(100))];
        assert!(sizes.iter().all(|&size| size == sizes[0]), "{:?}", sizes);
        assert_eq!(padded_length(1), 256);
        assert_eq!(padded_length(257), 512);
        assert_eq!(padded_length(4096), 4096);
        assert_eq!(padded_length(4097), 8192);
        assert_eq!(padded_length(40_000), 40_960);
    }

    #[test]
    fn pairing_proofs_depend_on_the_secret() {
        let a = pairing_proof(b"secret", "zr-pair-device", &[b"key"]);
        assert_eq!(a, pairing_proof(b"secret", "zr-pair-device", &[b"key"]));
        assert_ne!(a, pairing_proof(b"secreT", "zr-pair-device", &[b"key"]));
        assert_ne!(a, pairing_proof(b"secret", "zr-pair-host", &[b"key"]));
        assert!(same(&a, &a));
        assert!(!same(&a, &[0u8; 32]));
    }

    /// Fixed keys and the frames they give: the Pebble app's TweetNaCl implementation is checked
    /// against these (remote/pebble/test).
    #[test]
    fn test_vectors() {
        let device = Identity::from_secret([1u8; 32]);
        let host = Identity::from_secret([2u8; 32]);
        let device_ephemeral = Identity::from_secret([3u8; 32]);
        let host_ephemeral = Identity::from_secret([4u8; 32]);
        let ee = device_ephemeral
            .agree(&host_ephemeral.public_bytes())
            .unwrap();
        let es = device_ephemeral.agree(&host.public_bytes()).unwrap();
        let se = device.agree(&host_ephemeral.public_bytes()).unwrap();
        let ss = device.agree(&host.public_bytes()).unwrap();
        let (to_host, to_device) = derive_keys(
            &device.public_bytes(),
            &host.public_bytes(),
            &device_ephemeral.public_bytes(),
            &host_ephemeral.public_bytes(),
            &ee,
            &es,
            &se,
            &ss,
        );
        let mut session = Session::new(&to_host, &to_device);
        let frame = session.seal(Kind::Message, b"hello");
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|b| format!("{:02x}", b))
                .collect::<String>()
        };
        assert_eq!(
            hex(&device.public_bytes()),
            "a4e09292b651c278b9772c569f5fa9bb13d906b46ab68c9df9dc2b4409f8a209"
        );
        assert_eq!(
            hex(to_host.as_slice()),
            "472438f9eeb0c93e3a23c1d1e4f6eee2335a2c53b29f7b5b39ae99e27a2c74ef"
        );
        assert_eq!(
            hex(&frame),
            "000000000000000078279c8f80ce2878e2d1265341e07462cb5d1c32030c"
        );
        assert_eq!(
            hex(&pairing_proof(
                b"SECRETSECRETSECR",
                "zr-pair-device",
                &[&device.public_bytes()]
            )),
            "009e783771eebd92689ca9f572ca81ce59d2ef4b11076b55d1571077b437ff01"
        );
    }
}
