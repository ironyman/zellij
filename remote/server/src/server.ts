// The signaling server: pairs devices with bridges, relays their end-to-end encrypted frames when
// they cannot connect directly, brokers TCP hole punching on its rendezvous port (as RustDesk's
// hbbs does), and pushes notifications. It never has the keys: what it relays is opaque, and the
// pairing secret never reaches it. See remote/docs/PROTOCOL.md.

import { createServer, type IncomingMessage, type ServerResponse, type Server as HttpServer } from "node:http";
import { createServer as createTlsServer } from "node:https";
import type { Duplex } from "node:stream";
import { createServer as createTcpServer, type Server as TcpServer, type Socket } from "node:net";
import type { AddressInfo } from "node:net";
import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { WebSocketServer, WebSocket } from "ws";
import { Store, newId, now, type Device, type Notification, type Platform, type Push } from "./store.ts";
import { Pusher } from "./push.ts";
import { DEFAULT_LIMITS, DailyCounter, RelayMeters, addressKey, type Limits } from "./limits.ts";

export interface Options {
  port: number;
  host?: string;
  databasePath: string;
  /** The TCP rendezvous port for hole punching (0: any free port; undefined: no hole punching). */
  punchPort?: number;
  /** HTTPS and WSS, besides plain HTTP on `port`: the certificate chain and key (PEM). */
  tls?: { port: number; cert: string | Buffer; key: string | Buffer };
  /** When set, registering a host needs it (in `X-Registration-Key`). */
  registrationKey?: string;
  /** Limits for a public server (the rest from DEFAULT_LIMITS). */
  limits?: Partial<Limits>;
  /** Take client addresses from X-Forwarded-For: only behind a reverse proxy that sets it, as
   * anyone can send it. */
  trustProxy?: boolean;
  pusher?: Pusher;
  log?: (message: string) => void;
}

const MAX_MESSAGE_BYTES = 1024 * 1024;
const MAX_BODY_BYTES = 16 * 1024;
const HEARTBEAT_MS = 30_000;
/** Wrong pairing codes allowed per address, per window. */
const PAIR_ATTEMPTS = 10;
const PAIR_WINDOW_MS = 10 * 60_000;
/** How long the bridge has to answer a pairing request. */
const PAIR_ANSWER_MS = 60_000;
/** How long punch tickets are good for. */
const PUNCH_TTL_MS = 30_000;
const MAX_PUNCH_FRAME = 4096;
/** How often abandoned hosts are pruned and old counts forgotten. */
const PRUNE_MS = 60 * 60_000;
/** Handshake messages relayed per connection after a relay budget is used up, so that new sessions
 * can still be made, and then punch a direct path; and the size they may have. */
const HANDSHAKES_PAST_BUDGET = 4;
const MAX_HANDSHAKE_BYTES = 1024;
/** How often the month's relayed bytes are saved (and when the server closes). */
const SAVE_USAGE_MS = 60_000;
/** Punches remembered for the status. */
const RECENT_PUNCHES = 50;
const PLATFORMS: Platform[] = ["android", "ios", "pebble"];

interface Peer {
  socket: WebSocket;
  role: "host" | "device";
  id: string;
  hostId: string;
  /** A host's second connection, only for pairing (`zellij --remote pair` while the bridge runs). */
  pairing: boolean;
  alive: boolean;
  /** The client's address, as per-address limits count it. */
  address: string;
  /** Paused to keep to the relay's rate. */
  paused: boolean;
  /** Told that a relay budget is used up. */
  refused: boolean;
  /** Handshake messages relayed past a used-up budget. */
  handshakes: number;
  /** Where it connected from ("1.2.3.4:5"), for the logs and the status. */
  remote: string;
  /** When it connected (ms). */
  since: number;
  /** Relayed bytes it sent, and that were delivered to it. */
  relayedIn: number;
  relayedOut: number;
  /** Punches it took part in. */
  punches: number;
}

/** What became of a punch, as the server sees it. It only brokers the addresses, so "exchanged"
 * means both sides got each other's: whether the direct stream then holds is up to the NATs. */
export interface PunchRecord {
  id: string;
  hostId: string;
  deviceId: string;
  started: number;
  device?: { public: string; local: string | null };
  host?: { public: string; local: string | null };
  /** ms from punch.start until both sides had the addresses. */
  took?: number;
  outcome: "waiting for the device" | "waiting for the bridge" | "exchanged" | "expired" | "host offline" | "device gone";
}

interface Punch {
  id: string;
  deviceId: string;
  hostId: string;
  deviceTicket: string;
  hostTicket: string;
  expires: number;
  deviceSocket?: Socket;
  device?: { public: string; local: string | null };
  record: PunchRecord;
}

interface PendingPairing {
  hostId: string;
  deviceId: string;
  name: string;
  platform: Platform;
  push: Push | null;
  resolve: (answer: { host_public: string; host_proof: string } | { error: string }) => void;
}

export interface RunningServer {
  port: number;
  /** The HTTPS port, when TLS is on. */
  tlsPort: number | null;
  punchPort: number | null;
  store: Store;
  close(): Promise<void>;
}

class HttpError extends Error {
  status: number;
  constructor(status: number, message: string) {
    super(message);
    this.status = status;
  }
}

/** An address as Rust's `SocketAddr` parses it ("1.2.3.4:5", "[::1]:5"). */
export function socketAddress(ip: string | undefined, port: number | undefined): string | null {
  if (!ip || !port) return null;
  const v4 = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/.exec(ip);
  if (v4) return `${v4[1]}:${port}`;
  return ip.includes(":") ? `[${ip}]:${port}` : `${ip}:${port}`;
}

const ticket = () => randomBytes(18).toString("base64url");

/** "1h 2m", "3m 4s", "5s". */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  if (s < 86_400) return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`;
  return `${Math.floor(s / 86_400)}d ${Math.floor((s % 86_400) / 3600)}h`;
}

/** "512 B", "1.5 KiB", "3.2 MiB". */
export function bytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} KiB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MiB`;
  return `${(n / 1024 ** 3).toFixed(2)} GiB`;
}

const LOOPBACK = new Set(["127.0.0.1", "::1", "::ffff:127.0.0.1"]);

/** Compares secrets in constant time: their SHA-256s, so that lengths don't matter either. */
const sameSecret = (given: unknown, expected: string) =>
  typeof given === "string" &&
  timingSafeEqual(createHash("sha256").update(given).digest(), createHash("sha256").update(expected).digest());

export async function startServer(options: Options): Promise<RunningServer> {
  const log = options.log ?? ((message: string) => console.log(`${new Date().toISOString()} ${message}`));
  const store = new Store(options.databasePath);
  const pusher = options.pusher ?? new Pusher({});
  // the main connection of each host, and its pairing connections
  const hosts = new Map<string, Peer>();
  const pairers = new Map<string, Set<Peer>>();
  // a device may be connected more than once (eg. the app and its background service)
  const devices = new Map<string, Set<Peer>>();
  const pairFailures = new Map<string, { count: number; since: number }>();
  const pendingPairings = new Map<string, PendingPairing>();
  const punches = new Map<string, Punch>();
  const recentPunches: PunchRecord[] = [];
  const started = Date.now();
  let punchPort: number | null = null;
  const limits: Limits = { ...DEFAULT_LIMITS, ...options.limits };
  const relayMeters = new RelayMeters(limits);
  relayMeters.monthUsed = store.relayUsage(relayMeters.month);
  let savedUsage = { month: relayMeters.month, bytes: relayMeters.monthUsed };
  const saveUsage = () => {
    const { month, monthUsed: bytes } = relayMeters;
    if (month === savedUsage.month && bytes === savedUsage.bytes) return;
    store.saveRelayUsage(month, bytes);
    savedUsage = { month, bytes };
  };
  const registrations = new DailyCounter(limits.registrationsPerAddress);
  // connections per host that count against its limit: its devices' and its pairing connections
  const connectionCounts = new Map<string, number>();
  const counted = (peer: Pick<Peer, "role" | "pairing">) => peer.role === "device" || peer.pairing;

  const send = (peer: Peer, message: object) => {
    if (peer.socket.readyState === WebSocket.OPEN) peer.socket.send(JSON.stringify(message));
  };
  const sendToDevice = (deviceId: string, message: object) => {
    for (const peer of devices.get(deviceId) ?? []) send(peer, message);
  };
  /** Relays to a peer, counting what it is given. */
  const relayTo = (peer: Peer, message: object) => {
    if (peer.socket.readyState !== WebSocket.OPEN) return;
    const data = JSON.stringify(message);
    peer.relayedOut += data.length;
    peer.socket.send(data);
  };
  const hostName = (hostId: string) => store.getHost(hostId)?.name ?? "?";
  const deviceName = (deviceId: string) => store.getDevice(deviceId)?.name ?? "?";
  const describe = (peer: Peer) =>
    peer.role === "host"
      ? `host ${peer.id} (${hostName(peer.id)})${peer.pairing ? "'s pairing connection" : ""}`
      : `device ${peer.id} (${deviceName(peer.id)}) of host ${peer.hostId}`;
  const sendToDevicesOf = (hostId: string, message: object) => {
    for (const device of store.devicesOf(hostId)) sendToDevice(device.id, message);
  };
  const hostConnections = (hostId: string) => [
    ...(hosts.has(hostId) ? [hosts.get(hostId)!] : []),
    ...(pairers.get(hostId) ?? []),
  ];
  const deviceList = (hostId: string) =>
    store.devicesOf(hostId).map((device) => ({
      id: device.id,
      name: device.name,
      platform: device.platform,
      paired: device.paired,
      seen: device.seen,
      push: device.push?.kind ?? null,
      online: devices.has(device.id),
    }));

  const push = async (hostId: string, notification: Notification) => {
    const results = await pusher.push(hostId, store.devicesOf(hostId), notification);
    for (const result of results) {
      if (result.ok) continue;
      log(`push to ${result.device} failed: ${result.error}`);
      if (result.invalidToken) {
        const device = store.getDevice(result.device);
        if (device?.push) store.dropPushToken(device.push.token);
      }
    }
  };

  // HTTP

  const readJson = (request: IncomingMessage): Promise<any> =>
    new Promise((resolve, reject) => {
      let size = 0;
      const chunks: Buffer[] = [];
      request.on("data", (chunk: Buffer) => {
        size += chunk.length;
        if (size > MAX_BODY_BYTES) {
          reject(new HttpError(413, "body too large"));
          request.destroy();
          return;
        }
        chunks.push(chunk);
      });
      request.on("end", () => {
        if (chunks.length === 0) return resolve({});
        try {
          resolve(JSON.parse(Buffer.concat(chunks).toString("utf8")));
        } catch {
          reject(new HttpError(400, "invalid JSON"));
        }
      });
      request.on("error", reject);
    });

  const bearer = (request: IncomingMessage, url: URL) => {
    const header = request.headers.authorization;
    if (header?.startsWith("Bearer ")) return header.slice(7).trim();
    return url.searchParams.get("token") ?? "";
  };

  const authenticateDevice = (request: IncomingMessage, url: URL): Device => {
    const who = store.authenticate(bearer(request, url));
    if (!who || who.role !== "device") throw new HttpError(401, "unauthorized");
    return store.getDevice(who.id)!;
  };

  const authenticateHost = (request: IncomingMessage, url: URL): string => {
    const who = store.authenticate(bearer(request, url));
    if (!who || who.role !== "host") throw new HttpError(401, "unauthorized");
    return who.id;
  };

  const parsePush = (value: unknown): Push | null => {
    if (value === null || value === undefined) return null;
    const push = value as Push;
    if ((push.kind !== "fcm" && push.kind !== "pebble_timeline") || typeof push.token !== "string" || !push.token) {
      throw new HttpError(400, "invalid push");
    }
    return { kind: push.kind, token: push.token.slice(0, 4096) };
  };

  const text = (value: unknown, max: number, fallback: string) =>
    typeof value === "string" && value.trim() ? value.trim().slice(0, max) : fallback;

  const base64 = (value: unknown, bytes: number) =>
    typeof value === "string" && Buffer.from(value, "base64").length === bytes ? value : null;

  const clientAddress = (request: IncomingMessage) => {
    const forwarded = request.headers["x-forwarded-for"];
    if (options.trustProxy && typeof forwarded === "string" && forwarded) return addressKey(forwarded.split(",")[0].trim());
    return addressKey(request.socket.remoteAddress ?? "?");
  };

  /** A device pairs: the bridge (which has the secret) checks its proof and answers with its key. */
  const pair = async (request: IncomingMessage) => {
    const address = clientAddress(request);
    const failures = pairFailures.get(address);
    const time = Date.now();
    if (failures && time - failures.since < PAIR_WINDOW_MS && failures.count >= PAIR_ATTEMPTS) {
      throw new HttpError(429, "too many attempts, try again later");
    }
    const fail = () => {
      const fresh = !failures || time - failures.since >= PAIR_WINDOW_MS;
      pairFailures.set(address, fresh ? { count: 1, since: time } : { ...failures!, count: failures!.count + 1 });
    };
    const body = await readJson(request);
    const platform = body.platform as Platform;
    if (!PLATFORMS.includes(platform)) throw new HttpError(400, "invalid platform");
    const devicePublic = base64(body.device_public, 32);
    const deviceProof = base64(body.device_proof, 32);
    if (!devicePublic || !deviceProof) throw new HttpError(400, "invalid key or proof");
    const push = parsePush(body.push);
    const hostId = typeof body.code_id === "string" ? store.takePairingCode(body.code_id) : null;
    if (!hostId) {
      fail();
      throw new HttpError(403, "invalid or expired code");
    }
    const connections = hostConnections(hostId);
    if (connections.length === 0) throw new HttpError(503, "the bridge is not connected");
    const deviceId = newId();
    const name = text(body.name, 64, platform);
    const req = randomBytes(9).toString("base64url");
    const answer = await new Promise<{ host_public: string; host_proof: string } | { error: string }>((resolve) => {
      pendingPairings.set(req, { hostId, deviceId, name, platform, push, resolve });
      for (const peer of connections) {
        send(peer, {
          t: "pair.request",
          req,
          code_id: String(body.code_id).toUpperCase(),
          device_id: deviceId,
          name,
          platform,
          device_public: devicePublic,
          device_proof: deviceProof,
        });
      }
      setTimeout(() => resolve({ error: "timeout" }), PAIR_ANSWER_MS).unref();
    });
    pendingPairings.delete(req);
    if ("error" in answer) {
      if (answer.error === "timeout") throw new HttpError(504, "the bridge did not answer");
      fail();
      throw new HttpError(403, "the bridge refused the code");
    }
    const { token } = store.createDevice(deviceId, hostId, name, platform, push);
    const host = store.getHost(hostId)!;
    log(`paired ${platform} device ${deviceId} (${name}) with host ${hostId}`);
    pairFailures.delete(address);
    const hostPeer = hosts.get(hostId);
    if (hostPeer) send(hostPeer, { t: "devices", devices: deviceList(hostId) });
    return {
      device_id: deviceId,
      token,
      host: { id: host.id, name: host.name },
      host_public: answer.host_public,
      host_proof: answer.host_proof,
    };
  };

  const route = async (request: IncomingMessage, url: URL): Promise<object> => {
    const method = request.method ?? "GET";
    const path = url.pathname;
    if (method === "GET" && path === "/v1/health") {
      return { ok: true, fcm: pusher.fcmEnabled, punch_port: punchPort };
    }
    if (method === "GET" && path === "/v1/admin/status") {
      // only from the machine itself (zellij-remote-admin), and never through a proxy, which
      // would make every request look local
      if (!LOOPBACK.has(request.socket.remoteAddress ?? "") || request.headers["x-forwarded-for"]) {
        throw new HttpError(404, "not found");
      }
      return status();
    }
    if (method === "POST" && path === "/v1/hosts") {
      if (options.registrationKey && !sameSecret(request.headers["x-registration-key"], options.registrationKey)) {
        throw new HttpError(401, "registration key required");
      }
      const address = clientAddress(request);
      if (!registrations.take(address)) {
        log(`registration refused for ${address}: ${limits.registrationsPerAddress} today already`);
        throw new HttpError(429, "too many registrations from this address today, try again tomorrow");
      }
      const body = await readJson(request);
      const { host, token } = store.createHost(text(body.name, 64, "zellij"));
      log(`registered host ${host.id} (${host.name})`);
      return { host_id: host.id, token };
    }
    if (method === "POST" && path === "/v1/pair") return pair(request);
    if (method === "POST" && path === "/v1/hosts/me/pair-codes") {
      const { code, expires } = store.createPairingCode(authenticateHost(request, url));
      return { code_id: code, expires };
    }
    if (method === "GET" && path === "/v1/hosts/me/devices") {
      return { devices: deviceList(authenticateHost(request, url)) };
    }
    const revoke = /^\/v1\/hosts\/me\/devices\/([A-Za-z0-9_-]+)$/.exec(path);
    if (method === "DELETE" && revoke) {
      const hostId = authenticateHost(request, url);
      const device = store.getDevice(revoke[1]);
      if (device?.hostId !== hostId) throw new HttpError(404, "no such device");
      unpair(device);
      return { devices: deviceList(hostId) };
    }
    if (method === "PUT" && path === "/v1/devices/me/push") {
      const device = authenticateDevice(request, url);
      store.setPush(device.id, parsePush((await readJson(request)).push));
      return { ok: true };
    }
    if (method === "DELETE" && path === "/v1/devices/me") {
      unpair(authenticateDevice(request, url));
      return { ok: true };
    }
    throw new HttpError(404, "not found");
  };

  const unpair = (device: Device) => {
    store.deleteDevice(device.id);
    for (const peer of devices.get(device.id) ?? []) peer.socket.close(4001, "unpaired");
    devices.delete(device.id);
    const hostPeer = hosts.get(device.hostId);
    if (hostPeer) {
      send(hostPeer, { t: "device.offline", device_id: device.id });
      send(hostPeer, { t: "devices", devices: deviceList(device.hostId) });
    }
    log(`unpaired device ${device.id}`);
  };

  const connection = (peer: Peer) => ({
    address: peer.remote,
    since: peer.since,
    relayed_in: peer.relayedIn,
    relayed_out: peer.relayedOut,
    punches: peer.punches,
  });

  /** Who is connected, and what became of recent punches (GET /v1/admin/status, from loopback). */
  const status = () => ({
    now: Date.now(),
    started,
    punch_port: punchPort,
    relay_month: { month: relayMeters.month, bytes: relayMeters.monthUsed, budget: limits.relayMonthlyTotal },
    bridges: [...hosts.values()].map((peer) => ({
      id: peer.id,
      name: hostName(peer.id),
      ...connection(peer),
      pairing_connections: pairers.get(peer.id)?.size ?? 0,
      devices: store.devicesOf(peer.id).map((device) => ({
        id: device.id,
        name: device.name,
        platform: device.platform,
        seen: device.seen,
        connections: [...(devices.get(device.id) ?? [])].map(connection),
      })),
    })),
    // connected devices whose bridge is not
    orphans: [...devices.entries()].flatMap(([id, set]) => {
      const peers = [...set];
      if (peers.length === 0 || hosts.has(peers[0].hostId)) return [];
      return [{ id, name: deviceName(id), host_id: peers[0].hostId, host_name: hostName(peers[0].hostId), connections: peers.map(connection) }];
    }),
    punches: recentPunches,
  });

  const onRequest = async (request: IncomingMessage, response: ServerResponse) => {
    const url = new URL(request.url ?? "/", "http://localhost");
    response.setHeader("content-type", "application/json");
    // (the Pebble app's settings page)
    response.setHeader("access-control-allow-origin", "*");
    response.setHeader("access-control-allow-headers", "authorization, content-type, x-registration-key");
    response.setHeader("access-control-allow-methods", "GET, POST, PUT, DELETE");
    if (request.method === "OPTIONS") {
      response.writeHead(204).end();
      return;
    }
    try {
      response.end(JSON.stringify(await route(request, url)));
    } catch (e) {
      const status = e instanceof HttpError ? e.status : 500;
      if (status === 500) log(`error on ${request.method} ${url.pathname}: ${e}`);
      response.statusCode = status;
      response.end(JSON.stringify({ error: e instanceof HttpError ? e.message : "internal error" }));
    }
  };

  // WebSocket

  const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_MESSAGE_BYTES });

  const onUpgrade = (request: IncomingMessage, socket: Duplex, head: Buffer) => {
    const url = new URL(request.url ?? "/", "http://localhost");
    if (url.pathname !== "/v1/ws") {
      socket.destroy();
      return;
    }
    const who = store.authenticate(bearer(request, url));
    if (!who) {
      socket.write("HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n");
      socket.destroy();
      return;
    }
    const hostId = who.role === "host" ? who.id : store.getDevice(who.id)?.hostId;
    const pairing = who.role === "host" && url.searchParams.get("purpose") === "pair";
    if (hostId && counted({ role: who.role, pairing }) && (connectionCounts.get(hostId) ?? 0) >= limits.connectionsPerHost) {
      log(`connection refused for ${who.role} ${who.id}: host ${hostId} has ${limits.connectionsPerHost} already`);
      socket.write("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n");
      socket.destroy();
      return;
    }
    const address = clientAddress(request);
    const forwarded = request.headers["x-forwarded-for"];
    const remote =
      options.trustProxy && typeof forwarded === "string" && forwarded
        ? forwarded.split(",")[0].trim()
        : (socketAddress(request.socket.remoteAddress, request.socket.remotePort) ?? "?");
    wss.handleUpgrade(request, socket, head, (ws) => {
      if (!hostId) {
        ws.close(4001, "unpaired");
        return;
      }
      connected({
        socket: ws,
        role: who.role,
        id: who.id,
        hostId,
        pairing,
        alive: true,
        address,
        paused: false,
        refused: false,
        handshakes: 0,
        remote,
        since: Date.now(),
        relayedIn: 0,
        relayedOut: 0,
        punches: 0,
      });
    });
  };

  // the same API on plain HTTP and, when there is a certificate, on HTTPS
  const servers: HttpServer[] = [createServer(onRequest)];
  if (options.tls) {
    servers.push(createTlsServer({ cert: options.tls.cert, key: options.tls.key, minVersion: "TLSv1.2" }, onRequest));
  }
  for (const server of servers) server.on("upgrade", onUpgrade);
  const [http, https] = servers;

  const connected = (peer: Peer) => {
    const host = store.getHost(peer.hostId)!;
    if (counted(peer)) connectionCounts.set(peer.hostId, (connectionCounts.get(peer.hostId) ?? 0) + 1);
    if (peer.role === "host" && peer.pairing) {
      if (!pairers.has(peer.id)) pairers.set(peer.id, new Set());
      pairers.get(peer.id)!.add(peer);
      log(`${describe(peer)} connected from ${peer.remote}`);
      send(peer, { t: "welcome", role: "host", id: peer.id, host: { id: host.id, name: host.name, online: true } });
    } else if (peer.role === "host") {
      // a host's bridge connects once: the newest connection wins
      const replaced = hosts.get(peer.id);
      replaced?.socket.close(4000, "replaced");
      hosts.set(peer.id, peer);
      store.touchHosts([peer.id]);
      log(`${describe(peer)} connected from ${peer.remote}${replaced ? `, replacing its connection from ${replaced.remote}` : ""}`);
      send(peer, {
        t: "welcome",
        role: "host",
        id: peer.id,
        host: { id: host.id, name: host.name, online: true },
        punch_port: punchPort,
      });
      send(peer, { t: "devices", devices: deviceList(peer.id) });
      sendToDevicesOf(peer.id, { t: "presence", online: true });
    } else {
      const firstConnection = !devices.has(peer.id);
      if (firstConnection) devices.set(peer.id, new Set());
      devices.get(peer.id)!.add(peer);
      store.touchDevice(peer.id);
      log(`${describe(peer)} connected from ${peer.remote}${hosts.has(peer.hostId) ? "" : " (its bridge is offline)"}`);
      send(peer, {
        t: "welcome",
        role: "device",
        id: peer.id,
        host: { id: host.id, name: host.name, online: hosts.has(peer.hostId) },
        punch_port: punchPort,
      });
      const hostPeer = hosts.get(peer.hostId);
      if (hostPeer && firstConnection) send(hostPeer, { t: "device.online", device_id: peer.id });
    }

    peer.socket.on("pong", () => {
      peer.alive = true;
    });
    peer.socket.on("message", (data, isBinary) => {
      if (isBinary) return;
      let message: any;
      try {
        message = JSON.parse(data.toString());
      } catch {
        send(peer, { t: "error", error: "invalid JSON" });
        return;
      }
      if (typeof message !== "object" || message === null || typeof message.t !== "string") {
        send(peer, { t: "error", error: "missing type" });
        return;
      }
      if (message.t === "relay") {
        if (!relayAllowed(peer, (data as Buffer).length, typeof message.hs === "string")) return;
        peer.relayedIn += (data as Buffer).length;
      }
      try {
        if (peer.role === "host") fromHost(peer, message);
        else fromDevice(peer, message);
      } catch (e) {
        log(`error handling ${message.t} from ${peer.role} ${peer.id}: ${e}`);
        send(peer, { t: "error", error: "internal error" });
      }
    });
    peer.socket.on("close", (code, reason) => {
      const why = `code ${code}${reason.length ? ` ${reason.toString()}` : ""}`;
      const relayed = peer.relayedIn || peer.relayedOut ? `, relayed ${bytes(peer.relayedIn)} in / ${bytes(peer.relayedOut)} out` : "";
      const punched = peer.punches ? `, ${peer.punches} punch${peer.punches === 1 ? "" : "es"}` : "";
      log(`${describe(peer)} from ${peer.remote} disconnected after ${duration(Date.now() - peer.since)} (${why})${relayed}${punched}`);
      if (counted(peer)) {
        const count = (connectionCounts.get(peer.hostId) ?? 1) - 1;
        if (count > 0) connectionCounts.set(peer.hostId, count);
        else connectionCounts.delete(peer.hostId);
      }
      if (peer.role === "host" && peer.pairing) {
        pairers.get(peer.id)?.delete(peer);
        return;
      }
      if (peer.role === "host") {
        if (hosts.get(peer.id) === peer) {
          hosts.delete(peer.id);
          store.touchHosts([peer.id]);
          sendToDevicesOf(peer.id, { t: "presence", online: false });
        }
        return;
      }
      const peers = devices.get(peer.id);
      peers?.delete(peer);
      if (peers && peers.size === 0) {
        devices.delete(peer.id);
        const hostPeer = hosts.get(peer.hostId);
        if (hostPeer) send(hostPeer, { t: "device.offline", device_id: peer.id });
      }
    });
  };

  /** Charges a relayed message to its sender's address and to the server: over the rate, the sender
   * is paused (TCP slows it down, nothing is dropped); over a daily or the monthly budget, the
   * message is dropped, and only direct connections work until the next day or month (UTC). The
   * few small handshake messages of a new session still pass (uncounted), so that it can punch. */
  const relayAllowed = (peer: Peer, bytes: number, handshake: boolean) => {
    const charge = relayMeters.charge(peer.address, bytes);
    if ("refused" in charge) {
      if (handshake && bytes <= MAX_HANDSHAKE_BYTES && peer.handshakes < HANDSHAKES_PAST_BUDGET) {
        peer.handshakes++;
        return true;
      }
      if (!peer.refused) {
        peer.refused = true;
        const which = { address: `${peer.address}'s daily`, day: "the server's daily", month: "the server's monthly" }[charge.refused];
        log(`relay refused for ${peer.role} ${peer.id}: ${which} limit is reached`);
        const until = charge.refused === "month" ? "next month" : "tomorrow";
        send(peer, { t: "error", error: `the relay's ${charge.refused === "month" ? "monthly" : "daily"} limit is reached: until ${until} (UTC), only direct connections work` });
      }
      return false;
    }
    if (charge.wait > 0 && !peer.paused) {
      peer.paused = true;
      peer.socket.pause();
      setTimeout(() => {
        peer.paused = false;
        peer.socket.resume();
      }, charge.wait).unref();
    }
    return true;
  };

  /** What is relayed: a handshake message or a sealed frame - opaque, only routed. */
  const relayed = (message: any) => {
    const out: Record<string, string> = { t: "relay" };
    for (const key of ["hs", "e", "c", "d"]) {
      if (typeof message[key] === "string") out[key] = message[key];
    }
    return out;
  };

  const fromHost = (peer: Peer, message: any) => {
    switch (message.t) {
      case "relay": {
        if (peer.pairing) return;
        const to = message.to;
        // only to its own devices
        if (typeof to !== "string" || store.getDevice(to)?.hostId !== peer.id) return;
        for (const device of devices.get(to) ?? []) relayTo(device, relayed(message));
        return;
      }
      case "notify": {
        if (peer.pairing) return;
        const n = message.notification ?? {};
        const notification: Notification = {
          id: text(n.id, 128, `${Date.now()}`),
          title: text(n.title, 200, "Zellij"),
          body: text(n.body, 2000, ""),
          kind: text(n.kind, 32, "info"),
          time: now(),
        };
        if (typeof n.task_id === "string") notification.task_id = n.task_id;
        if (typeof n.session_id === "string") notification.session_id = n.session_id;
        void push(peer.id, notification);
        return;
      }
      case "pair.accept":
      case "pair.reject": {
        const pending = typeof message.req === "string" ? pendingPairings.get(message.req) : undefined;
        if (!pending || pending.hostId !== peer.id) return;
        if (message.t === "pair.reject") {
          pending.resolve({ error: text(message.error, 200, "refused") });
          return;
        }
        const hostPublic = base64(message.host_public, 32);
        const hostProof = base64(message.host_proof, 32);
        pending.resolve(hostPublic && hostProof ? { host_public: hostPublic, host_proof: hostProof } : { error: "invalid answer" });
        return;
      }
      case "devices.list":
        send(peer, { t: "devices", devices: deviceList(peer.id) });
        return;
      case "devices.revoke": {
        const device = typeof message.device_id === "string" ? store.getDevice(message.device_id) : null;
        if (device?.hostId === peer.id) unpair(device);
        send(peer, { t: "devices", devices: deviceList(peer.id) });
        return;
      }
      default:
        send(peer, { t: "error", error: `unknown type ${message.t}` });
    }
  };

  const fromDevice = (peer: Peer, message: any) => {
    switch (message.t) {
      case "relay": {
        const hostPeer = hosts.get(peer.hostId);
        if (hostPeer) relayTo(hostPeer, { ...relayed(message), from: peer.id });
        return;
      }
      case "punch.start": {
        const id = randomBytes(9).toString("base64url");
        const record: PunchRecord = { id, hostId: peer.hostId, deviceId: peer.id, started: Date.now(), outcome: "waiting for the device" };
        remember(record);
        peer.punches++;
        if (punchPort === null || !hosts.has(peer.hostId)) {
          record.outcome = "host offline";
          log(`punch ${id}: ${describe(peer)} asked, but ${punchPort === null ? "hole punching is off" : "its bridge is offline"}`);
          send(peer, { t: "punch.error", error: punchPort === null ? "no hole punching" : "host offline" });
          return;
        }
        hosts.get(peer.hostId)!.punches++;
        log(`punch ${id}: ${describe(peer)} asks for a direct connection`);
        const punch: Punch = {
          id,
          deviceId: peer.id,
          hostId: peer.hostId,
          deviceTicket: ticket(),
          hostTicket: ticket(),
          expires: Date.now() + PUNCH_TTL_MS,
          record,
        };
        punches.set(punch.deviceTicket, punch);
        punches.set(punch.hostTicket, punch);
        send(peer, { t: "punch.ticket", punch_id: punch.id, ticket: punch.deviceTicket, port: punchPort });
        return;
      }
      default:
        send(peer, { t: "error", error: `unknown type ${message.t}` });
    }
  };

  // The rendezvous port: length prefixed JSON frames, one from each side - the server sees the
  // address each side's NAT maps its port to, and tells the other.

  const remember = (record: PunchRecord) => {
    recentPunches.unshift(record);
    if (recentPunches.length > RECENT_PUNCHES) recentPunches.length = RECENT_PUNCHES;
  };

  const writeFrame = (socket: Socket, message: object) => {
    const body = Buffer.from(JSON.stringify(message));
    const length = Buffer.alloc(4);
    length.writeUInt32BE(body.length);
    socket.write(Buffer.concat([length, body]));
  };

  const onRendezvous = (socket: Socket, frame: any) => {
    const punch = typeof frame.ticket === "string" ? punches.get(frame.ticket) : undefined;
    if (!punch || punch.expires < Date.now()) {
      const from = socketAddress(socket.remoteAddress, socket.remotePort);
      log(`rendezvous from ${from}: ${punch ? `punch ${punch.id}'s ticket expired` : "unknown or used ticket"}`);
      writeFrame(socket, { error: "invalid or expired ticket" });
      socket.end();
      return;
    }
    punches.delete(frame.ticket);
    const seen = socketAddress(socket.remoteAddress, socket.remotePort);
    const local = typeof frame.local === "string" && frame.local.length <= 64 ? frame.local : null;
    if (!seen) {
      socket.destroy();
      return;
    }
    if (frame.ticket === punch.deviceTicket) {
      punch.deviceSocket = socket;
      punch.device = { public: seen, local };
      punch.record.device = punch.device;
      const hostPeer = hosts.get(punch.hostId);
      log(`punch ${punch.id}: the device is at ${seen} (local ${local ?? "?"})${hostPeer ? ", telling the bridge" : ", but its bridge is offline"}`);
      if (!hostPeer) {
        punch.record.outcome = "host offline";
        writeFrame(socket, { error: "host offline" });
        socket.end();
        return;
      }
      send(hostPeer, {
        t: "punch",
        punch_id: punch.id,
        device_id: punch.deviceId,
        ticket: punch.hostTicket,
        port: punchPort,
        peer: punch.device,
      });
      punch.record.outcome = "waiting for the bridge";
      return;
    }
    // the host's side: each gets the other's addresses
    punch.record.host = { public: seen, local };
    if (!punch.deviceSocket || !punch.device || punch.deviceSocket.destroyed) {
      punch.record.outcome = "device gone";
      log(`punch ${punch.id}: the bridge is at ${seen} (local ${local ?? "?"}), but the device's rendezvous connection is gone`);
      writeFrame(socket, { error: "the device is gone" });
      socket.end();
      return;
    }
    writeFrame(punch.deviceSocket, { peer: { public: seen, local } });
    writeFrame(socket, { peer: punch.device });
    socket.end();
    punch.record.outcome = "exchanged";
    punch.record.took = Date.now() - punch.record.started;
    const ip = (address: string) => address.replace(/:\d+$/, "");
    log(
      `punch ${punch.id}: the bridge is at ${seen} (local ${local ?? "?"}); addresses exchanged after ${punch.record.took} ms` +
        (ip(punch.device.public) === ip(seen) ? " (both behind one public address: they should meet on their local ones)" : ""),
    );
    // (the device keeps its connection while it punches; it is closed for it after a while)
    const deviceSocket = punch.deviceSocket;
    setTimeout(() => deviceSocket.destroy(), PUNCH_TTL_MS).unref();
  };

  let tcp: TcpServer | null = null;
  if (options.punchPort !== undefined) {
    tcp = createTcpServer((socket) => {
      socket.setTimeout(PUNCH_TTL_MS, () => socket.destroy());
      socket.on("error", () => {});
      let buffer = Buffer.alloc(0);
      let handled = false;
      socket.on("data", (chunk: Buffer) => {
        if (handled) return;
        buffer = Buffer.concat([buffer, chunk]);
        if (buffer.length < 4) return;
        const length = buffer.readUInt32BE(0);
        if (length > MAX_PUNCH_FRAME) {
          socket.destroy();
          return;
        }
        if (buffer.length < 4 + length) return;
        handled = true;
        try {
          onRendezvous(socket, JSON.parse(buffer.subarray(4, 4 + length).toString("utf8")));
        } catch {
          socket.destroy();
        }
      });
    });
    await new Promise<void>((resolve) => tcp!.listen(options.punchPort, options.host, resolve));
    punchPort = (tcp.address() as AddressInfo).port;
  }

  const sweep = setInterval(() => {
    const time = Date.now();
    for (const [key, punch] of punches) {
      if (punch.expires >= time) continue;
      punches.delete(key);
      // (each punch is in the map twice, under each ticket: report it once)
      const { record } = punch;
      if (record.outcome === "waiting for the device" || record.outcome === "waiting for the bridge") {
        const who = record.outcome === "waiting for the device" ? "the device" : "the bridge";
        log(`punch ${punch.id} expired: ${who} never reached the rendezvous port ${punchPort}`);
        record.outcome = "expired";
      }
    }
  }, PUNCH_TTL_MS);

  // abandoned hosts beyond the limit, and yesterday's counts
  const prune = () => {
    const time = Date.now();
    relayMeters.sweep(time);
    registrations.sweep(time);
    store.touchHosts(hosts.keys());
    if (limits.abandonedAfterDays === Infinity) return;
    const before = Math.floor(time / 1000) - limits.abandonedAfterDays * 86_400;
    const deleted = store.pruneAbandonedHosts(before, limits.maxAbandonedHosts);
    if (deleted > 0) log(`deleted ${deleted} abandoned hosts (not seen for ${limits.abandonedAfterDays} days, beyond the ${limits.maxAbandonedHosts} kept)`);
  };
  prune();
  const pruning = setInterval(prune, PRUNE_MS);
  const savingUsage = setInterval(saveUsage, SAVE_USAGE_MS);

  const heartbeat = setInterval(() => {
    const peers = [
      ...hosts.values(),
      ...[...pairers.values()].flatMap((set) => [...set]),
      ...[...devices.values()].flatMap((set) => [...set]),
    ];
    for (const peer of peers) {
      if (!peer.alive) {
        peer.socket.terminate();
        continue;
      }
      peer.alive = false;
      peer.socket.ping();
    }
  }, HEARTBEAT_MS);

  await new Promise<void>((resolve) => http.listen(options.port, options.host, resolve));
  const port = (http.address() as AddressInfo).port;
  let tlsPort: number | null = null;
  if (https) {
    await new Promise<void>((resolve) => https.listen(options.tls!.port, options.host, resolve));
    tlsPort = (https.address() as AddressInfo).port;
  }
  log(
    `listening on ${options.host ?? "*"}:${port}` +
      (tlsPort !== null ? `, HTTPS on ${tlsPort}` : "") +
      (punchPort !== null ? `, rendezvous on ${punchPort}` : ", no hole punching") +
      (pusher.fcmEnabled ? " (FCM enabled)" : ""),
  );

  return {
    port,
    tlsPort,
    punchPort,
    store,
    close: async () => {
      clearInterval(heartbeat);
      clearInterval(sweep);
      clearInterval(pruning);
      clearInterval(savingUsage);
      for (const client of wss.clients) client.terminate();
      await new Promise<void>((resolve) => wss.close(() => resolve()));
      for (const server of servers) await new Promise<void>((resolve) => server.close(() => resolve()));
      if (tcp) await new Promise<void>((resolve) => tcp!.close(() => resolve()));
      saveUsage();
      store.close();
    },
  };
}
