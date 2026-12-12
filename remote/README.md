# Zellij Remote

The command palette's AI tasks and Claude sessions, and Zellij's panes, on your phone and your
Pebble:

- see every AI task and Claude session, and how it is going, as it changes
- get a notification when a task starts, finishes or fails, or when Claude needs input
- add, change, delete and schedule tasks, or run one now
- type a message to a task's agent or to a Claude session (or approve a permission prompt)
- chat with a Claude session: its whole conversation as Claude Code writes it - prompts, answers,
  thinking, tool calls with their results and diffs, sub agents, images - and a message box that
  types into its pane; the files a message mentions open in a viewer
- list the Zellij sessions and their panes, attach to a pane, watch it live and type into it
- long press a pane to open the images, videos and text files it shows the paths of

Everything between Zellij and the apps is **end-to-end encrypted**, and goes **peer to peer** over
a hole punched TCP connection (the way RustDesk does it) whenever the networks allow. When they do
not, it goes through the server instead - slower, which the app tells you, but just as private:
the server only ever relays ciphertext. Push notifications are the one thing the server sees.

```
 Zellij (bridge: zellij --remote)                                        Android / iOS app
   palette files, zellij CLI ──┐      direct TCP (hole punched), E2E      (native library) ─┐
                               ├─────────────────────────────────────────────────────────────┤
                               │   ┌──────────────── server ────────────────┐                │
                               └──►│ pairing · rendezvous port (punching)   │◄───────────────┘
                                   │ relay of E2E frames when punching fails │◄── Pebble app (relay, E2E)
                                   │ push (FCM, Pebble timeline)             │
                                   └─────────────────────────────────────────┘
```

| Part | Where | What |
| --- | --- | --- |
| Shared crate | `zellij-remote/` (Rust) | Encryption, pairing, hole punching, relay fallback; the bridge (`host`) and the device client (`device`). |
| Bridge | the `zellij` binary | `zellij bridge setup\|pair\|start\|stop\|restart\|status\|devices\|revoke\|config\|log`, and `zellij --remote <palette cache folder> <command>` that the palette's **Zellij Remote** items run. |
| Server | `remote/server/` (Node 24) | Pairing, rendezvous port, relay, push. Never has the keys. |
| Mobile app | `remote/mobile/` (Flutter) | Its native library (`native/`) is the shared crate's device client. Android first; iOS from the same code. |
| Pebble app | `remote/pebble/` (C + PebbleKit JS) | The same encryption in JavaScript (TweetNaCl), always relayed. |

How the parts connect, the key schedule and the threat model: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
Every message: [docs/PROTOCOL.md](docs/PROTOCOL.md). The hole punch byte by byte:
[docs/hole-punch/index.html](docs/hole-punch/index.html). TLS and the certificate authority: [docs/TLS.md](docs/TLS.md). The server's limits: [docs/LIMITS.md](docs/LIMITS.md).

## Setting up

### 1. The server

The default server is `https://34.27.220.175:8443`; Zellij registers with it unless told another.
Its TLS certificate comes from Zellij Remote's own CA, whose root is built into Zellij and the app
(the Pebble app uses plain HTTP on 8787): see [docs/TLS.md](docs/TLS.md) for why, and where the keys are.
It runs as the `zellij-remote` systemd service, set up and updated from Windows over ssh (the
current user at `34.27.220.175` by default, `-Target user@host` for another machine):

```powershell
.\scripts\remote-pki.ps1 init           # once, done: the root and intermediate CAs (keys in %USERPROFILE%\.zellij-remote\pki)
.\scripts\remote-gcloud.ps1           # once: the Google Cloud firewall rule (-Account, -Project: else gcloud's active ones)
.\scripts\remote-server-setup.ps1     # once: Node.js 24, user, /etc/zellij-remote/env, systemd unit, firewall; certificate; deploys
.\scripts\remote-pki.ps1 issue          # a new certificate for the server (yearly)
.\scripts\remote-server-deploy.ps1    # after changes: tests, copies remote/server, restarts, checks it answers
.\scripts\remote-server-deploy.ps1 -Status   # diagnostics: service, config, certificate, ports, database, logind, firewall, errors, and the checks below
.\scripts\remote-server-deploy.ps1 -Test     # from outside, as clients see it: HTTPS (pinned root), HTTP, rendezvous, ssh; exit code 1 on failure
.\scripts\remote-server-deploy.ps1 -Logs
```

The settings below are in `/etc/zellij-remote/env` on the machine. On Google Cloud, TCP 8443, 8787
and 8788 must also be allowed by a VPC firewall rule: `remote-gcloud.ps1` sees to it.

To run it by hand instead:

```sh
cd remote/server
npm install
ZRS_PORT=8787 ZRS_PUNCH_PORT=8788 ZRS_DB=/var/lib/zellij-remote.db npm start
```

- HTTPS needs `ZRS_TLS_CERT` and `ZRS_TLS_KEY` from Zellij Remote's CA (or another CA whose root
  the clients were built with, see [docs/TLS.md](docs/TLS.md)). On a local network plain `http://` works.
- The **rendezvous port** (`ZRS_PUNCH_PORT`, TCP, default 8788) must be reachable directly, not
  through the proxy: hole punching needs to see the addresses connections come from. It only
  carries single-use tickets and addresses. Without it (`ZRS_PUNCH_PORT=off`) everything is
  relayed.

| Variable | Default | |
| --- | --- | --- |
| `ZRS_PORT` | `8787` | plain HTTP and WebSocket (the Pebble app) |
| `ZRS_TLS_PORT` | `8443` | HTTPS and WSS, when the next two are set and exist |
| `ZRS_TLS_CERT` | none | the certificate chain (PEM: the server's, then the intermediate's) |
| `ZRS_TLS_KEY` | none | its private key (PEM) |
| `ZRS_PUNCH_PORT` | `8788` | TCP rendezvous for hole punching, `off` to turn it off |
| `ZRS_HOST` | all addresses | |
| `ZRS_DB` | `./zellij-remote.db` | SQLite: hosts, devices, pairing code ids (token secrets hashed) |
| `ZRS_REGISTRATION_KEY` | none | when set, registering a bridge needs it |
| `ZRS_FCM_SERVICE_ACCOUNT` | none | Firebase service account JSON, for push to the app |
| `ZRS_TIMELINE_URL` | `https://timeline-api.rebble.io` | Pebble timeline API |
| `ZRS_TRUST_PROXY` | off | `1`: client addresses from `X-Forwarded-For`, only behind a reverse proxy that sets it |

The server is open to the public, so it limits what one client address (an IPv4 address or an
IPv6 /64) and everyone together can cost it: relay bandwidth (per second, per day, and a budget
of 1 GiB a month for everyone), registrations per address, connections per host, and how many
abandoned hosts it keeps. Every limit, its default and its variable, what happens when it's
reached, and how to watch them: [docs/LIMITS.md](docs/LIMITS.md).

`npm test` runs the server's tests.

### 2. Zellij

In the command palette, run **Zellij Remote: Set up (pair a device)**. It registers this machine
with the server (once), starts the bridge, and shows a pairing code and QR code. The server is the
default one, or `ZELLIJ_REMOTE_SERVER` if set (or `zellij --remote <cache folder> setup --server
<url>`); when the server has a registration key, setup asks for it (or reads
`ZELLIJ_REMOTE_REGISTRATION_KEY`). Once registered, the server is the `server` in
`remote/bridge.json`; delete that file and set up again to change it.
Setup starts the bridge. With "Start the bridge with Zellij" on, the palette also starts it
whenever Zellij starts. There is one bridge per machine, and it serves every Zellij session on it -
devices list all the sessions and their panes - not only the one that started it. The session that
started it owns it: only one does (starting it from another session says which one owns it), and
when that session ends it tells the bridge to stop, and kills it if it has not within 5 seconds -
even if other sessions still run, unless "Keep the bridge running after its session exits" is on.
(The bridge is told through its stdin, which also closes when that session's server crashes.) A
bridge started from a shell (`start`) belongs to no session, and runs until stopped.

| Palette item | |
| --- | --- |
| Zellij Remote: Set up (pair a device) | the first time |
| Zellij Remote: Pair a device | another phone or watch |
| Zellij Remote: Status and devices | the paired devices, and whether each is connected directly or relayed |
| Zellij Remote: Start bridge / Stop bridge | |
| Zellij Remote: Start the bridge with Zellij | turns `autostart` on or off |
| Zellij Remote: Keep the bridge running after its session exits | turns `keep_running` on or off |
| Zellij Remote: Let devices … / Notify about … / What push notifications say | one item per other option below (`allow_pane_input`, `allow_task_changes`, `notify_sessions`, `push_content`, `allow_forwarding`, `forward_any_host`, `allow_files`); a running bridge sees these once restarted |

The same from a shell, also when no Zellij session runs (eg. to stop a bridge that outlived its
session):

```
zellij bridge status [--json]          # its state, settings and paired devices
zellij bridge start | stop | restart   # started here, it belongs to no session; stop ends it whichever started it
zellij bridge setup [--server <url>] | pair
zellij bridge devices | disconnect <id> | revoke <id>
zellij bridge config [<option> [<value>]]   # eg. zellij bridge config keep_running off
zellij bridge log [-f] [-n <lines>]
```

`zellij bridge` is `zellij --remote <palette cache folder> <command>` (what the palette runs) with
the cache folder filled in: `%LOCALAPPDATA%\Zellij\cache\zellij_command-palette\plugin_cache` on
Windows, `~/.cache/zellij/zellij_command-palette/plugin_cache` on Linux. The configuration is in
`remote/bridge.json` there (every option also has a palette item, which shows its value, and
`zellij bridge config` lists them all):

| Option | Default | |
| --- | --- | --- |
| `allow_pane_input` | `true` | devices may type into panes, open tabs and message agents |
| `allow_task_changes` | `true` | devices may add, change, delete and run tasks |
| `notify_sessions` | `true` | tell about Claude sessions that are not AI tasks too |
| `push_content` | `"full"` | what pushes say: `full`, `generic` (only what happened), `off` |
| `autostart` | `false` | the palette starts the bridge with Zellij |
| `keep_running` | `false` | the bridge keeps running once the session that started it exits (read when it does, so it applies to a running bridge) |
| `allow_forwarding` | `true` | devices may forward this computer's ports (eg. a web server on `localhost:3000`) to their own localhost |
| `forward_any_host` | `false` | forwarded ports may be on other machines this one reaches, not only on `localhost` |
| `allow_files` | `true` | devices may open the images, videos and text files whose paths a pane shows (long press the terminal) |

Its log is `remote/bridge.log`. Claude sessions are tracked once "Track Claude sessions" is on in
the palette; tasks run from a device are started by the palette of a running Zellij session,
within about 10 seconds.

### 3. The app

Scan the QR code (or type the server and the 24-character code). The app shows **P2P** when it is
connected directly, or **Relay** with a note on why the direct connection failed (and taps to try
again).

## Building

### The mobile app

```sh
cd remote/mobile
native/build-android.sh          # the native library, for arm64, armv7 and x86_64 (emulator)
flutter run                      # or: flutter build apk --debug
flutter test
```

`build-android.sh` needs the Android NDK, `cargo install cargo-ndk`, and
`rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android`.

**Push notifications** need a Firebase project:

1. Create one, and add an Android app with the id `io.github.ironyman.zellij_remote` (and an iOS
   app for iOS).
2. Put `google-services.json` in `mobile/android/app/` (`GoogleService-Info.plist` in
   `mobile/ios/Runner/`), and build again.
3. Give the server a service account key of the project (`ZRS_FCM_SERVICE_ACCOUNT`).

Without Firebase the app still works, but shows notifications only while it runs. Android mirrors
the app's notifications to a paired Pebble, as it does for any app.

**iOS** (on a Mac): build the native library as a static library for the iOS targets
(`cargo build --release --target aarch64-apple-ios` in `native/`, linked into the Runner target;
the app looks its functions up in the process), set the signing team, and enable the Push
Notifications capability.

### The Pebble app

With the Pebble SDK (`pebble-tool`, on Linux, macOS or WSL):

```sh
cd remote/pebble
pebble build
pebble install --phone <phone ip>     # or --emulator emery
```

Pair it in its settings (in the Pebble phone app) with a code. The server is filled in as
`http://34.27.220.175:8787`, the plain HTTP address rather than the `https://` one Zellij shows,
because PebbleKit JS can't trust our own CA (see [docs/TLS.md](docs/TLS.md)). While it is open it
lists what needs a look first; select an item to run it now, snooze or unschedule it, approve or
decline a permission prompt, say "continue", or dictate a message. While it is closed, the server
pushes notifications as timeline pins.

## Security

- **End to end**: X25519 keys, a fresh session per connection (ephemeral keys, so past sessions
  stay secret if a long-term key leaks later), XSalsa20-Poly1305 frames with replay protection.
  The server relays frames it cannot read or forge, whether the link is direct or relayed.
- **Pairing**: each side proves its key with the secret part of the code, which never reaches the
  server, so the server cannot put itself in the middle.
- **What the server sees**: which devices are paired with which bridge, IP addresses (for the
  hole punching), when and how much they talk, and push notifications (`push_content` limits
  those).
- **What a paired device can do**: type into any pane of the bridge's user (`allow_pane_input`).
  Turn that off if you only want notifications and tasks. Unpair from the app, the watch settings,
  or `zellij --remote ... revoke <id>`.
