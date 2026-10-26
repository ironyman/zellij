# Zellij Remote: the server's limits

The signaling server is open to the public. Anyone can register a bridge and pair their devices
with it, with no key or account. This document covers what keeps one user, or a crowd, from
costing the server more than it can afford, or filling its database. The configuration is in
`/etc/zellij-remote/env` on the server; the code is `remote/server/src/limits.ts`.

None of these limits protects one user from another. End-to-end encryption and pairing do that
(see the threat model in [ARCHITECTURE.md](ARCHITECTURE.md#threat-model)): another user of the
same server can't reach your bridge or your devices whatever the limits are. The limits keep the
**cost** and **size** of the server bounded.

## Summary

| Variable | Default | What it limits |
| --- | --- | --- |
| `ZRS_RELAY_MONTHLY_TOTAL` | `1G` | relayed bytes per calendar month, everyone together: the egress budget |
| `ZRS_RELAY_DAILY_TOTAL` | `64M` | relayed bytes per day, everyone together |
| `ZRS_RELAY_DAILY_PER_IP` | `16M` | relayed bytes per day, per client address |
| `ZRS_RELAY_RATE_TOTAL` | `256K` | relayed bytes per second, everyone together |
| `ZRS_RELAY_RATE_PER_IP` | `64K` | relayed bytes per second, per client address |
| `ZRS_REGISTRATIONS_PER_IP` | `10` | bridges registered per day, per client address |
| `ZRS_CONNECTIONS_PER_HOST` | `32` | WebSocket connections per host, besides its bridge's own |
| `ZRS_ABANDONED_DAYS` | `30` | days without its bridge connecting before a host counts as abandoned |
| `ZRS_MAX_ABANDONED_HOSTS` | `1000` | abandoned hosts kept |
| `ZRS_TRUST_PROXY` | off | whether client addresses come from `X-Forwarded-For` |

- **Sizes** are in bytes, or with a suffix: `512K`, `1M`, `20G` (powers of 1024; `1.5M` and
  `1MiB` work too).
- **`off`** turns a limit off. `0` means zero: `ZRS_MAX_ABANDONED_HOSTS=0` deletes every abandoned
  host, and `ZRS_REGISTRATIONS_PER_IP=0` closes registration.
- **Days and months are UTC.** They start at 00:00 UTC, and months on the 1st.

## Client addresses

The per-address limits count by **client address**:

- an **IPv4 address**, as is: `203.0.113.9`
- an **IPv6 /64**: `2001:db8:1:2::/64` for any address in it. One subscriber usually gets a whole
  /64, so counting single IPv6 addresses would give each user billions of allowances.
- IPv4-mapped IPv6 (`::ffff:203.0.113.9`) counts as the IPv4 address.

The address is the TCP connection's peer. `X-Forwarded-For` is **ignored** unless
`ZRS_TRUST_PROXY=1`, because any client can send it to pose as other addresses. Set it only when
the server is behind a reverse proxy that sets the header itself.

The same addresses are used by the older pairing limit (wrong codes per address, below).

Several users behind one NAT, such as an office or a carrier-grade NAT, share an address and its
allowance. Someone with many addresses gets more. A per-address limit can't do better than that;
the totals are what bound the server.

## Relay bandwidth

### Why the relay is what costs

Most connections go direct after the [hole punch](hole-punch/index.html): device and bridge then
talk over their own TCP connection, and the server carries nothing. The **relay** carries a pair's
traffic when punching fails (symmetric NATs, strict firewalls), and always for the Pebble. Every
relayed byte comes in to the server and goes out again, and cloud providers bill the **egress**.
The VM's budget is **1 GiB a month** of relayed traffic.

### What's counted

- Each `relay` message a client sends on its WebSocket, by its size as received (the JSON text,
  with its base64 payload).
- It's charged to the **sender's** address, and to the totals. A bridge relaying to its device is
  charged to the bridge's address; the device's answers, to the device's.
- **Not counted:** direct paths, the rendezvous port, HTTP requests, other WebSocket messages
  (`punch.start`, `devices.list`, ...), WebSocket, TCP and TLS overhead, push notifications, ssh,
  and the VM's own traffic (package updates). These all add to the real egress. If the budget is
  a hard ceiling, such as a free tier, leave room for them: `ZRS_RELAY_MONTHLY_TOTAL=800M`.

### Rates: the sender is slowed, nothing is dropped

`ZRS_RELAY_RATE_PER_IP` and `ZRS_RELAY_RATE_TOTAL` are token buckets that hold one second's
worth. A message that takes a bucket below zero is still relayed, but the server then **stops
reading from the sender's connection** for as long as the deficit takes to refill, at most 10
seconds (so its heartbeat isn't missed). Meanwhile, what the sender writes waits in TCP's buffers,
and TCP slows the sender down. Nothing is lost, and the end-to-end session doesn't notice
anything but a slower link.

Messages that arrived together with the one that went over the rate (in the same TCP read) are
still relayed; the pause starts with the next read. So short bursts can pass the rate, and a
sustained stream keeps to it.

### Budgets: relaying stops until the next day or month

There are three budgets, checked in this order:

1. `ZRS_RELAY_DAILY_PER_IP`: the sender's address, today
2. `ZRS_RELAY_DAILY_TOTAL`: everyone, today
3. `ZRS_RELAY_MONTHLY_TOTAL`: everyone, this month

A message that would go over any of them is **dropped**, and isn't counted. The sender gets one
message per connection:

```json
{"t": "error", "error": "the relay's daily limit is reached: until tomorrow (UTC), only direct connections work"}
```

(or "monthly ... until next month"). The bridge writes it to its log; the apps ignore it. The
server logs `relay refused for <role> <id>: <whose> limit is reached`.

What still works when a budget is used up:

- **Direct connections already made** carry on: they don't touch the server.
- **New sessions can still be made, and punch.** A session starts with a handshake that goes
  through the relay (`{hs: "init"}`, then `{hs: "resp"}`), and the hole punch needs its keys. So
  each connection may still relay **4 handshake messages of up to 1 KiB** after a budget is used
  up. They aren't counted. A pair whose punch succeeds then works as usual.
- **Pairing, presence, device lists, pushes**: these aren't relayed.

What stops: everything a pair would send through the relay. Pairs that can't punch, and the
Pebble, see the session start, then no answers, until the budget comes back.

### Persistence

The per-address and daily counts are in memory: a restart resets them, which costs at most a day's
budget. The **month's count is saved in the database** (`relay_usage` table, one row per month)
every minute and when the server stops, and read back when it starts. A deploy or restart doesn't
reset it; a crash loses at most the last minute's count.

### How the defaults were chosen

| | Default | Reasoning |
| --- | --- | --- |
| Month, in all | 1 GiB | the VM's egress budget |
| Day, in all | 64 MiB | about twice a day's share of the month (1 GiB / 30 = 34 MiB), so that a busy day can use more, but the month lasts at least 16 days |
| Day, per address | 16 MiB | a quarter of a day's total: four heavy users can't take a day from everyone else. That's about an hour and a half of continuous terminal output |
| Rate, per address | 64 KiB/s | a terminal relays a few KiB/s, a full-screen redraw some tens of KiB |
| Rate, in all | 256 KiB/s | four addresses at their full rate |

With a bigger budget, scale the five together: for 10 GiB a month, `ZRS_RELAY_MONTHLY_TOTAL=10G`,
`ZRS_RELAY_DAILY_TOTAL=640M`, `ZRS_RELAY_DAILY_PER_IP=160M`, and the rates as needed.

## Registrations

`ZRS_REGISTRATIONS_PER_IP` limits `POST /v1/hosts` (what **Zellij Remote: Set up** does the first
time on a machine) per client address per day. Over it, the answer is `429 Too Many Requests`,
and setup fails with "the server said 429". The server logs `registration refused for <address>: <n> today
already`.

Each registration is a row in the database, and an abandoned one lingers until it's pruned (next
section). Ten a day is plenty for one person setting up several machines, or setting one up
again.

The count is in memory: a restart resets it.

A **registration key** (`ZRS_REGISTRATION_KEY`) is something else: it makes a server private, so
that only machines with the key can register at all. A public server leaves it unset.

## Connections per host

`ZRS_CONNECTIONS_PER_HOST` limits the WebSocket connections that belong to one host: its
devices' connections (a device can have more than one, such as the app and its background
service) and its pairing connections (`&purpose=pair`). Over it, the upgrade request is answered
`429 Too Many Requests`, and the client retries with its usual backoff (up to 60 s). The server
logs `connection refused for <role> <id>: host <host id> has <n> already`.

The bridge's own connection isn't counted: a host has one, and a new one replaces the old. So a
reconnecting bridge is never refused, even while its old connection hasn't timed out yet.

A connection that died without closing still counts until the heartbeat drops it (30 to 60 s).

## Abandoned hosts

A host is **abandoned** when its bridge hasn't been connected for `ZRS_ABANDONED_DAYS` days.
The server records when each host's bridge was last connected (`hosts.seen`): when it connects,
when it disconnects, and every hour for the bridges connected then.

At startup and then every hour, the server keeps the `ZRS_MAX_ABANDONED_HOSTS` most recently
seen abandoned hosts and **deletes the rest**, with their devices and pairing codes. Hosts that
aren't abandoned are never deleted, however many there are. The server logs `deleted <n> abandoned
hosts (...)`.

For a deleted host:

- Its bridge gets `401` when it reconnects. It keeps retrying with backoff; running **Zellij
  Remote: Set up** again registers it anew, and its devices have to pair again.
- Its devices get `401` too, and the app shows that it's no longer paired.

So with the defaults, a machine that's been off for over 30 days survives as long as fewer than
1000 abandoned hosts were seen more recently. To never delete anything, set
`ZRS_MAX_ABANDONED_HOSTS=off`.

## Fixed limits

These aren't configurable (constants in `remote/server/src/server.ts` and `store.ts`):

| Limit | Value |
| --- | --- |
| Wrong pairing codes per address | 10 per 10 minutes, then `429` |
| Pairing code lifetime | 5 minutes, single use |
| Bridge's time to answer a pairing request | 60 seconds |
| HTTP request body | 16 KiB |
| WebSocket message | 1 MiB |
| Rendezvous frame | 4 KiB |
| Punch ticket lifetime | 30 seconds, single use |
| Heartbeat | ping every 30 seconds; a peer that doesn't answer is dropped |

## Changing the limits

Edit `/etc/zellij-remote/env` on the server; `remote-server-setup.ps1` writes it with the limits
as comments, at their defaults. Then restart:

```sh
sudo nano /etc/zellij-remote/env        # eg. ZRS_RELAY_MONTHLY_TOTAL=800M
sudo systemctl restart zellij-remote
```

A malformed value (`ZRS_RELAY_RATE_PER_IP=fast`) stops the server from starting; the journal
shows `invalid limit: fast`.

## Watching them

- `.\scripts\remote-server-deploy.ps1 -Status` shows the month's relayed bytes (as last saved),
  each host's last connection, and the configuration.
- `.\scripts\remote-server-deploy.ps1 -Logs` shows the journal, where every refusal is logged:
  `registration refused`, `connection refused`, `relay refused`, `deleted ... abandoned hosts`.
- The provider's billing shows the real egress, overhead included.

## What isn't limited

- **Connections and requests per address.** Someone can open many WebSockets or send many HTTP
  requests (each needs a valid token, except registration, pairing and health). Only the cloud
  provider's protections stand in the way of a flood.
- **Hosts that aren't abandoned.** Real users grow the database without bound, a small row per
  host and per device.
- **Devices per host.** Each needs its own pairing, which needs the host's pairing code, so only
  the host's owner can add them.
- **Push notifications** (when FCM is set up): the bridge sends them at the rate of AI task
  events.
