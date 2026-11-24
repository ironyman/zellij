# Zellij Remote: connection architecture

This document covers how the bridge, the server and the apps find each other, keep a connection,
and choose between a direct path and the relay. It also covers which keys protect what. Message
formats are in [PROTOCOL.md](PROTOCOL.md), the TLS certificate authority is in
[TLS.md](TLS.md), and the server's limits are in [LIMITS.md](LIMITS.md).

## The parts

```
 your machine                              signaling server (34.27.220.175)          phone / watch
┌───────────────────────────────┐         ┌──────────────────────────────────┐     ┌──────────────────┐
│ Zellij sessions               │         │ zellij-remote.service (Node)     │     │ mobile app       │
│  └ command palette (wasm)     │         │                                  │     │  Dart UI         │
│     reads/writes the cache,   │         │  :8443 HTTPS + WSS ──────────────┼──┬──┤  native library  │
│     starts the bridge         │         │  :8787 HTTP + WS (Pebble only) ──┼┐ │  │  (zellij-remote  │
│                               │  WSS    │  :8788 TCP rendezvous (punching) │││  │   crate, Rust)   │
│ bridge  (zellij --remote run) ├─────────┤                                  │││  └────────┬─────────┘
│  one per machine, background  │         │  SQLite: hosts, devices, codes   │││           │
│  drives Zellij via its CLI    │         │  pushes: FCM, Rebble timeline    │││  ┌────────┴─────────┐
└──────────────┬────────────────┘         └──────────────────────────────────┘│└──┤ Pebble app       │
               │                                                              │   │  PebbleKit JS on │
               │  direct TCP, hole punched (when it works)                    └───┤  the phone, relay│
               └──────────────────────────────────────────────────────────────────┤  only            │
                                     end-to-end encrypted on every path           └──────────────────┘
```

| Part | Runs as | Lifetime |
| --- | --- | --- |
| **Bridge** | `zellij --remote <palette cache folder> run --owned`, a process the Zellij session that started it owns | One per machine (`remote/bridge.lock`). The palette starts it whenever a Zellij session starts (`run_command` with `OWNED_BY_SESSION_CONTEXT_KEY`, see `zellij-server/src/owned_processes.rs`). When that session ends it closes the bridge's stdin, and kills it after 5 seconds unless it exited or (with `keep_running`) answered `detached`. It also stops on the palette's **Stop bridge** (a `stop` file). |
| **Pairing process** | `zellij --remote … setup` / `pair`, in a palette pane | It lasts until a device pairs or the code expires (5 minutes). It opens a second server connection (`purpose=pair`), so the running bridge stays connected. |
| **Server** | systemd service `zellij-remote`, Node 24 | Always on. It keeps no session keys and holds no state that the bridge or a device can't rebuild, apart from pairings and push tokens. |
| **Mobile app** | Flutter UI plus the Rust native library (`remote/mobile/native`) | The library runs the connection on its own threads. The UI polls it for events. |
| **Pebble app** | PebbleKit JS inside the Pebble/Rebble phone app | The same encryption in JavaScript (TweetNaCl). It has no raw sockets, so it always relays over plain WebSocket. |

## Three layers

Every byte between a device and the bridge goes through three independent layers:

```
┌─────────────────────────────────────────────────────────────┐
│ messages     JSON requests, state, pane streams             │  PROTOCOL.md "Messages"
├─────────────────────────────────────────────────────────────┤
│ session      end-to-end: X25519 handshake, XSalsa20-Poly1305│  this document, "Key schedule"
│              frames with counters (replay protected)        │
├──────────────────────────────┬──────────────────────────────┤
│ path: direct                 │ path: relay                  │
│ hole-punched TCP between the │ the server's WebSocket,      │
│ two machines, length-prefixed│ frames base64 in {t:"relay"} │
│ frames                       │ inside TLS (Pebble: no TLS)  │
└──────────────────────────────┴──────────────────────────────┘
```

- **The session doesn't depend on the path.** A frame sealed for the relay is the same bytes as
  one sent directly. The path can change mid-session without a new handshake.
- **TLS protects only the leg to the server.** It hides tokens, push contents and metadata from
  the network. It does nothing for content, which the session already protects. A direct path
  has no TLS and doesn't need it.
- **The server can't read or forge frames on any path.** It only ever sees ciphertext.

## The life of a connection

### 1. Registration (once per machine)

`setup` sends `POST /v1/hosts {name}` and gets back `{host_id, token}`. It also generates the
bridge's long-term X25519 key pair. All of this goes into `remote/bridge.json`.

### 2. Pairing (once per device)

```
 pairing process                     server                              device
       │ POST /v1/hosts/me/pair-codes   │                                    │
       │───────────────────────────────>│ code_id (5 min, single use)        │
       │<───────────────────────────────│                                    │
       │ shows QR: server + code_id + secret (the secret never leaves this   │
       │ process and the device)        │                                    │
       │                                │   POST /v1/pair {code_id,          │
       │                                │   device_public, device_proof}     │
       │                                │<───────────────────────────────────│
       │  pair.request (over the        │                                    │
       │  purpose=pair WebSocket)       │                                    │
       │<───────────────────────────────│                                    │
       │ checks device_proof, saves     │                                    │
       │ the device's public key        │                                    │
       │  pair.accept {host_public,     │                                    │
       │  host_proof}                   │                                    │
       │───────────────────────────────>│ creates the device and its token   │
       │                                │ {device_id, token, host_public,    │
       │                                │  host_proof}                       │
       │                                │───────────────────────────────────>│
       │                                │                   checks host_proof│
```

Afterwards each side knows the other's long-term public key, authenticated by the shared secret
(see [Key schedule](#key-schedule)). The server routes by tokens, but it never learns anything
that would let it pose as either side to the other.

### 3. Connecting (every time)

The steps below run whenever the app starts, comes back online, or loses its connection. The app
shows them as **link stages**.

| Stage | What happens |
| --- | --- |
| `connecting` | The device opens the server WebSocket (`wss://…/v1/ws?token=`) with TLS checked against the pinned root. The server answers `welcome {host.online}`. |
| `securing` | The device sends `{hs:"init", e}` through the relay. The bridge answers `{hs:"resp", e, c}`, where `c` is a sealed confirmation that proves it holds the bridge's static key. If the bridge is offline, the stage becomes `offline` with "the bridge is not running", and the device waits for `presence`. |
| `punching` | The device sends `punch.start`, and both sides try to open a direct TCP connection (next section). Meanwhile the device **holds its messages back**, up to 100 queued, so that nothing goes through the relay while a direct path may still come. |
| `direct` | A punched TCP connection was claimed with the session keys. All frames now go over it. |
| `relay` | Punching failed or timed out. Frames go through the server, and the app shows why: "Relayed through the server: slower than a direct connection, still end-to-end encrypted". |
| `offline` | The server can't be reached, or the bridge isn't running. The device reconnects with backoff (up to 60 s). |

After `direct` or `relay`, the device sends `hello` and the bridge answers with the full `state`
and recent notifications. Requests and pushes then flow over whichever path is current.

### 4. Hole punching (RustDesk-style TCP)

Every byte of it, annotated: [hole-punch/index.html](hole-punch/index.html), generated by
`hole-punch/generate.mjs`.

```
 device (behind NAT A)               server :8788                    bridge (behind NAT B)
  │ punch.start (WS)                   │                                   │
  │───────────────────────────────────>│ punch.ticket {id, ticket, port}   │
  │<───────────────────────────────────│                                   │
  │ bind port p_d (SO_REUSEADDR/PORT)  │                                   │
  │ connect p_d → :8788, {ticket,local}│                                   │
  │═══════════════════════════════════>│ sees NAT A's mapping of p_d       │
  │                                    │ punch {peer: device public+local} │
  │                                    │──────────────────────────────────>│
  │                                    │      bind p_h; one SYN p_h → device
  │                                    │      (30 ms, opens NAT B for it)  │
  │                                    │      connect p_h → :8788, {ticket}│
  │                                    │<══════════════════════════════════│
  │ {peer: bridge public+local}        │  {peer: device public+local}      │
  │<═══════════════════════════════════│══════════════════════════════════>│
  │                                                                        │
  │ for 8 s, both listen on their port AND connect from it to the other's  │
  │ public and local address. Whichever TCP connection gets through first: │
  │ ─── PathHello(punch id), sealed with the session keys ────────────────>│
  │ <────────────────────────────────────── PathOk, sealed ─────────────── │
  │ the path is direct; frames are length-prefixed on this TCP connection  │
```

- **Port reuse is the core of it.** Each side connects to the rendezvous port and to the peer
  from the same local port, so its NAT presents one mapping that the other side can aim at.
- **The local address is tried as well,** for two machines behind the same NAT, such as the
  phone on home Wi-Fi with the PC. The bridge reports its LAN address, not loopback.
- **Claiming binds the TCP connection to the session.** A connection only carries traffic after
  `PathHello`/`PathOk` open with the session keys. Anyone else who connects to the punched port,
  including the server or someone who stole a ticket, can't claim it.
- **Symmetric NATs and strict firewalls defeat this.** That's what the relay is for.

### 5. Relay fallback and retries

| When | Then |
| --- | --- |
| Punching fails, or the 8 s window or 10 s rendezvous timeout passes | Relay. The device retries direct every **2 minutes**. |
| A direct connection drops | Relay at once, and retry direct after **5 seconds**. |
| The WebSocket drops | `offline`, then reconnect with backoff up to **60 s**. A new connection means a new handshake. |
| The server sees no pong for **30 s** | It drops that peer. Clients reconnect. |
| The bridge restarts | Devices see `presence: offline`, then online, and handshake again. |
| A second bridge connects for the same host | The newest one wins. |

The user can also press **Try direct again** in the app's relay banner.

### 6. Push notifications

When something happens (a task finishes, Claude needs input), the bridge:

1. sends `notify` **inside the session** to every connected device, end-to-end encrypted, and
2. sends `{t:"notify"}` to the server, which pushes it through **FCM** (the app) and **Rebble
   timeline pins** (Pebble) to every paired device that registered a push token.

The second copy is the only content the server ever sees in the clear. The bridge's
`push_content` setting chooses `full` (title and prompt), `generic` ("AI task done"), or `off`
(no pushes; devices catch up when they connect).

## Key schedule

### Every key and secret, where it's made and where it lives

| Key / secret | Type | Made by, when | Lifetime | Persisted in | Known to |
| --- | --- | --- | --- | --- | --- |
| Bridge static key `s_h` | X25519 key pair | The bridge's `setup`, on first registration (`Identity::generate`, OS randomness) | Until `bridge.json` is deleted | `<palette cache>/remote/bridge.json`, field `secret` (base64 private key). Linux/macOS: mode 600. **Windows: not restricted beyond `%LOCALAPPDATA%`'s permissions** (you, SYSTEM, Administrators). | The bridge. Devices get the public half at pairing. |
| Device static key `s_d` | X25519 key pair | The device, during pairing (native library; TweetNaCl on Pebble) | Until unpaired | App: `flutter_secure_storage`, key `pairing.v2`, field `device_secret` (Android: encrypted with a Keystore key; iOS: Keychain). Pebble: PebbleKit JS `localStorage["pairing"]`, field `device_secret`, **unencrypted** in the Pebble phone app's storage. | The device. The bridge keeps the public half in `<palette cache>/remote/devices.json` (`public`). |
| Bridge's public key, on the device | X25519 public | Received at pairing | Until unpaired | Same record as above, field `host_public` | The device |
| Pairing secret | 16 characters of `23456789ABCDEFGHJKMNPQRSTVWXYZ` (~78 bits) | The pairing process (`setup` / `pair`) | One pairing, at most 5 min | **Nowhere**: memory, the screen and the QR code | The pairing process and the device. Never the server. |
| Pairing code id | 8 characters | The server | 5 min, single use | Server SQLite (`pairing_codes`) | Server, bridge, device |
| Ephemeral keys `e_d`, `e_h` | X25519 | Each side, per connection | One session | Memory only | One side each (public halves are sent) |
| Session keys `k_dh`, `k_hd` | 2 × 256-bit | Derived in the handshake | One server connection | Memory only | Bridge and device |
| Host token | `h.<host id>.<secret>` | The server, at registration | Until the host is deleted | Bridge: `bridge.json` (`token`). Server: SHA-256 hash only. | Bridge, server (as a hash) |
| Device token | `d.<device id>.<secret>` | The server, at pairing | Until unpaired | App: secure storage (`token`). Pebble: `localStorage` (`token`). Server: SHA-256 hash only. | Device, server (as a hash) |
| Push tokens | FCM registration token / Rebble timeline token | Firebase / the Pebble app | Until it changes | Server SQLite (`devices.push_token`), in the clear (the server must use them) | Device, server |
| TLS keys (root, intermediate, server) | EC P-384 / P-256 | `scripts\remote-pki.ps1` | 20 y / 5 y / 397 d | See [TLS.md](TLS.md): CA keys in `%USERPROFILE%\.zellij-remote\pki`, server key only on the server | The server leg only |

Tokens and keys are deliberately separate. A token lets its holder talk to the *server* as that
bridge or device: connect, take its relay slot, register push, unpair. It never decrypts or
forges end-to-end traffic, because that needs the static keys, which the server never has.

### How key pairing works

Pairing turns "I can see this screen" into "these two public keys belong together". The server
carries the messages but can't tamper with the result.

1. **The bridge asks for a code id.** The pairing process calls `POST /v1/hosts/me/pair-codes`
   with the host token and gets an 8-character `code_id`, valid once for 5 minutes. It then
   generates the 16-character **secret** locally and shows both: as text (`XXXX-XXXX-…`) and as
   a QR code (`zellij-remote://pair?server=…&code=<id><secret>`). The secret never leaves this
   process except through your eyes or camera.
2. **The device makes its key pair** `s_d` and computes `device_proof` (below) from the secret.
   It sends `POST /v1/pair {code_id, name, platform, device_public, device_proof}`. The secret
   itself isn't sent.
3. **The server looks up the code id**, finds the bridge, and forwards the request as
   `pair.request` to the pairing process's WebSocket. Wrong or expired codes are refused and
   rate limited per address.
4. **The bridge checks `device_proof`.** Only someone holding the secret can produce it for
   *this* `device_public`. If it matches, the bridge appends `{id, name, platform, public}` to
   `devices.json` and answers `pair.accept {host_public, host_proof}`.
5. **The server creates the device** with a new device token (stored as a hash) and returns
   `{device_id, token, host_public, host_proof}` to the device.
6. **The device checks `host_proof`.** Only the holder of the secret can produce it for this
   pair of keys. Only then does it store `{server, token, host_public, device_secret}`. If the
   check fails, it discards everything ("the answer does not match the code").

From then on the static public keys are authenticated, and every connection uses them in the
handshake below. The pairing secret has done its job and is forgotten.

### Pairing proofs: authenticating the static keys

```
device_proof = HMAC-SHA512(key = secret, "zr-pair-device" ‖ device_public)[0..32]
host_proof   = HMAC-SHA512(key = secret, "zr-pair-host"   ‖ host_public ‖ device_public)[0..32]
```

- The bridge accepts `device_public` only with a valid `device_proof`. The device accepts
  `host_public` only with a valid `host_proof`.
- `host_proof` covers both keys, so it binds the bridge's key to *this* device's key and can't
  be replayed to another device.
- A server trying to substitute its own keys would have to produce proofs without the secret.
  That means guessing about 78 bits online, within 5 minutes, on a single-use, rate-limited code.
- Proofs are compared in constant time (`crypto::same`).

### Session keys: one handshake per connection

The handshake follows the pattern of Noise **KK**: both static keys are known in advance, and a
fresh ephemeral key comes from each side.

```
device → bridge:  e_d                                    (relayed as {hs:"init", e})
bridge → device:  e_h, seal(k_hd, Confirm, "zellij-remote-confirm")   ({hs:"resp", e, c})

ee = DH(e_d, e_h)     es = DH(e_d, s_h)     se = DH(s_d, e_h)     ss = DH(s_d, s_h)

k_dh ‖ k_hd = SHA-512( "zellij-remote-v1"
                       ‖ s_d.pub ‖ s_h.pub ‖ e_d.pub ‖ e_h.pub
                       ‖ ee ‖ es ‖ se ‖ ss )
              k_dh = bytes 0..32   (device → bridge)
              k_hd = bytes 32..64  (bridge → device)
```

| Property | Why it holds |
| --- | --- |
| **Mutual authentication** | `es` needs the bridge's static secret, and `se` needs the device's. Only the real pair derives the keys. The device checks the bridge's sealed `Confirm` before sending anything. The bridge knows the device is real when its first frame opens. |
| **Forward secrecy** | `ee` comes from two ephemeral keys that are thrown away after the session. A static key stolen later can't decrypt recorded sessions. |
| **Key-compromise impersonation resistance** | Knowing only the device's static key doesn't let anyone pose as the bridge to that device, because they would still need `es` (or the reverse). |
| **Transcript binding** | All four public keys go into the hash, so each session's keys belong to exactly these participants and this exchange. |
| **No weak shared secrets** | Every DH result is checked to be *contributory*. A low-order point, which would give an all-zero secret, aborts the handshake (`crypto::Identity::agree`). |
| **Direction separation** | Each direction has its own key, so a frame can't be reflected back to its sender. |

### Frames

```
frame = counter (u64, little endian)  ‖  XSalsa20-Poly1305(key = k_dir,
                                                           nonce = counter ‖ 16 zero bytes,
                                                           kind (1 byte) ‖ payload)
```

- **The counter is the nonce.** Each direction's counter starts at 0 and goes up by 1 per frame,
  so a nonce is never reused under a key. 2^64 frames is beyond any session.
- **Replays are refused.** The receiver keeps a 1024-frame window and refuses counters it has
  seen or that are more than 1024 behind the newest. Out-of-order arrival within the window is
  fine, for example around a switch between relay and direct.
- **Kinds:** `1` message, `2` fragment (messages over 32 KiB are split, reassembled up to
  16 MiB), `3` PathHello, `4` PathOk, `5` Confirm. The kind is inside the encryption, so it's
  authenticated too.
- **Messages are padded** with spaces (which JSON ignores) to 256 bytes, then to the next power
  of two up to 4 KiB, then to a multiple of 4 KiB. A keystroke and a 100-character paste make the
  same 281-byte frame, so a frame's size doesn't tell how much was typed, or which canned reply
  a Pebble sent. Large messages (pane renders) show their size only to within 4 KiB.

#### Side channels

- **Constant-time primitives:** X25519 from curve25519-dalek 4.1.3 (which has the fix for its
  2024 timing advisory, RUSTSEC-2024-0344), and XSalsa20-Poly1305 from RustCrypto, whose tag check
  is constant time. TweetNaCl on the Pebble is written to be constant time (no secret-dependent
  branches or table lookups), within what a JavaScript engine guarantees.
- **Secrets are compared in constant time:** pairing proofs with `subtle` (Rust) and
  `nacl.verify` (Pebble); tokens and the registration key on the server with `timingSafeEqual`
  over their SHA-256s.
- **No error oracle:** a frame that fails authentication, or replays a counter, is dropped
  without an answer, whichever it was.
- **Key material is wiped:** the Diffie-Hellman results, the derived session keys and the padded
  plaintext are zeroed once used; static secrets are zeroed when dropped.
- **What's still visible:** when frames are sent. The app sends what's typed every 40 ms at
  most, so the rhythm of typing shows at that resolution, and so does the bridge's echo. There is
  no cover traffic.

### What isn't there, deliberately

- **No rekeying within a session.** Sessions are bounded by connections, and every reconnect,
  bridge restart or network change runs a new handshake with new ephemeral keys.
- **No rotation of static keys.** They're replaced by unpairing and pairing again. Revoking a
  device (`zellij --remote … revoke <id>`, with the id from **Status and devices**) removes its
  public key from `devices.json` and its token from the server. Its next handshake fails, and its token no longer
  routes.
- **No key escrow on the server.** Losing `bridge.json` means pairing every device again.

## What each party knows

| | Bridge | Device | Server | Network observer |
| --- | --- | --- | --- | --- |
| Messages, pane contents, task prompts | ✓ | ✓ | ✗ | ✗ |
| Push notification contents (`push_content: full`) | ✓ | ✓ | ✓ (it pushes them), and so do Google (FCM) and Rebble | ✗ (bridge → server is TLS; server → FCM and Rebble is HTTPS) |
| Who is paired with whom, when they connect, traffic volume | ✓ | own only | ✓ | server leg: endpoints and timing only |
| Both machines' public IP addresses | peer's, when punching | peer's, when punching | ✓ | |
| Tokens | own | own | hashes | ✗ (TLS); Pebble's device token on its HTTP leg |
| Static and session keys | own | own | ✗ | ✗ |

## Threat model

### What's worth protecting

1. **Control of your machine.** A paired device can type into any Zellij pane (`pane.input`,
   `pane.keys`) and create or run AI tasks. That's equivalent to a shell on your PC. This is the
   asset that matters most, and the reason pairing and the handshake are strict.
2. **What's on your screen.** Pane contents (attached streams), Claude sessions, task prompts and
   their output.
3. **Your activity metadata.** When you work, which devices you use, your IP addresses.
4. **Availability.** Being able to reach your machine at all.

Capabilities 1 and 2 belong only to a holder of a **paired device's static key** or the
**bridge's static key**. Everything below comes down to who can get one of those, or who can
interfere without one.

### Adversaries

| Adversary | Can | Gets | Because |
| --- | --- | --- | --- |
| **Network observer** (café Wi-Fi, ISP, carrier), passive | Read traffic on any leg | Which IPs talk to the server, when, and how much | TLS on the server leg (8443). End-to-end encryption on every path, including direct. Pebble's HTTP leg exposes its device token and frame sizes, still not content. |
| **Network attacker**, active (can intercept, inject, MITM) | Everything the observer can, plus tamper | Can cut connections (forcing relay or offline). Can't read or forge anything. | Clients trust only the pinned root, so there's no MITM with another CA's certificate or a corporate proxy root. Frames are authenticated, and replays are refused (counter window). Pebble: a MITM can steal its device token (see below). |
| **The signaling server**, malicious or compromised (its operator, the cloud provider, an attacker with root on the VM) | Everything a server does: route, drop, delay, replay frames; issue codes; see push contents and metadata | Push contents (`push_content: full`), metadata, IP addresses, the ability to deny service. Can't read or inject end-to-end traffic, and can't pair itself in. | The server never has static keys or the pairing secret. Substituting keys at pairing needs the secret (~78 bits, online, 5 min, single use). Replaying a handshake is useless: the bridge answers with a fresh ephemeral, so the keys differ. Setting `push_content: generic` or `off` removes the content it sees. |
| **Someone who sees the pairing code** (over your shoulder, a photo of the screen, a screen share) | Use the code within 5 minutes, before your device does | **Pairs their own device**: full control (asset 1) | Codes are single use, so if your device pairs first, theirs fails. The pane says which device paired ("Paired with <name> (<platform>)") and **Status and devices** lists all of them. Revoke anything unexpected. Treat the QR like a one-time password. |
| **Thief or malware on a paired phone** | Read app storage: the device key in Keystore-backed secure storage, plus the token | A paired device: control and contents | Android Keystore / iOS Keychain protect the key at rest, but not from code running as the app on an unlocked or rooted phone. **Revoke the device** (`zellij --remote … revoke <id>`; **Status and devices** shows the ids). Its key leaves `devices.json`, so its handshakes fail. |
| **Access to the Pebble's phone app storage** | Read `localStorage["pairing"]` | A paired device: the Pebble's key and token are stored **unencrypted** | A limitation of PebbleKit JS, which has no secure storage. Revoke the Pebble if the phone is lost. Turning off `allow_pane_input` limits what any device can do. |
| **Malware or another admin on your PC** | Read `<palette cache>/remote/bridge.json` | The bridge's key and host token: can pose as your bridge to your devices | Out of scope: such an attacker already controls Zellij. **Windows:** the file isn't explicitly restricted; it relies on `%LOCALAPPDATA%`'s default permissions (you, SYSTEM, Administrators). Other ordinary users of the machine can't read it. |
| **Theft of the CA keys** (`%USERPROFILE%\.zellij-remote\pki`) | Issue a certificate the clients accept | Can pose as the *server*, which is only the server row above, never end-to-end | The CA protects the server leg only. Keep the PKI folder backed up offline. Rotate as described in [TLS.md](TLS.md). |
| **Internet at large**, against the server | Register hosts, guess codes, use the relay, flood | The server is public by design: anyone can register a bridge and relay their own pairs, within the limits ([LIMITS.md](LIMITS.md)): registrations per address per day, relay bandwidth per address and in all (per second, per day, and a monthly budget for everyone), connections per host, and a cap on abandoned hosts kept. Code guessing is rate limited and the space is 30^8 ids, each also needing the secret's proof. Flooding beyond that: denial of service. | Per-address limits count IPv4 addresses and IPv6 /64s, so many addresses get more. `ZRS_REGISTRATION_KEY` (`remote-server-setup.ps1 -RegistrationKey`) makes a server private. No DoS protection beyond the limits and the cloud provider's. |
| **Someone connecting to a punched port** (or holding a stolen rendezvous ticket) | Open a TCP connection to the bridge's or device's punched port, or claim a ticket first | At most a failed punch, which falls back to relay | A connection carries nothing until `PathHello`/`PathOk` open with the session keys. Tickets are single use and expire in 30 s. |
| **Google (FCM) and Rebble** | See the pushes they deliver | Push contents with `push_content: full` | Same remedy as for the server: `generic` or `off`. |

### Properties relied on

- **The pairing secret is shown, never sent.** It reaches the device only through the screen or
  QR code. Everything the server relays at pairing is useless without it.
- **Static keys never leave their owner.** Public halves are exchanged once, authenticated by the
  pairing proofs.
- **Every connection gets fresh session keys** (KK handshake with ephemerals), so past sessions
  stay safe if a static key leaks later.
- **The path is untrusted.** Relay and direct carry the same authenticated ciphertext. The server
  being honest is never assumed for confidentiality or integrity, only for availability.
- **The server is authenticated by a pinned private root.** This protects tokens, push contents
  and metadata in transit.

### Out of scope, and known gaps

- **A compromised endpoint.** Malware on your PC or on an unlocked, compromised phone sees what
  you see.
- **Traffic analysis** of timing (sizes are padded, see [Side channels](#side-channels)), and
  **availability** (the server or network can always refuse service; the relay depends on the
  server).
- **The Pebble's weaker storage** and its plain-HTTP leg (see [TLS.md](TLS.md)).
- **`bridge.json` on Windows** relies on the profile folder's permissions rather than its own ACL.
- **No revocation list** for the TLS certificates. Rotation replaces them; see TLS.md.
- **No out-of-band key verification** (such as safety numbers) after pairing. Pairing is the
  trust moment; check the device list afterwards.

### Hardening options

| Setting | Effect |
| --- | --- |
| `allow_pane_input: false` in `bridge.json` | Devices can watch panes but not type into them, so a lost device can't control the machine |
| `allow_task_changes: false` | Devices can't create, change or run AI tasks |
| `allow_forwarding: false` | Devices can't forward this computer's ports (by default only `localhost` ones, `forward_any_host` allows others) |
| `allow_files: false` | Devices can't open the files whose paths a pane shows |
| `push_content: generic` or `off` | The server, Google and Rebble see no task content |
| `ZRS_REGISTRATION_KEY` on the server | Only machines with the key can register |
| Revoke unused devices | `zellij --remote … revoke <id>` (ids from the palette's **Status and devices**) |

## Code map

| Concern | Where |
| --- | --- |
| Keys, handshake, frames, replay window | `zellij-remote/src/crypto.rs` |
| Pairing codes, proofs, QR link | `zellij-remote/src/pairing.rs` |
| Hole punching (sockets, rendezvous, punch windows) | `zellij-remote/src/punch.rs` |
| Claiming a punched connection, retry timers, `Path` | `zellij-remote/src/link.rs` |
| Length-prefixed frames, TLS with the pinned root, HTTP agent | `zellij-remote/src/wire.rs`, `zellij-remote/build.rs` |
| Device client (stages, queueing, reconnects) | `zellij-remote/src/device.rs`, used by `remote/mobile/native` |
| Bridge (per-device peers, request handling, pushes) | `zellij-remote/src/host/bridge.rs`, CLI in `host/mod.rs` |
| Server (pairing, relay, rendezvous, pushes) | `remote/server/src/server.ts`, `store.ts`, `push.ts` |
| Pebble's TweetNaCl implementation | `remote/pebble/src/pkjs/e2e.js` (test vectors shared with `crypto.rs`) |

## Diagnosing a connection

| Symptom | Look at |
| --- | --- |
| The app stays `offline` | `.\scripts\remote-server-deploy.ps1 -Test`: is the server reachable, and does TLS check out against the pinned root? |
| "the bridge is not running" | Palette, **Zellij Remote: Status and devices**. `remote\bridge.log` in the palette cache folder. |
| Always `relay` | The app banner says why. The bridge log shows the punch attempts. Check that port 8788 is reachable (`-Test`). Symmetric NATs, like some mobile carriers, can't be punched. |
| Pairing fails | The code expired (5 min) or was already used, or the pairing pane was closed before the device answered. |
| Everything on the server's side | `.\scripts\remote-server-deploy.ps1 -Status`: service, certificate, ports, database (devices, last seen), errors. |
