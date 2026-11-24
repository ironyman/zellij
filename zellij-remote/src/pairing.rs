//! Pairing codes. A code is 24 characters: the first 8 are an id the server knows the pairing by,
//! the last 16 (about 78 bits) a secret that only the bridge and the device see - the user carries
//! it, in the QR code or typed. Each side proves its public key with the secret (see
//! `crypto::pairing_proof`), so a server in the middle cannot slip its own keys in: it would have
//! to guess the secret while the pairing is in progress.

use anyhow::{bail, Result};
use rand_core::{OsRng, RngCore};

use crate::crypto::{pairing_proof, same};

/// No characters that are easy to mix up (0/O, 1/I/L, U/V).
const ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTVWXYZ";
pub const ID_LENGTH: usize = 8;
pub const SECRET_LENGTH: usize = 16;
const DEVICE_LABEL: &str = "zr-pair-device";
const HOST_LABEL: &str = "zr-pair-host";

pub fn random_code(length: usize) -> String {
    (0..length)
        .map(|_| {
            // (rejection sampling, so that every character is as likely)
            loop {
                let byte = (OsRng.next_u32() & 0xff) as usize;
                if byte < 256 - 256 % ALPHABET.len() {
                    return ALPHABET[byte % ALPHABET.len()] as char;
                }
            }
        })
        .collect()
}

/// A code as typed: upper case, without spaces or dashes.
pub fn normalize(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_uppercase()
}

/// The id and the secret of a code.
pub fn split(code: &str) -> Result<(String, String)> {
    let code = normalize(code);
    if code.len() != ID_LENGTH + SECRET_LENGTH || !code.bytes().all(|b| ALPHABET.contains(&b)) {
        bail!("a pairing code is {} characters", ID_LENGTH + SECRET_LENGTH);
    }
    let (id, secret) = code.split_at(ID_LENGTH);
    Ok((id.to_owned(), secret.to_owned()))
}

/// A code in groups of four, to read and type: `ABCD-EFGH-...`.
pub fn display(id: &str, secret: &str) -> String {
    let code = format!("{}{}", id, secret);
    code.as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// What the app's scanner reads.
pub fn link(server: &str, id: &str, secret: &str) -> String {
    let mut link = url::Url::parse("zellij-remote://pair").expect("valid");
    link.query_pairs_mut()
        .append_pair("server", server)
        .append_pair("code", &format!("{}{}", id, secret));
    link.to_string()
}

pub fn device_proof(secret: &str, device_public: &[u8]) -> [u8; 32] {
    pairing_proof(secret.as_bytes(), DEVICE_LABEL, &[device_public])
}

pub fn host_proof(secret: &str, host_public: &[u8], device_public: &[u8]) -> [u8; 32] {
    pairing_proof(secret.as_bytes(), HOST_LABEL, &[host_public, device_public])
}

pub fn check_device_proof(secret: &str, device_public: &[u8], proof: &[u8]) -> bool {
    same(&device_proof(secret, device_public), proof)
}

pub fn check_host_proof(
    secret: &str,
    host_public: &[u8],
    device_public: &[u8],
    proof: &[u8],
) -> bool {
    same(&host_proof(secret, host_public, device_public), proof)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_split_and_shown() {
        let (id, secret) = (random_code(ID_LENGTH), random_code(SECRET_LENGTH));
        let shown = display(&id, &secret);
        assert_eq!(shown.len(), 24 + 5);
        assert_eq!(
            split(&shown.to_lowercase()).unwrap(),
            (id.clone(), secret.clone())
        );
        assert!(split("ABCD").is_err());
        assert!(split("0BCDEFGHJKMNPQRSTVWXYZ23").is_err());
        assert_eq!(
            link("https://x.example", "ABCDEFGH", "JKMNPQRSTVWXYZ23"),
            "zellij-remote://pair?server=https%3A%2F%2Fx.example&code=ABCDEFGHJKMNPQRSTVWXYZ23"
        );
    }

    #[test]
    fn proofs_bind_both_keys() {
        let proof = host_proof("S", b"host", b"device");
        assert!(check_host_proof("S", b"host", b"device", &proof));
        assert!(!check_host_proof("S", b"other", b"device", &proof));
        assert!(!check_host_proof("T", b"host", b"device", &proof));
        assert!(check_device_proof(
            "S",
            b"device",
            &device_proof("S", b"device")
        ));
    }
}
