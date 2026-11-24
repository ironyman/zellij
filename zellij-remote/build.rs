//! Pins Zellij Remote's root CA: the clients trust only it for the server's TLS, not the public
//! CAs. It is `certs/root.pem` (made by scripts/remote-pki.ps1, see remote/docs/TLS.md), or the PEM
//! file `ZELLIJ_REMOTE_ROOT_CA` names (for a server with a CA of its own).

use std::env;
use std::fs;
use std::path::PathBuf;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

fn main() {
    println!("cargo:rerun-if-env-changed=ZELLIJ_REMOTE_ROOT_CA");
    let path = env::var_os("ZELLIJ_REMOTE_ROOT_CA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("certs/root.pem")
        });
    println!("cargo:rerun-if-changed={}", path.display());
    let pem = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("the root CA {}: {}", path.display(), e));

    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    if pem.matches(begin).count() != 1 {
        panic!("{} should have exactly one certificate", path.display());
    }
    let start = pem.find(begin).unwrap() + begin.len();
    let stop = pem[start..]
        .find(end)
        .map(|i| start + i)
        .expect("an unterminated certificate");
    let body: String = pem[start..stop]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let der = STANDARD
        .decode(body)
        .expect("the root CA is not valid base64");

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("root_ca.der");
    fs::write(out, der).unwrap();
}
