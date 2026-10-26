import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { connect, type Socket } from "node:net";
import WebSocket from "ws";
import { startServer, socketAddress, type RunningServer } from "../src/server.ts";
import { Pusher } from "../src/push.ts";
import { normalizeCode, parseToken } from "../src/store.ts";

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
  registrationKey?: string,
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
    registrationKey,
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
    assert.deepEqual(tables.map((t: any) => t.name).sort(), ["devices", "hosts", "pairing_codes"]);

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
  }, "sesame");
});
