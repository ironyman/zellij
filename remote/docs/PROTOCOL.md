# Zellij Remote protocol

Three parties:

- **host**: the bridge, part of Zellij (`zellij --remote <palette cache folder> run`, started from
  the command palette). It reads the palette's AI tasks and Claude sessions and drives Zellij
  through its CLI. Code: `zellij-remote/src/host`.
- **device**: the mobile app (through its native library, `zellij-remote/src/device.rs`) or the
  Pebble app (PebbleKit JS, `remote/pebble/src/pkjs`).
- **server**: `remote/server`. It pairs, brokers hole punching, relays encrypted frames when a
  direct connection cannot be made, and pushes notifications.

The server never has the keys. What it sees: who is paired with whom, pairing proofs (useless
without the secret), the addresses the hole punching needs, opaque frames when relaying, and push
notifications (the only content it sees in the clear - and the bridge's `push_content` option can
make them generic or turn them off).

## Keys and pairing

The bridge and each device have a long-term X25519 key pair. Pairing tells each the other's
public key, authenticated by a code the user carries from the bridge to the device:

```
ABCD-EFGH  JKMN-PQRS-TVWX-YZ23
code id    secret (16 characters of 23456789ABCDEFGHJKMNPQRSTVWXYZ, ~78 bits)
```

The server only learns the code id. The secret stays with the bridge and the device:

1. The bridge gets a code id from the server (`POST /v1/hosts/me/pair-codes`), makes the secret,
   and shows both (and a QR code of `zellij-remote://pair?server=<url>&code=<24 characters>`).
2. The device makes its key pair and sends `POST /v1/pair` with the code id, its public key and
   `device_proof = HMAC-SHA512(secret, "zr-pair-device" ‖ device_public)[0..32]`.
3. The server passes it to the bridge (`pair.request`), which checks the proof, keeps the device's
   key, and answers (`pair.accept`) with its public key and
   `host_proof = HMAC-SHA512(secret, "zr-pair-host" ‖ host_public ‖ device_public)[0..32]`.
4. The device checks `host_proof` before it keeps the pairing.

Swapping in its own keys would need the server to know the secret: it would have to guess
~78 bits while the pairing is in progress. Codes are single use, expire after 5 minutes, and wrong
codes are rate limited.

## Sessions

Every connection starts a fresh session (in the spirit of Noise KK):

```
device -> bridge   {hs: "init", e: e_d}
bridge -> device   {hs: "resp", e: e_h, c: seal(k_hd, Confirm, "zellij-remote-confirm")}

k_dh ‖ k_hd = SHA-512("zellij-remote-v1" ‖ s_d ‖ s_h ‖ e_d ‖ e_h ‖ DH(e,e) ‖ DH(e_d,s_h) ‖ DH(s_d,e_h) ‖ DH(s,s))
```

`k_dh` encrypts what the device sends, `k_hd` what the bridge sends. A frame is
`counter (u64 LE) ‖ secretbox(kind ‖ payload)` with XSalsa20-Poly1305 and the counter as the nonce;
the receiver refuses counters it has seen or that are more than 1024 behind the newest. Kinds:
`1` message (JSON), `2` fragment (messages over 32 KiB are cut up), `3` path hello, `4` path ok,
`5` confirm. A message is JSON padded with spaces to 256 bytes, the next power of two up to 4 KiB,
or a multiple of 4 KiB (receivers parse it as JSON, which ignores the spaces). The handshake
messages travel through the server's relay; everything after them is frames.

Test vectors (`crypto::tests::test_vectors`) check the Rust implementation against the Pebble's
TweetNaCl one.

## Paths: hole punched, or relayed

After the handshake the device asks for a direct connection, which is made with TCP hole
punching as RustDesk's hbbs does it:

1. device -> server (WebSocket): `{t: "punch.start"}`; server -> device:
   `{t: "punch.ticket", punch_id, ticket, port}`.
2. The device connects to the server's rendezvous port (`port`, TCP) from a port it can reuse
   (`SO_REUSEADDR`, `SO_REUSEPORT`), and sends `{ticket, local}` (length prefixed JSON). The server
   sees the address the device's NAT gave that port, and tells the bridge:
   `{t: "punch", punch_id, device_id, ticket, port, peer: {public, local}}`.
3. The bridge connects to the rendezvous port from a reusable port too - but first sends one SYN
   from it to the device's address, which opens a mapping in its own NAT for the device's SYNs.
   Then it sends its ticket; the server answers each side with the other's addresses
   (`{peer: {public, local}}`).
4. Both listen on their port and keep connecting from it to the other's addresses (the public
   one, and the local one for when both are behind the same NAT) for 8 seconds, until a connection
   gets through.
5. On each connection, the device sends a `PathHello` frame with the punch id; the bridge answers
   `PathOk` on the first one that opens with the session keys. That connection carries the
   session's frames from then on (length prefixed).

Until the direct connection is up, or known to be impossible, the device holds its messages back,
so that nothing goes through the relay while a direct connection may still come. If punching
fails (eg. symmetric NATs, a firewall), the frames go through the server instead
(`{t: "relay", d: <base64 frame>}`), and the app says so: slower, still end-to-end encrypted. It
tries again every 2 minutes, and 5 seconds after a direct connection is lost. The Pebble app
always relays (PebbleKit JS has no raw sockets).

## HTTP

| Method | Path | Auth | Body | Result |
| --- | --- | --- | --- | --- |
| GET | `/v1/health` | - | - | `{ok, fcm, punch_port}` |
| POST | `/v1/hosts` | registration key, if the server has one (`X-Registration-Key`) | `{name}` | `{host_id, token}` |
| POST | `/v1/hosts/me/pair-codes` | host | - | `{code_id, expires}` |
| POST | `/v1/pair` | - | `{code_id, name, platform, device_public, device_proof, push?}` | `{device_id, token, host: {id, name}, host_public, host_proof}` |
| GET | `/v1/hosts/me/devices` | host | - | `{devices: [...]}` |
| DELETE | `/v1/hosts/me/devices/<id>` | host | - | `{devices: [...]}` |
| PUT | `/v1/devices/me/push` | device | `{push}` (or `{push: null}`) | `{ok: true}` |
| DELETE | `/v1/devices/me` | device | - | `{ok: true}` |

Tokens (`h.<host id>.<secret>`, `d.<device id>.<secret>`) are for the server only - they route,
they do not decrypt. The server keeps their SHA-256. `push` is `{kind: "fcm" | "pebble_timeline",
token}`.

`POST /v1/hosts` answers `429` once an address has registered its bridges for the day, and
`POST /v1/pair` after too many wrong codes (see [LIMITS.md](LIMITS.md)).

## WebSocket: `GET /v1/ws?token=...`

- server -> any: `{t: "welcome", role, id, host: {id, name, online}, punch_port}`.
- device -> server: `{t: "relay", hs?, e?, c?, d?}` (to its bridge), `{t: "punch.start"}`.
- server -> device: `{t: "relay", ...}` (from its bridge), `{t: "presence", online}`,
  `{t: "punch.ticket", ...}`, `{t: "punch.error", error}`.
- host -> server: `{t: "relay", to, ...}`, `{t: "notify", notification}` (pushed only),
  `{t: "pair.accept" | "pair.reject", req, ...}`, `{t: "devices.list"}`,
  `{t: "devices.revoke", device_id}`.
- server -> host: `{t: "relay", from, ...}`, `{t: "pair.request", ...}`, `{t: "punch", ...}`,
  `{t: "device.online" | "device.offline", device_id}`, `{t: "devices", devices}`.

A host has one bridge connection (the newest wins), plus any number of `&purpose=pair`
connections (`zellij --remote pair` while the bridge runs), which only get pairing requests.

The upgrade answers `401` for a wrong token, and `429` when the host already has its limit of
device and pairing connections. Relayed messages are metered: over the rate, the server stops
reading from the sender for a while; over a daily or the monthly budget, it drops them and sends
the sender `{t: "error", error}` once, and only direct paths work until the next day or month
(UTC). A few small handshake messages per connection still pass, so that new sessions can punch.
Details: [LIMITS.md](LIMITS.md).

## Messages (inside the session)

Device -> bridge: `{t: "hello"}` first (the bridge answers with `state` and `notifications`), then
requests `{t: "req", id, method, params}`, answered with `{t: "res", id, ok, result | error}`.
Bridge -> device: `{t: "state", state}` on every change, `{t: "notify", notification}`,
`{t: "stream", sub, kind: "render" | "closed", ...}` for attached panes; a render has `viewport`,
`scrollback`, `initial` and `cursor` (`{x, y}` in the viewport, or `null` when the pane hides it).

| Method | Params | Result |
| --- | --- | --- |
| `state.get` | - | the state |
| `task.upsert` | `{task: {id?, prompt, cwd, agent?, at?, usage_below?, notify_every_turn?}}` | `{id}` |
| `task.delete` | `{id}` | `{}` |
| `task.run` | `{id}` | `{}` (the palette of a running Zellij session runs it within seconds) |
| `task.send` | `{id, text, submit?}` | `{}` (typed into the pane of the task's last run) |
| `session.send` | `{id, text, submit?}` | `{}`: typed into the Claude session's pane; for a session not in Zellij but marked `console` (Windows), typed into the console of the terminal it runs in, as key presses (more than one line is pasted, bracketed) |
| `session.key` | `{id, key}` | `{}`: presses a key (as `pane.keys` names them: `Esc`, `Enter`, `Tab`, `Up`, `Ctrl c`, `1`...) where the session runs, its pane or its console |
| `zellij.sessions` | - | `{sessions: [{name, current, exited}]}` |
| `zellij.panes` | `{session}` | `{panes: [{id, kind, title, tab_name, tab_position, command, cwd, focused, floating, exited, rows, columns}]}` |
| `zellij.new_tab` | `{session, name?, cwd?}` | `{panes}`: the new tab's panes, terminals first (`cwd` on the host, `~` its home folder) |
| `zellij.new_agent_tab` | `{session, agent, cwd?}` | `{panes}`: a new tab running an AI agent (`claude`, `codex`, `opencode` or `antigravity`) in `cwd`, else the focused pane's folder; an error when it isn't installed |
| `zellij.start_session` | `{session?}` | `{session}`: starts the session in the background, with no terminal attached, and returns once it runs: an exited one comes back from its saved layout (its panes' commands run again as the computer's resurrection settings say), another name is a new session; without a name, one is made up (`phone-` and four letters or digits). Nothing to do for a session that runs. Needs the computer's "type into panes" permission |
| `pane.attach` | `{session, pane, scrollback?, columns?, rows?}` | `{sub}`, then `stream` messages; with `columns` and `rows`, the pane's tab is fitted to that size, as for a terminal of that size |
| `pane.resize` | `{sub, columns, rows}` | `{}` (a pane attached with a size, at another size) |
| `pane.detach` | `{sub}` | `{}` |
| `pane.input` | `{session, pane, data}` | `{}` (UTF-8 written as is, eg. `"\u001b[A"`) |
| `pane.keys` | `{session, pane, keys}` | `{}` (eg. `["Ctrl c"]`) |
| `pane.focus` | `{session, pane}` | `{}` |
| `session.transcript` | `{id, agent?, after?, before?, everything?}` | `{messages, start, end, size, more}`: a Claude session's conversation (or, with `agent`, a sub agent's) from its transcript - the end (about 2 MiB of it), what follows the byte offset `after` (the last `end`; `more` when there is more still), or what comes before `before` (the first `start`). See below |
| `session.follow` | `{id, agent?, after, everything?}` | `{sub}`, then `stream` messages: `{kind: "transcript", messages, start, end, size}` within a quarter of a second of Claude Code writing them, or `{kind: "reset"}` once the transcript got shorter (read it afresh). Ended with `pane.detach` |
| `session.entry` | `{id, agent?, offset}` | `{messages}`: the messages of the transcript line at `offset` (a message's `offset`), whole - texts not cut, images with their `data` |
| `file.find` | `{session, pane, row?, column?}` | `{files: [{token, name, text, path, kind, mime, size, row, column, under}]}`: the images, videos and text files whose paths the pane shows (resolved against its folder), nearest to `row` and `column` first (`under`: the one there) |
| `file.read` | `{token, offset, length}` | `{data, size, eof}`: up to 256 KiB of a file `file.find` offered to this device (`data` in base64) |
| `fs.list` | `{path}` | `{path, parent, separator, home, entries: [{name, dir, size, modified}], more}`: the names in a folder on the computer (`~` and an empty path are the home folder; a relative path is in it), the folders first, at most 2000; for picking where a new tab or session starts. Never what a file holds |

The state: `{host: {name, os, version}, updated, tasks: [...], sessions: [...]}`; task ids (64-bit
on the host) are strings, times are seconds since the epoch. A task has `id, prompt, cwd, agent,
at, usage_below, notify_every_turn, last_run, last_session, last_pane, run_status, exit_code,
run_updated, state` (`scheduled | missed | waiting_usage | running | idle | ended | not_started`)
and `session_id`; a Claude session has `id, cwd, title, zellij_session, pane, state` (`working |
needs_input | idle | ended`), `end_reason, activity, first_prompt, last_prompt, started, updated,
task_id` and `console` (true for a running session outside Zellij that messages can still be
typed into: a terminal's Claude on Windows, not a background job).

Requests that type into panes (or open tabs) or change tasks can be turned off in the bridge's
configuration (`allow_pane_input`, `allow_task_changes`); they then fail with `"not allowed"`.
A chat message is `{id, role, text, offset, kind?, cut?, time?, tool?, tool_id?, detail?, diff?,
error?, agent?, images?, files?}`. `role` is `user` (`kind`: `command` for slash and shell
commands, `queued` for prompts typed while Claude worked), `assistant`, `thinking` (often empty:
Claude Code keeps most thinking only encrypted), `tool` (a tool call: `text` sums it up, eg.
`Edit(src/main.rs)`, `detail` is its input as JSON, `tool_id` its id), `result` (a tool call's
result, by `tool_id`: `diff` for edits, `error` when it failed, `agent` the sub agent it ran) or
`note` (`kind`: `output`, `interrupted`, `compacted`, `hook`, `edited`, `task`, and with
`everything` also `reminder`, `meta` and `attachment`). `cut` is the length of a text that was cut
(tool results at 2 KiB), `images` are `{media_type, size}` (their data comes with
`session.entry`), and `files` are the files a message mentions, offered as `file.find` offers
them.

`file.*` can be turned off with `allow_files`. A device reads only files offered to it: the
bridge keeps the path behind each token (the newest 512, across reconnections), and never opens a
path a device sends.

Subscriptions (`sub`) belong to a session: a new handshake - the device reconnected, or the
bridge did (the server then says `presence` online again, without an offline first) - ends them
on the bridge, which answers `no such subscription` for the old ids. The app attaches its panes
again once the new session is up.

### Port forwarding

A device can carry TCP connections to the bridge's computer: the app listens on its own
`127.0.0.1:<local port>`, and for each connection the bridge connects to `host:port` (only
`localhost`, `127.x` and `::1` unless `forward_any_host`; none with `allow_forwarding: false`).
Each connection is a tunnel with an id the device picks (see `zellij-remote/src/forward.rs`):

| Message | From | |
| --- | --- | --- |
| `{t: "fwd.open", id, host, port}` | device | connect, answered with `fwd.opened` or `fwd.close` |
| `{t: "fwd.opened", id}` | bridge | connected: the device may send |
| `{t: "fwd.data", id, s, d}` | both | bytes (`d`, base64, at most 16 KiB), the `s`th piece in this direction |
| `{t: "fwd.ack", id, n}` | both | `n` more bytes were written out: as many more may be sent |
| `{t: "fwd.end", id, s}` | both | no more data after `s` pieces (a half close) |
| `{t: "fwd.close", id, error?}` | both | the tunnel is gone |

At most 256 KiB are on the way in each direction (unacknowledged), and pieces are put back in
order (they can overtake each other when the session moves from the relay to the direct path).
A device has at most 64 tunnels open; they end with the session. The native client's
`Command::Forwards` (`zr_forwards` in the app's library) sets the listeners, and its `forwards`
event says how each does: `{t: "forwards", forwards: [{local_port, host, port, listening, error,
open}]}`.
