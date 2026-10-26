# Zellij Remote: TLS and its certificate authority

Zellij (the bridge) and the mobile app reach the signaling server over HTTPS and WSS. The server's
certificate comes from **Zellij Remote's own certificate authority**, and the clients trust only
that CA's root, which is built into them. They don't trust the public CAs or the system's trust
store. The Pebble app is the exception: it uses plain HTTP (see [Where HTTP is still
used](#where-http-is-still-used)).

## What TLS adds on top of end-to-end encryption

Everything a device and the bridge say to each other is end-to-end encrypted (X25519 and
XSalsa20-Poly1305, see [PROTOCOL.md](PROTOCOL.md)). The server only relays opaque frames, and
TLS doesn't change that. What TLS protects is what the server itself sees:

| | Without TLS, someone on the path could |
| --- | --- |
| Host and device bearer tokens | act as the bridge or a device towards the server: take over its relay slot, list or unpair devices, register push tokens. They still couldn't read or forge any end-to-end traffic. |
| Push notifications (`push_content: full`) | read the task prompts and session names that the bridge sends for FCM and Pebble timeline pushes. These are the only plaintext content, and the server must see them to push them. |
| Pairing code ids, FCM tokens, the registration key | see or reuse them |
| Metadata | see which device talks to which bridge, when, and how much |

## Why our own CA, pinned, instead of a public one

- **The server is a bare IP address** (`34.27.220.175`) with no domain name. Public CAs issue
  certificates for IP addresses rarely, and only short-lived ones (Let's Encrypt's IP
  certificates last days). Those need automated renewal with port 80 open. A private CA can
  sign an IP address for as long as we choose.
- **We ship every client.** Zellij and the app are built here, so we can put the root in them at
  build time. Nobody has to install it by hand, and no system trust store is involved.
- **Pinning is stronger than the public web PKI.** A client that trusts only our root can't be
  intercepted by a mis-issuing or coerced public CA, or by a TLS-inspecting proxy whose root an
  employer installed on the machine.
- **We pin the root, not the server's certificate.** The server's certificate (397 days) and the
  intermediate CA (5 years) can be replaced without rebuilding any client. Only a new root needs
  a rebuild.

## The hierarchy

```
Zellij Remote Root CA              EC P-384 · 20 years · CA, pathlen 1 · keyCertSign, cRLSign
│                                  built into the clients (zellij-remote/certs/root.pem)
└── Zellij Remote Intermediate CA  EC P-384-signed P-256 · 5 years · CA, pathlen 0
    │                              extendedKeyUsage serverAuth (it can only make server certificates)
    └── the server                 EC P-256 · 397 days · not a CA · digitalSignature, serverAuth
                                   subjectAltName IP:34.27.220.175
```

The server sends its certificate followed by the intermediate's (`server.pem`). Clients check the
chain against the pinned root and the address they connect to. The root never signs a server
directly. The root key is therefore used only to make a new intermediate, every few years, and
can stay offline the rest of the time.

## Where everything is

| File | Where | Secret | |
| --- | --- | --- | --- |
| Root CA certificate | `zellij-remote/certs/root.pem` (in the repo) | no | pinned into the clients at build time |
| Root CA key | `%USERPROFILE%\.zellij-remote\pki\root\root.key` | **yes** | only the current user can read it (icacls). Back it up offline. |
| Root CA certificate (the CA's copy) | `%USERPROFILE%\.zellij-remote\pki\root\root.pem` | no | |
| Intermediate CA key | `%USERPROFILE%\.zellij-remote\pki\intermediate\intermediate.key` | **yes** | signs the server's certificates |
| Intermediate CA certificate | `%USERPROFILE%\.zellij-remote\pki\intermediate\intermediate.pem` | no | |
| Issued certificates | `%USERPROFILE%\.zellij-remote\pki\issued\` | no | a copy of each, for the record |
| Server key | `/etc/zellij-remote/tls/server.key` on the server | **yes** | made on the server and never leaves it. Owner root, group zellij-remote, mode 640. |
| Server certificate chain | `/etc/zellij-remote/tls/server.pem` on the server | no | |
| Server TLS settings | `/etc/zellij-remote/env` on the server | | `ZRS_TLS_PORT`, `ZRS_TLS_CERT`, `ZRS_TLS_KEY` |

No private key is in the repository. `zellij-remote/certs/.gitignore` ignores everything there
except `root.pem`, so a key copied in by mistake can't be committed. The PKI folder is outside
the repository, and `-PkiDir` can put it elsewhere, for example on removable media.

## How the root gets into the clients

`zellij-remote/build.rs` reads `certs/root.pem`, checks that it holds exactly one certificate, and
writes its DER to `OUT_DIR`. `wire.rs` includes those bytes (`wire::ROOT_CA`) and uses them as the
only root for:

- `wire::http()`: the `ureq` agent for the server's HTTP API (registering, pairing codes, pairing,
  device management)
- `wire::tls_connector()`: the rustls connector for the WebSocket (`wss://`)

Both the bridge in the `zellij` binary and the app's native library
(`remote/mobile/native`, which links the same crate) are built this way. All of the app's
networking happens in that library, so Android's and iOS's trust stores never come into it.

To point a build at a server with a different CA, set `ZELLIJ_REMOTE_ROOT_CA=<path to its root
PEM>` when building. Cargo rebuilds the crate when that variable or the file changes. `http://`
addresses still work without TLS, which is useful for a server on the local network during
development (`ZELLIJ_REMOTE_SERVER=http://192.168.1.50:8787`).

## Day to day

All of this is done with `scripts\remote-pki.ps1`, which uses the openssl that comes with Git for
Windows.

| | |
| --- | --- |
| `remote-pki.ps1 init` | Makes the root and the intermediate, and writes `zellij-remote/certs/root.pem`. Done once, on 2026-10-25. Root SHA-256 fingerprint: `1E:C3:60:38:2B:E0:FA:C6:22:7B:D6:2E:E7:9C:9D:D3:4F:BA:2C:FE:A6:BB:2C:86:D9:E5:D6:7D:61:DB:0C:5C` |
| `remote-pki.ps1 issue` | Issues the server's certificate. Over ssh, the server makes a key (or keeps its existing one) and sends back a signing request. The intermediate signs it here with the names given (`-IpAddress`, `-DnsName`; by default the ssh target's address). The chain is installed and the service restarted. `remote-server-setup.ps1` runs this. |
| `remote-pki.ps1 show` | Shows the CAs, their expiry dates and fingerprints, and whether the repo's root matches the PKI's |
| `remote-pki.ps1 issue -OutDir <folder>` | Makes a local key and certificate, for tests, for example `-IpAddress 127.0.0.1 -DnsName localhost` |

**Renewal.** The server's certificate lasts 397 days, so run `remote-pki.ps1 issue` before it
expires. `remote-pki.ps1 show` and the `openssl` line that `issue` prints give the date. Clients
need nothing.

**A new intermediate**, needed every five years or if its key leaks: run `remote-pki.ps1
intermediate`, then `remote-pki.ps1 issue`. Clients need nothing, because they pin the root.

**A new root**, needed only if the root key leaks or near 2046: run `remote-pki.ps1 init -Force`,
then `issue`, then rebuild and redistribute Zellij and the app. Old clients can't connect to the
server until they're updated, because they still trust only the old root.

**If the server key leaks:** run `remote-pki.ps1 issue -NewKey`. The old certificate stays valid
until it expires, since there is no revocation list. Anyone holding the old key could then act
as the server, but that only gives them what the server sees anyway (see the first table).
End-to-end encryption still holds.

## Where HTTP is still used

| Port | Protocol | Used by | Why |
| --- | --- | --- | --- |
| 8443 | HTTPS, WSS | Zellij, the mobile app | the default (`https://34.27.220.175:8443`) |
| 8787 | HTTP, WS | the Pebble app | see below |
| 8788 | raw TCP | Zellij, the mobile app | the hole punching rendezvous |

- **The Pebble app.** Its phone side (PebbleKit JS) runs in the Pebble/Rebble phone app's
  JavaScript engine. That engine uses the phone's trust store, and a JS app can't add a root to
  it, so it can't connect to a server with a private CA's certificate. It therefore uses the
  same API on plain HTTP. What it sends is still end-to-end encrypted (TweetNaCl, the same
  protocol). What's exposed is its device token and metadata. With the token, someone on the
  path could take the Pebble's relay slot or unpair it, but couldn't read or send anything as
  the bridge or the device. Pebble apps don't fetch the CA's root by any other means, so this
  stays until the server has a certificate from a public CA, which would mean a domain name.
- **The rendezvous port** is plain TCP on purpose, as in RustDesk. The server must see the
  address and port each side's NAT maps the connection to, and the socket's local port is then
  reused for the punched connection. Only single-use tickets (valid for 30 seconds) and
  addresses go over it. Someone who steals a ticket can at most make that punch attempt fail,
  and the link then falls back to the relay. A punched connection only carries traffic after the
  end-to-end handshake, so nobody can slip into it.
- **Local development**: an `http://` server address works, as above.

Before this CA existed, everything used plain HTTP for the same reason as the first point of
[Why our own CA](#why-our-own-ca-pinned-instead-of-a-public-one): the server has no domain name,
so it couldn't get a public certificate. End-to-end encryption already protected the content, so
TLS was left for later. Now it covers everything except the Pebble app.
