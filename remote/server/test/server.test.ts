import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { connect, type Socket } from "node:net";
import WebSocket from "ws";
import { startServer, socketAddress, type RunningServer, type Options } from "../src/server.ts";
import { Pusher } from "../src/push.ts";
import { Store, normalizeCode, parseToken } from "../src/store.ts";
import { DEFAULT_LIMITS, DailyCounter, Meter, RelayMeters, addressKey, parseLimit, thisMonth } from "../src/limits.ts";

/** A socket that queues what it receives, so that tests can wait for a type of message. */
class Client {
  socket: WebSocket;
  private queue: any[] = [];
  private waiting: { type: string; resolve: (m: any) => void }[] = [];

  constructor(url: string, token: string, query = "") {
    this.socket = new WebSocket(`${url}/v1/ws?token=${encodeURIComponent(token)}${query}`);
    this.socket.on("message", (data) => {
      const message = JSON.parse(data.toString());
      const index = this.waiting.findIndex((w) => w.type === message.t);
      if (index >= 0) this.waiting.splice(index, 1)[0].resolve(message);
      else this.queue.push(message);
    });
  }

  next(type: string, timeout = 2000): Promise<any> {
    const index = this.queue.findIndex((m) => m.t === type);
    if (index >= 0) return Promise.resolve(this.queue.splice(index, 1)[0]);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`no ${type} message`)), timeout);
      this.waiting.push({
        type,
        resolve: (m) => {
          clearTimeout(timer);
          resolve(m);
        },
      });
    });
  }

  has(type: string) {
    return this.queue.some((m) => m.t === type);
  }

  send(message: object) {
    this.socket.send(JSON.stringify(message));
  }

  close() {
    this.socket.close();
  }
}

async function withServer(
  run: (server: RunningServer, base: string, pushed: { url: string; body: any }[]) => Promise<void>,
  options: Pick<Options, "registrationKey" | "limits"> = {},
) {
  const dir = mkdtempSync(join(tmpdir(), "zellij-remote-test-"));
  const pushed: { url: string; body: any }[] = [];
  const fakeFetch = (async (url: string, init: any) => {
    pushed.push({ url: String(url), body: JSON.parse(init.body) });
    return new Response("{}", { status: 200 });
  }) as unknown as typeof fetch;
  const server = await startServer({
    port: 0,
    host: "127.0.0.1",
    punchPort: 0,
    databasePath: join(dir, "test.db"),
    ...options,
    pusher: new Pusher({ timelineUrl: "https://timeline.test", fetch: fakeFetch }),
    log: () => {},
  });
  try {
    await run(server, `http://127.0.0.1:${server.port}`, pushed);
  } finally {
    await server.close();
    rmSync(dir, { recursive: true, force: true });
  }
}

const post = async (url: string, body: object, headers: Record<string, string> = {}) => {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json", ...headers },
    body: JSON.stringify(body),
  });
  return { status: response.status, body: (await response.json()) as any };
};

const key = (byte: number) => Buffer.alloc(32, byte).toString("base64");

/** Registers a host, connects its bridge, and pairs a device (the bridge accepting). */
async function pairedSetup(base: string, platform = "android") {
  const ws = base.replace("http", "ws");
  const registered = await post(`${base}/v1/hosts`, { name: "desktop" });
  const auth = { authorization: `Bearer ${registered.body.token}` };
  const host = new Client(ws, registered.body.token);
  await host.next("welcome");
  assert.deepEqual((await host.next("devices")).devices, []);
  const { body: code } = await post(`${base}/v1/hosts/me/pair-codes`, {}, auth);
  const pairing = post(`${base}/v1/pair`, {
    code_id: code.code_id.toLowerCase(),
    name: "Pixel",
    platform,
    device_public: key(1),
    device_proof: key(2),
    push: { kind: "pebble_timeline", token: "timeline-token" },
  });
  const request = await host.next("pair.request");
  host.send({ t: "pair.accept", req: request.req, host_public: key(3), host_proof: key(4) });
  const paired = await pairing;
  return { ws, registered, auth, host, request, paired };
}

test("addresses and codes are formatted and parsed", () => {
  assert.deepEqual(parseToken("h.abc.def"), { role: "host", id: "abc", secret: "def" });
  assert.equal(parseToken("x.abc.def"), null);
  assert.equal(normalizeCode("abcd-ef 23"), "ABCDEF23");
  assert.equal(socketAddress("::ffff:10.0.0.2", 5000), "10.0.0.2:5000");
  assert.equal(socketAddress("::1", 5000), "[::1]:5000");
  assert.equal(socketAddress("1.2.3.4", 1), "1.2.3.4:1");
  assert.equal(socketAddress(undefined, 1), null);
});

test("pairing goes through the bridge, which has the secret", async () => {
  await withServer(async (_server, base) => {
    const { host, request, paired, auth } = await pairedSetup(base);
    // the bridge sees what the device sent, to check its proof
    assert.equal(request.device_public, key(1));
    assert.equal(request.device_proof, key(2));
    assert.equal(request.name, "Pixel");
    // the device gets the bridge's key and proof back
    assert.equal(paired.status, 200, JSON.stringify(paired.body));
    assert.equal(paired.body.device_id, request.device_id);
    assert.equal(paired.body.host_public, key(3));
    assert.equal(paired.body.host_proof, key(4));
    assert.equal((await host.next("devices")).devices[0].name, "Pixel");

    // a code is used once; a refused proof is a failure
    const { body: code } = await post(`${base}/v1/hosts/me/pair-codes`, {}, auth);
    const refused = post(`${base}/v1/pair`, { code_id: code.code_id, platform: "ios", device_public: key(5), device_proof: key(6) });
    const second = await host.next("pair.request");
    host.send({ t: "pair.reject", req: second.req, error: "wrong code" });
    assert.equal((await refused).status, 403);
    const again = await post(`${base}/v1/pair`, { code_id: code.code_id, platform: "ios", device_public: key(5), device_proof: key(6) });
    assert.equal(again.status, 403);
    // malformed keys are refused before anything else
    const malformed = await post(`${base}/v1/pair`, { code_id: "X", platform: "ios", device_public: "abc", device_proof: key(6) });
    assert.equal(malformed.status, 400);
    host.close();
  });
});

test("a pairing connection of the bridge answers too, without taking over", async () => {
  await withServer(async (_server, base) => {
    const ws = base.replace("http", "ws");
    const registered = await post(`${base}/v1/hosts`, { name: "desktop" });
    const auth = { authorization: `Bearer ${registered.body.token}` };
    const bridge = new Client(ws, registered.body.token);
    await bridge.next("welcome");
    const pairer = new Client(ws, registered.body.token, "&purpose=pair");
    await pairer.next("welcome");
    const { body: code } = await post(`${base}/v1/hosts/me/pair-codes`, {}, auth);
    const pairing = post(`${base}/v1/pair`, { code_id: code.code_id, platform: "pebble", device_public: key(1), device_proof: key(2) });
    // both get the request; the pairer (which made the code) answers
    await bridge.next("pair.request");
    const request = await pairer.next("pair.request");
    pairer.send({ t: "pair.accept", req: request.req, host_public: key(3), host_proof: key(4) });
    assert.equal((await pairing).status, 200);
    // the bridge's connection is still the one devices reach
    assert.equal(bridge.socket.readyState, WebSocket.OPEN);
    bridge.close();
    pairer.close();
  });
});

test("frames are relayed as they are, and only between a bridge and its devices", async () => {
  await withServer(async (server, base, pushed) => {
    const { ws, host, paired } = await pairedSetup(base);
    const device = new Client(ws, paired.body.token);
    const welcome = await device.next("welcome");
    assert.equal(welcome.host.online, true);
    assert.equal(welcome.punch_port, server.punchPort);
    assert.equal((await host.next("device.online")).device_id, paired.body.device_id);

    device.send({ t: "relay", hs: "init", e: key(9), extra: "dropped" });
    assert.deepEqual(await host.next("relay"), { t: "relay", hs: "init", e: key(9), from: paired.body.device_id });
    host.send({ t: "relay", to: paired.body.device_id, hs: "resp", e: key(8), c: "Y29uZmlybQ==" });
    assert.deepEqual(await device.next("relay"), { t: "relay", hs: "resp", e: key(8), c: "Y29uZmlybQ==" });
    device.send({ t: "relay", d: "c2VhbGVk" });
    assert.equal((await host.next("relay")).d, "c2VhbGVk");

    // notifications are pushed, not forwarded or kept: devices get them end-to-end encrypted
    host.send({ t: "notify", notification: { id: "n1", title: "AI task done", body: "Fix it", kind: "done", task_id: "1" } });
    await new Promise((resolve) => setTimeout(resolve, 50));
    assert.equal(pushed.length, 1);
    assert.equal(pushed[0].body.layout.title, "AI task done");
    assert.equal(device.has("notify"), false);
    const tables = (server.store as any).db.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").all();
    assert.deepEqual(tables.map((t: any) => t.name).sort(), ["devices", "hosts", "pairing_codes", "relay_usage"]);

    // another host cannot reach the device
    const other = await post(`${base}/v1/hosts`, { name: "other" });
    const intruder = new Client(ws, other.body.token);
    await intruder.next("welcome");
    intruder.send({ t: "relay", to: paired.body.device_id, d: "aW50cnVkZXI=" });
    host.send({ t: "relay", to: paired.body.device_id, d: "b3du" });
    assert.equal((await device.next("relay")).d, "b3du");

    // the host goes away
    host.close();
    assert.equal((await device.next("presence")).online, false);
    device.close();
    intruder.close();
  });
});

/** A rendezvous connection: sends a frame, resolves with the first frame back. */
function rendezvous(port: number, frame: object): { socket: Socket; reply: Promise<any> } {
  const socket = connect(port, "127.0.0.1");
  const reply = new Promise<any>((resolve, reject) => {
    let buffer = Buffer.alloc(0);
    socket.on("data", (chunk: Buffer) => {
      buffer = Buffer.concat([buffer, chunk]);
      if (buffer.length >= 4 && buffer.length >= 4 + buffer.readUInt32BE(0)) {
        resolve(JSON.parse(buffer.subarray(4, 4 + buffer.readUInt32BE(0)).toString()));
      }
    });
    socket.on("error", reject);
  });
  socket.on("connect", () => {
    const body = Buffer.from(JSON.stringify(frame));
    const length = Buffer.alloc(4);
    length.writeUInt32BE(body.length);
    socket.write(Buffer.concat([length, body]));
  });
  return { socket, reply };
}

test("the rendezvous port tells each side the address the other's NAT gave it", async () => {
  await withServer(async (server, base) => {
    const { ws, host, paired } = await pairedSetup(base);
    const device = new Client(ws, paired.body.token);
    await device.next("welcome");
    device.send({ t: "punch.start" });
    const ticket = await device.next("punch.ticket");
    assert.equal(ticket.port, server.punchPort);

    const fromDevice = rendezvous(server.punchPort!, { ticket: ticket.ticket, local: "192.168.1.5:40000" });
    const punch = await host.next("punch");
    assert.equal(punch.punch_id, ticket.punch_id);
    assert.equal(punch.device_id, paired.body.device_id);
    assert.equal(punch.peer.local, "192.168.1.5:40000");
    await new Promise<void>((resolve) => fromDevice.socket.once("ready", () => resolve()).emit("ready"));
    assert.equal(punch.peer.public, `127.0.0.1:${fromDevice.socket.localPort}`);

    const fromHost = rendezvous(server.punchPort!, { ticket: punch.ticket, local: "10.0.0.7:50000" });
    const [toDevice, toHost] = await Promise.all([fromDevice.reply, fromHost.reply]);
    assert.equal(toDevice.peer.public, `127.0.0.1:${fromHost.socket.localPort}`);
    assert.equal(toDevice.peer.local, "10.0.0.7:50000");
    assert.deepEqual(toHost.peer, punch.peer);

    // tickets work once
    const reused = rendezvous(server.punchPort!, { ticket: ticket.ticket, local: null });
    assert.match((await reused.reply).error, /ticket/);

    // the status (on loopback only) shows the bridge, its device, and the punch
    const status = (await (await fetch(`${base}/v1/admin/status`)).json()) as any;
    assert.equal(status.bridges.length, 1);
    assert.equal(status.bridges[0].name, "desktop");
    assert.match(status.bridges[0].address, /^127\.0\.0\.1:\d+$/);
    assert.equal(status.bridges[0].punches, 1);
    const listed = status.bridges[0].devices.find((d: any) => d.id === paired.body.device_id);
    assert.equal(listed.connections.length, 1);
    assert.equal(status.punches[0].id, ticket.punch_id);
    assert.equal(status.punches[0].outcome, "exchanged");
    assert.equal(status.punches[0].host.local, "10.0.0.7:50000");
    const proxied = await fetch(`${base}/v1/admin/status`, { headers: { "x-forwarded-for": "1.2.3.4" } });
    assert.equal(proxied.status, 404);
    for (const socket of [fromDevice.socket, fromHost.socket, reused.socket]) socket.destroy();
    host.close();
    device.close();
  });
});

test("the bridge's command line manages devices over HTTP", async () => {
  await withServer(async (_server, base) => {
    const { auth, paired, host } = await pairedSetup(base, "pebble");
    const list = await (await fetch(`${base}/v1/hosts/me/devices`, { headers: auth })).json();
    assert.equal(list.devices[0].platform, "pebble");
    const asDevice = await fetch(`${base}/v1/hosts/me/devices`, { headers: { authorization: `Bearer ${paired.body.token}` } });
    assert.equal(asDevice.status, 401);
    const revoked = await fetch(`${base}/v1/hosts/me/devices/${paired.body.device_id}`, { method: "DELETE", headers: auth });
    assert.deepEqual((await revoked.json()).devices, []);
    host.close();
  });
});

test("registration can need a key, and wrong codes are limited", async () => {
  await withServer(async (_server, base) => {
    assert.equal((await post(`${base}/v1/hosts`, { name: "x" })).status, 401);
    assert.equal((await post(`${base}/v1/hosts`, { name: "x" }, { "x-registration-key": "sesame" })).status, 200);
    const attempt = { code_id: "AAAAAAAA", platform: "ios", device_public: key(1), device_proof: key(2) };
    for (let i = 0; i < 10; i++) {
      assert.equal((await post(`${base}/v1/pair`, attempt)).status, 403);
    }
    assert.equal((await post(`${base}/v1/pair`, attempt)).status, 429);
  }, { registrationKey: "sesame" });
});

test("limits count by address, in bytes over a second and over a day", () => {
  assert.equal(addressKey("::ffff:203.0.113.9"), "203.0.113.9");
  assert.equal(addressKey("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::/64");
  assert.equal(addressKey("2001:db8::1"), "2001:db8:0:0::/64");
  assert.equal(addressKey("::1"), "0:0:0:0::/64");
  assert.equal(parseLimit("512K", 0), 512 * 1024);
  assert.equal(parseLimit("20G", 0), 20 * 1024 ** 3);
  assert.equal(parseLimit("1.5MiB", 0), 1.5 * 1024 ** 2);
  assert.equal(parseLimit("off", 0), Infinity);
  assert.equal(parseLimit(undefined, 7), 7);
  assert.throws(() => parseLimit("lots", 0));

  // 1000 bytes a second, 3000 a day
  const start = Date.UTC(2026, 9, 26, 12);
  const meter = new Meter(1000, 3000, start);
  assert.equal(meter.take(1000, start), 0);
  assert.equal(meter.take(500, start), 500);
  assert.equal(meter.take(500, start + 1000), 0);
  assert.equal(meter.allows(1001, start + 2000), false);
  assert.equal(meter.allows(1000, start + 2000), true);
  assert.equal(meter.allows(2000, start + 86_400_000), true);

  const counter = new DailyCounter(2);
  assert.equal(counter.take("a", start), true);
  assert.equal(counter.take("a", start), true);
  assert.equal(counter.take("a", start), false);
  assert.equal(counter.take("b", start), true);
  assert.equal(counter.take("a", start + 86_400_000), true);
});

test("registrations are limited per address", async () => {
  await withServer(async (_server, base) => {
    assert.equal((await post(`${base}/v1/hosts`, { name: "a" })).status, 200);
    assert.equal((await post(`${base}/v1/hosts`, { name: "b" })).status, 200);
    // (X-Forwarded-For isn't trusted without a proxy)
    assert.equal((await post(`${base}/v1/hosts`, { name: "c" }, { "x-forwarded-for": "198.51.100.1" })).status, 429);
  }, { limits: { registrationsPerAddress: 2 } });
});

test("connections are limited per host, besides its bridge's", async () => {
  await withServer(async (_server, base) => {
    const { ws, host, paired, registered } = await pairedSetup(base);
    const first = new Client(ws, paired.body.token);
    await first.next("welcome");
    const second = new WebSocket(`${ws}/v1/ws?token=${encodeURIComponent(paired.body.token)}`);
    const status = await new Promise<number>((resolve) => second.on("unexpected-response", (_request, response) => resolve(response.statusCode!)));
    assert.equal(status, 429);
    // the bridge reconnecting replaces itself, and isn't refused
    const bridge = new Client(ws, registered.body.token);
    await bridge.next("welcome");
    // when one goes, another can come
    first.close();
    await new Promise((resolve) => setTimeout(resolve, 100));
    const third = new Client(ws, paired.body.token);
    await third.next("welcome");
    for (const client of [third, bridge, host]) client.close();
  }, { limits: { connectionsPerHost: 1 } });
});

test("the relay keeps to its rate by pausing the sender, and stops at the daily budget", async () => {
  await withServer(async (_server, base) => {
    const { ws, host, paired } = await pairedSetup(base);
    const device = new Client(ws, paired.body.token);
    await device.next("welcome");
    const frame = (n: number) => ({ t: "relay", d: "A".repeat(n) });
    // 2000 bytes a second: after the first message, the sender is paused for its excess (what it
    // sends meanwhile waits in TCP's buffers)
    device.send(frame(3000));
    await host.next("relay");
    const started = Date.now();
    device.send(frame(100));
    await host.next("relay", 4000);
    assert.ok(Date.now() - started >= 400, `relayed after ${Date.now() - started} ms`);
    // 6000 bytes a day from this address: the next big one is dropped, and the sender told
    device.send(frame(3000));
    assert.match((await device.next("error")).error, /daily limit/);
    assert.equal(host.has("relay"), false);
    host.close();
    device.close();
  }, { limits: { relayRatePerAddress: 2000, relayDailyPerAddress: 6000 } });
});

test("the relay has a budget for the month, which restarts don't reset", async () => {
  const start = Date.UTC(2026, 9, 31, 23);
  const meters = new RelayMeters({ ...DEFAULT_LIMITS, relayMonthlyTotal: 5000 }, start);
  assert.deepEqual(meters.charge("a", 3000, start), { wait: 0 });
  assert.deepEqual(meters.charge("b", 3000, start), { refused: "month" });
  assert.deepEqual(meters.charge("b", 2000, start), { wait: 0 });
  // a new month (and a new day)
  assert.deepEqual(meters.charge("b", 3000, Date.UTC(2026, 10, 1, 0, 30)), { wait: 0 });
  assert.equal(meters.month, "2026-11");
  assert.equal(meters.monthUsed, 3000);

  const dir = mkdtempSync(join(tmpdir(), "zellij-remote-test-"));
  const options = {
    port: 0,
    host: "127.0.0.1",
    databasePath: join(dir, "test.db"),
    limits: { relayMonthlyTotal: 2500 },
    log: () => {},
  };
  try {
    let server = await startServer(options);
    let base = `http://127.0.0.1:${server.port}`;
    let { ws, host, paired } = await pairedSetup(base);
    let device = new Client(ws, paired.body.token);
    await device.next("welcome");
    device.send({ t: "relay", d: "A".repeat(2000) });
    await host.next("relay");
    host.close();
    device.close();
    await server.close();

    // after a restart, 2000 of the 2500 are still used
    server = await startServer(options);
    base = `http://127.0.0.1:${server.port}`;
    assert.equal(server.store.relayUsage(thisMonth()) > 2000, true);
    ({ ws, host, paired } = await pairedSetup(base));
    device = new Client(ws, paired.body.token);
    await device.next("welcome");
    device.send({ t: "relay", d: "A".repeat(1000) });
    assert.match((await device.next("error")).error, /monthly limit/);
    // a new session's handshake still passes, so that it can punch a direct path
    device.send({ t: "relay", hs: "init", e: key(9) });
    assert.equal((await host.next("relay")).hs, "init");
    assert.equal(host.has("relay"), false);
    host.close();
    device.close();
    await server.close();
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("abandoned hosts beyond the limit are deleted, the longest unseen first", () => {
  const dir = mkdtempSync(join(tmpdir(), "zellij-remote-test-"));
  const store = new Store(join(dir, "test.db"));
  try {
    const ids = ["old", "older", "oldest", "recent"].map((name) => store.createHost(name).host.id);
    const db = (store as any).db;
    [1000, 900, 800, 5000].forEach((seen, i) => db.prepare("UPDATE hosts SET seen = ? WHERE id = ?").run(seen, ids[i]));
    store.createDevice("d1", ids[2], "phone", "android", null);
    assert.equal(store.pruneAbandonedHosts(2000, 1), 2);
    assert.deepEqual(ids.map((id) => store.getHost(id) !== null), [true, false, false, true]);
    assert.equal(store.getDevice("d1"), null);
    assert.equal(store.pruneAbandonedHosts(2000, Infinity), 0);
  } finally {
    store.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
