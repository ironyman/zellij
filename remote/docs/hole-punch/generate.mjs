// Generates index.html: "The Illustrated Zellij Remote Hole Punch", every byte of a direct
// connection being punched between the mobile app and the bridge, annotated.
//
//   cd remote/pebble && npm install     (once: tweetnacl, the Pebble app's crypto library)
//   node remote/docs/hole-punch/generate.mjs
//
// The cryptography is computed here with tweetnacl (the same primitives as zellij-remote's
// crypto.rs), from the crate's test-vector keys, and checked against crypto.rs's test vectors
// before anything is written. Addresses are documentation ranges (RFC 5737), except the server.

import { createRequire } from "node:module";
import { writeFileSync } from "node:fs";
import { createHash, createHmac } from "node:crypto";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const require = createRequire(join(here, "../../pebble/package.json"));
const nacl = require("tweetnacl");

// ── bytes ─────────────────────────────────────────────────────────────────────────────────────

const hex = (bytes) => Buffer.from(bytes).toString("hex");
const utf8 = (text) => new Uint8Array(Buffer.from(text, "utf8"));
const concat = (...parts) => new Uint8Array(Buffer.concat(parts.map((p) => Buffer.from(p))));
const u16 = (n) => new Uint8Array([(n >> 8) & 255, n & 255]);
const u32 = (n) => new Uint8Array([(n >>> 24) & 255, (n >>> 16) & 255, (n >>> 8) & 255, n & 255]);
const u64le = (n) => {
  const b = Buffer.alloc(8);
  b.writeBigUInt64LE(BigInt(n));
  return new Uint8Array(b);
};
const fill = (byte) => new Uint8Array(32).fill(byte);
const b64url = (bytes) => Buffer.from(bytes).toString("base64url");

// ── the session (crypto.rs, reproduced) ───────────────────────────────────────────────────────

const PROTOCOL = utf8("zellij-remote-v1");
const CONFIRM = utf8("zellij-remote-confirm");
const KIND = { message: 1, fragment: 2, pathHello: 3, pathOk: 4, confirm: 5 };

const pub = (secret) => nacl.scalarMult.base(secret);
const dh = (secret, publicKey) => nacl.scalarMult(secret, publicKey);

// the crate's test-vector keys (crypto::tests::test_vectors)
const s_d = fill(1), s_h = fill(2), e_d = fill(3), e_h = fill(4);
const S_d = pub(s_d), S_h = pub(s_h), E_d = pub(e_d), E_h = pub(e_h);
const ee = dh(e_d, E_h), es = dh(e_d, S_h), se = dh(s_d, E_h), ss = dh(s_d, S_h);
const transcript = concat(PROTOCOL, S_d, S_h, E_d, E_h, ee, es, se, ss);
const keyHash = nacl.hash(transcript);
const k_dh = keyHash.slice(0, 32), k_hd = keyHash.slice(32, 64);

const nonce = (counter) => concat(u64le(counter), new Uint8Array(16));
const seal = (key, counter, kind, payload) => {
  const plain = concat([kind], payload);
  const boxed = nacl.secretbox(plain, nonce(counter), key); // tag (16) ‖ ciphertext
  return { counter, plain, tag: boxed.slice(0, 16), ciphertext: boxed.slice(16), frame: concat(u64le(counter), boxed) };
};

// checked against crypto.rs before anything is written
const expect = (what, actual, wanted) => {
  if (actual !== wanted) throw new Error(`${what}: ${actual} != ${wanted} (crypto.rs test vectors)`);
};
expect("device public", hex(S_d), "a4e09292b651c278b9772c569f5fa9bb13d906b46ab68c9df9dc2b4409f8a209");
expect("k_dh", hex(k_dh), "472438f9eeb0c93e3a23c1d1e4f6eee2335a2c53b29f7b5b39ae99e27a2c74ef");
expect("frame", hex(seal(k_dh, 0, KIND.message, utf8("hello")).frame), "000000000000000078279c8f80ce2878e2d1265341e07462cb5d1c32030c");

// ── the scenario ──────────────────────────────────────────────────────────────────────────────

const SERVER = { ip: "34.27.220.175", port: 8788 };
const DEVICE = { local: ["192.168.1.23", 50114], public: ["203.0.113.45", 61022] }; // phone, café Wi-Fi (NAT A)
const BRIDGE = { local: ["10.0.0.5", 52731], public: ["198.51.100.7", 40215] }; // PC at home (NAT B)
const addr = ([ip, port]) => `${ip}:${port}`;

// ids as the server makes them (randomBytes(...).toString("base64url")), fixed here
const fixed = (n, seed) => Uint8Array.from({ length: n }, (_, i) => (i * 37 + seed * 101 + 13) & 255);
const PUNCH_ID = b64url(fixed(9, 1));
const DEVICE_ID = b64url(fixed(9, 2));
const HOST_ID = b64url(fixed(9, 5));
const DEVICE_TICKET = b64url(fixed(18, 3));
const HOST_TICKET = b64url(fixed(18, 4));

// ── packets ───────────────────────────────────────────────────────────────────────────────────

const ipBytes = (ip) => new Uint8Array(ip.split(".").map(Number));
const checksum = (bytes) => {
  let sum = 0;
  for (let i = 0; i < bytes.length; i += 2) sum += (bytes[i] << 8) + (bytes[i + 1] ?? 0);
  while (sum > 0xffff) sum = (sum & 0xffff) + (sum >> 16);
  return ~sum & 0xffff;
};

const LINUX_OPTIONS = (tsval) => [
  { bytes: [2, 4, 0x05, 0xb4], label: "Option: MSS 1460", note: "Maximum segment size: the biggest TCP payload this side takes in one packet (1500-byte Ethernet MTU − 20 IP − 20 TCP)." },
  { bytes: [4, 2], label: "Option: SACK permitted", note: "Selective acknowledgements may be used." },
  { bytes: concat([8, 10], u32(tsval), u32(0)), label: "Option: timestamps", note: `TSval ${tsval}, TSecr 0. Android (Linux) always sends timestamps in its SYN.` },
  { bytes: [1], label: "Option: NOP", note: "Padding, so the next option starts on a 4-byte boundary." },
  { bytes: [3, 3, 7], label: "Option: window scale 7", note: "The window field is to be multiplied by 2⁷ once the connection is up." },
];
const WINDOWS_OPTIONS = [
  { bytes: [2, 4, 0x05, 0xb4], label: "Option: MSS 1460", note: "Maximum segment size: the biggest TCP payload this side takes in one packet." },
  { bytes: [1], label: "Option: NOP", note: "Padding." },
  { bytes: [3, 3, 8], label: "Option: window scale 8", note: "Windows' SYN: window scale, no timestamps." },
  { bytes: [1, 1], label: "Option: NOP, NOP", note: "Padding." },
  { bytes: [4, 2], label: "Option: SACK permitted", note: "Selective acknowledgements may be used." },
];

// A TCP SYN (or other flags) in an IPv4 packet, as annotated groups.
function packet({ src, dst, id, ttl, seq, ack = 0, flags, window, options, changed = [] }) {
  const optionBytes = concat(...options.map((o) => o.bytes));
  const tcpLength = 20 + optionBytes.length;
  const offsetFlags = ((tcpLength / 4) << 12) | flags;
  const tcpNoSum = concat(u16(src[1]), u16(dst[1]), u32(seq), u32(ack), u16(offsetFlags), u16(window), u16(0), u16(0), optionBytes);
  const pseudo = concat(ipBytes(src[0]), ipBytes(dst[0]), [0, 6], u16(tcpLength));
  const tcpSum = checksum(concat(pseudo, tcpNoSum));
  const total = 20 + tcpLength;
  const ipNoSum = concat([0x45, 0], u16(total), u16(id), [0x40, 0], [ttl, 6], u16(0), ipBytes(src[0]), ipBytes(dst[0]));
  const ipSum = checksum(ipNoSum);
  const flagNames = [[0x02, "SYN"], [0x10, "ACK"], [0x04, "RST"], [0x01, "FIN"], [0x08, "PSH"]]
    .filter(([bit]) => flags & bit).map(([, name]) => name).join(", ");
  const mark = (name) => changed.includes(name);
  return [
    { bytes: [0x45], label: "IP version and header length", note: "4 = IPv4; 5 × 4 = 20 bytes of IP header (no IP options)." },
    { bytes: [0], label: "DSCP / ECN", note: "No traffic class, no congestion notification." },
    { bytes: u16(total), label: "Total length", note: `${total} bytes: 20 IP + ${tcpLength} TCP, no payload (a SYN carries none).` },
    { bytes: u16(id), label: "Identification", note: "Only used to reassemble fragments; this packet won't be fragmented." },
    { bytes: [0x40, 0], label: "Flags, fragment offset", note: "0x4000: Don't Fragment set, offset 0." },
    { bytes: [ttl], label: "Time to live", note: `${ttl}: ${ttl === 64 ? "Linux and Android start at 64" : "Windows starts at 128"}. Each router subtracts one.` },
    { bytes: [6], label: "Protocol", note: "6 = TCP." },
    { bytes: u16(ipSum), label: "Header checksum", note: "One's complement sum of the IP header. A NAT that rewrites an address must recompute it.", changed: mark("ipsum") },
    { bytes: ipBytes(src[0]), label: `Source address ${src[0]}`, note: mark("src") ? "Rewritten by the NAT: this is its public address, not the machine's own." : "The sending machine's own address.", changed: mark("src") },
    { bytes: ipBytes(dst[0]), label: `Destination address ${dst[0]}`, note: mark("dst") ? "Rewritten by the NAT, from its public address to the machine behind it." : "Where the packet is going.", changed: mark("dst") },
    { bytes: u16(src[1]), label: `Source port ${src[1]}`, note: mark("sport") ? "Rewritten by the NAT: the port of its mapping." : "The port the socket was bound to.", changed: mark("sport") },
    { bytes: u16(dst[1]), label: `Destination port ${dst[1]}`, note: mark("dport") ? "Rewritten by the NAT, to the inside machine's port." : "The port being connected to.", changed: mark("dport") },
    { bytes: u32(seq), label: "Sequence number", note: `${seq >>> 0}: the random initial sequence number of this side.` },
    { bytes: u32(ack), label: "Acknowledgement number", note: ack ? `${ack >>> 0}: the other side's sequence number + 1.` : "0: nothing to acknowledge yet." },
    { bytes: u16(offsetFlags), label: `Header length, flags: ${flagNames}`, note: `${tcpLength / 4} × 4 = ${tcpLength} bytes of TCP header; flags ${flagNames}.` },
    { bytes: u16(window), label: "Window", note: `${window} bytes may be sent before an acknowledgement (scaled later by the window scale option).` },
    { bytes: u16(tcpSum), label: "TCP checksum", note: "Over a pseudo-header (both addresses, protocol, length) and the TCP segment. Because it covers the addresses, a NAT recomputes it too.", changed: mark("tcpsum") },
    { bytes: [0, 0], label: "Urgent pointer", note: "Unused." },
    ...options,
  ];
}

const SYN = 0x02, SYNACK = 0x12;

// ── framing ───────────────────────────────────────────────────────────────────────────────────

// A JSON message, as groups: the braces, then one group per top-level field (keys in the order
// the sender writes them), pretty-printed. On the wire it's compact: the bytes are that form.
function jsonGroups(object, notes) {
  const keys = Object.keys(object);
  const compact = JSON.stringify(object);
  let rebuilt = "{";
  const fields = keys.map((key, i) => {
    const comma = i === keys.length - 1 ? "" : ",";
    rebuilt += JSON.stringify(key) + ":" + JSON.stringify(object[key]) + comma;
    const pretty = JSON.stringify(object[key], null, 2).replace(/\n/g, "\n  ");
    return { bytes: utf8(JSON.stringify(key) + ":" + JSON.stringify(object[key]) + comma), text: `  ${JSON.stringify(key)}: ${pretty}${comma}`, label: `"${key}"`, note: notes[key] ?? "" };
  });
  if (rebuilt + "}" !== compact) throw new Error(`json split: ${compact}`);
  return [{ text: "{", plain: true, bytes: utf8("{") }, ...fields, { text: "}", plain: true, bytes: utf8("}") }];
}

const lengthPrefix = (body, what) => ({
  bytes: u32(body.length),
  label: "Length",
  note: `${body.length} bytes of ${what} follow (unsigned 32-bit, big endian: wire::write_frame).`,
});

function frameGroups(sealed, key, keyName, payloadNote) {
  return [
    { bytes: u64le(sealed.counter), label: `Counter ${sealed.counter}`, note: `This sender's frame counter (u64, little endian). It's also the nonce: <code>${hex(nonce(sealed.counter))}</code> (the counter, then 16 zero bytes). The receiver refuses a counter it has already seen.` },
    { bytes: sealed.tag, label: "Poly1305 tag", note: `Authenticates everything after it under <code>${keyName}</code>. One flipped bit anywhere and the frame is refused.` },
    { bytes: sealed.ciphertext, label: "Ciphertext", note: `XSalsa20 encryption of the kind and payload. Decrypted with <code>${keyName}</code> = <code>${hex(key)}</code>:<br><code>${hex(sealed.plain)}</code><br>${payloadNote}` },
  ];
}

// ── the records ───────────────────────────────────────────────────────────────────────────────

const deviceSynOut = { src: DEVICE.local, dst: [SERVER.ip, SERVER.port], id: 0x6c1d, ttl: 64, seq: 0x3b9e8a51, flags: SYN, window: 64240, options: LINUX_OPTIONS(2875103102) };
const deviceSynIn = { ...deviceSynOut, src: DEVICE.public, changed: ["src", "sport", "ipsum", "tcpsum"] };
const bridgeOpening = { src: BRIDGE.local, dst: DEVICE.public, id: 0x52e0, ttl: 128, seq: 0x9a07c3e2, flags: SYN, window: 64240, options: WINDOWS_OPTIONS };
const bridgeOpeningOut = { ...bridgeOpening, src: BRIDGE.public, ttl: 127, changed: ["src", "sport", "ipsum", "tcpsum"] };
const punchSyn = { src: DEVICE.local, dst: BRIDGE.public, id: 0x6c4a, ttl: 64, seq: 0x71d20f8c, flags: SYN, window: 64240, options: LINUX_OPTIONS(2875109644) };
const punchSynArrives = { ...punchSyn, src: DEVICE.public, dst: BRIDGE.local, ttl: 52, changed: ["src", "sport", "dst", "dport", "ipsum", "tcpsum"] };
const punchSynAck = { src: BRIDGE.local, dst: DEVICE.public, id: 0x52e9, ttl: 128, seq: 0x0e5ab471, ack: 0x71d20f8d, flags: SYNACK, window: 65535, options: WINDOWS_OPTIONS };

// setup and pairing
const HOST_TOKEN = `h.${HOST_ID}.${b64url(fixed(32, 7))}`;
const DEVICE_TOKEN = `d.${DEVICE_ID}.${b64url(fixed(32, 8))}`;
const CODE_ID = "7KQ3M9TX";
const PAIR_SECRET = "VHPXW4K2RN8GMZ5T";
const proof = (label, ...parts) => {
  const mac = createHmac("sha512", PAIR_SECRET);
  mac.update(label);
  for (const part of parts) mac.update(part);
  return new Uint8Array(mac.digest().subarray(0, 32));
};
// (crypto.rs's test vector, with its secret)
const vector = createHmac("sha512", "SECRETSECRETSECR").update("zr-pair-device").update(S_d).digest().subarray(0, 32);
expect("pairing proof", hex(vector), "009e783771eebd92689ca9f572ca81ce59d2ef4b11076b55d1571077b437ff01");
const deviceProof = proof("zr-pair-device", S_d);
const hostProof = proof("zr-pair-host", S_h, S_d);
const b64 = (bytes) => Buffer.from(bytes).toString("base64");
const BRIDGE_NAME = "mypc";
const registerAnswer = { host_id: HOST_ID, token: HOST_TOKEN };
const hostWelcome = { t: "welcome", role: "host", id: HOST_ID, host: { id: HOST_ID, name: BRIDGE_NAME, online: true }, punch_port: SERVER.port };
const pairCodeAnswer = { code_id: CODE_ID, expires: 1793131500 };
const pairBody = { code_id: CODE_ID, device_proof: b64(deviceProof), device_public: b64(S_d), name: "Galaxy S24", platform: "android" };
const pairForward = { t: "pair.request", req: b64url(fixed(9, 9)), code_id: CODE_ID, device_id: DEVICE_ID, name: "Galaxy S24", platform: "android", device_public: b64(S_d), device_proof: b64(deviceProof) };
const pairAccept = { host_proof: b64(hostProof), host_public: b64(S_h), req: pairForward.req, t: "pair.accept" };
const pairAnswer = { device_id: DEVICE_ID, token: DEVICE_TOKEN, host: { id: HOST_ID, name: BRIDGE_NAME }, host_public: b64(S_h), host_proof: b64(hostProof) };
const qrLink = `zellij-remote://pair?${new URLSearchParams({ server: `https://${SERVER.ip}:8443`, code: CODE_ID + PAIR_SECRET })}`;

// the WebSocket upgrade (RFC 6455); the accept value is computed from the key, as the server does
const WS_KEY = Buffer.from(fixed(16, 6)).toString("base64");
const WS_ACCEPT = createHash("sha1").update(WS_KEY + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
const upgradeRequest = [
  [`GET /v1/ws?token=${DEVICE_TOKEN} HTTP/1.1`, "Request line", "The WebSocket endpoint, with the device token from pairing in the query. It says which device this is; the server compares its SHA-256 with the one it stored. It authenticates to the server and routes; it decrypts nothing."],
  [`Host: ${SERVER.ip}:8443`, "Host", "The server's address and the HTTPS port."],
  ["Connection: Upgrade", "Connection", "Asks to switch protocols on this connection."],
  ["Upgrade: websocket", "Upgrade", "…to WebSocket."],
  ["Sec-WebSocket-Version: 13", "Version", "The only WebSocket version (RFC 6455)."],
  [`Sec-WebSocket-Key: ${WS_KEY}`, "Key", "16 random bytes, base64. Not a secret: the server must answer with a value derived from it, which proves it understood the WebSocket request."],
  ["", "End of headers", "An empty line."],
];
const upgradeResponse = [
  ["HTTP/1.1 101 Switching Protocols", "Status line", "The token was valid: the connection is a WebSocket from now on. A wrong token gets <code>401 Unauthorized</code> instead."],
  ["Upgrade: websocket", "Upgrade", "Confirms the protocol."],
  ["Connection: Upgrade", "Connection", "Confirms the switch."],
  [`Sec-WebSocket-Accept: ${WS_ACCEPT}`, "Accept", `base64(SHA-1(key ‖ "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")), the fixed GUID from RFC 6455. The client checks it.`],
  ["", "End of headers", "An empty line."],
];
const registerRequest = [
  ["POST /v1/hosts HTTP/1.1", "Request line", "Registering a bridge. If the server has a registration key, it must come in <code>X-Registration-Key</code>; this one has none."],
  [`Host: ${SERVER.ip}:8443`, "Host", "The server."],
  ["Content-Type: application/json", "Content type", "A JSON body follows."],
  ["", "End of headers", "An empty line. The JSON body follows."],
];
const pairCodeRequest = [
  ["POST /v1/hosts/me/pair-codes HTTP/1.1", "Request line", "A new pairing code for this bridge."],
  [`Host: ${SERVER.ip}:8443`, "Host", "The server."],
  [`Authorization: Bearer ${HOST_TOKEN}`, "Authorization", "The host token from registration."],
  ["", "End of headers", "An empty line. No body."],
];
const qrLines = [
  [`${CODE_ID.slice(0, 4)}-${CODE_ID.slice(4)}  ${PAIR_SECRET.match(/..../g).join("-")}`, "The code, as text", "Code id (8 characters) then secret (16), in groups of four. Typed into the app if the camera can't be used."],
  [qrLink, "The QR code's content", "The server and the 24-character code, as a link the app opens."],
];
const pairRequestLines = [
  ["POST /v1/pair HTTP/1.1", "Request line", "Pairing. No token: the device doesn't have one yet."],
  [`Host: ${SERVER.ip}:8443`, "Host", "The server, from the QR code."],
  ["Content-Type: application/json", "Content type", "A JSON body follows."],
  ["", "End of headers", "An empty line."],
];
const textGroups = (lines) => lines.map(([line, label, note]) => ({ bytes: utf8(line), text: line, label, note }));
const lineGroups = (lines) => lines.map(([line, label, note]) => ({ bytes: utf8(line + "\r\n"), text: line === "" ? "␍␊" : line + "  ␍␊", label, note }));
const welcome = { t: "welcome", role: "device", id: DEVICE_ID, host: { id: HOST_ID, name: BRIDGE_NAME, online: true }, punch_port: SERVER.port };
// serde_json writes keys sorted; the server writes them in the order it builds them
const hsInit = { e: Buffer.from(E_d).toString("base64"), hs: "init", t: "relay" };
const hsInitForwarded = { t: "relay", hs: "init", e: hsInit.e, from: DEVICE_ID };
const hsResp = { c: Buffer.from(seal(k_hd, 0, KIND.confirm, CONFIRM).frame).toString("base64"), e: Buffer.from(E_h).toString("base64"), hs: "resp", t: "relay", to: DEVICE_ID };
const hsRespForwarded = { t: "relay", hs: "resp", e: hsResp.e, c: hsResp.c };
const punchStart = { t: "punch.start" };
const punchTicket = { t: "punch.ticket", punch_id: PUNCH_ID, ticket: DEVICE_TICKET, port: SERVER.port };
const deviceHello = { local: addr(DEVICE.local), ticket: DEVICE_TICKET }; // serde_json: keys sorted
const punchToHost = { t: "punch", punch_id: PUNCH_ID, device_id: DEVICE_ID, ticket: HOST_TICKET, port: SERVER.port, peer: { public: addr(DEVICE.public), local: addr(DEVICE.local) } };
const bridgeHello = { local: addr(BRIDGE.local), ticket: HOST_TICKET };
const toDevice = { peer: { public: addr(BRIDGE.public), local: addr(BRIDGE.local) } };
const toBridge = { peer: { public: addr(DEVICE.public), local: addr(DEVICE.local) } };

const confirm = seal(k_hd, 0, KIND.confirm, CONFIRM); // the handshake's (bridge counter 0)
const pathHello = seal(k_dh, 0, KIND.pathHello, utf8(PUNCH_ID));
const pathOk = seal(k_hd, 1, KIND.pathOk, utf8(PUNCH_ID));
// (messages are padded with spaces to 256 bytes or more, as crypto.rs's seal_message does)
const helloJson = JSON.stringify({ t: "hello" });
const hello = seal(k_dh, 1, KIND.message, utf8(helloJson.padEnd(256, " ")));

const framed = (obj, what) => {
  const body = utf8(JSON.stringify(obj));
  return { body, lengthGroup: lengthPrefix(body, what) };
};
const r4 = framed(deviceHello, "JSON");
const r8 = framed(bridgeHello, "JSON");
const r9 = framed(toDevice, "JSON");
const r10 = framed(toBridge, "JSON");

const natRow = (nat, inside, outside, allows) => ({ nat, inside, outside, allows });

const sections = [
  {
    type: "prose", html: `<h2>Once: setting up the bridge and pairing the phone</h2>
<p>Before anything can connect, two things happen once. The bridge <b>registers</b> with the server, which gives it a host token. Then a phone <b>pairs</b> with the bridge, which gives the phone a device token and gives each side the other's long-term public key. The tokens only authenticate to the server; the keys are what the end-to-end encryption rests on, and the server never has them.</p>`,
  },
  {
    type: "record", id: "register", from: "bridge", to: "server", channel: "HTTPS :8443", title: "Bridge registers (setup)",
    html: `<p>The first time you run <b>Zellij Remote: Set up</b>, the bridge generates its long-term X25519 key pair locally (<code>s_h</code>, which never leaves the machine) and registers a name with the server. The request is HTTPS, checked against the pinned root.</p>`,
    blocks: [
      { caption: "Bridge → server", groups: lineGroups(registerRequest) },
      { caption: "Body", groups: jsonGroups({ name: BRIDGE_NAME }, { name: "The name devices will see: the computer's name." }) },
      { caption: "Server → bridge: 200 OK, body", groups: jsonGroups(registerAnswer, {
        host_id: "The bridge's id on the server: 9 random bytes, base64url.",
        token: `The <b>host token</b>: <code>h.&lt;host id&gt;.&lt;32 random bytes, base64url&gt;</code>. The bridge sends it to authenticate (WebSocket query, or <code>Authorization: Bearer</code>). The server keeps only its SHA-256, so its database can't be used to log in. It decrypts nothing.`,
      }) },
    ],
    after: `<p>The bridge saves the token, the host id and its secret key in <code>remote/bridge.json</code> in the palette's cache folder, and starts running in the background.</p>`,
  },
  {
    type: "record", id: "bridge-ws", from: "bridge", to: "server", channel: "WSS :8443", title: "Bridge connects and stays connected",
    html: `<p>The running bridge opens a WebSocket with its host token (<code>GET /v1/ws?token=h.…</code>, the same upgrade as shown for the device below) and keeps it open, reconnecting with backoff if it drops. This connection is how the server reaches the bridge: relayed frames, pairing requests, and punch requests all arrive on it. While it's up, the bridge is <i>online</i> for its devices.</p>`,
    blocks: [{ caption: "Server → bridge: the first message", groups: jsonGroups(hostWelcome, {
      t: "The message type.",
      role: "<code>host</code>: this is a bridge's connection. A host has one bridge connection; a newer one replaces it.",
      id: "The host id.",
      host: "The bridge's own id and name.",
      punch_port: "The rendezvous port, which the bridge will need for punches.",
    }) }],
  },
  {
    type: "record", id: "pair-code", from: "bridge", to: "server", channel: "HTTPS :8443", title: "A pairing code",
    html: `<p>The pairing process (<b>Set up</b> or <b>Pair a device</b>) asks the server for a code id, then generates the <b>pairing secret</b> itself: 16 characters from <code>23456789ABCDEFGHJKMNPQRSTVWXYZ</code>, about 78 bits. The secret is never sent to the server: it only appears on your screen and in the QR code.</p>`,
    blocks: [
      { caption: "Bridge → server", groups: lineGroups(pairCodeRequest) },
      { caption: "Server → bridge: 200 OK, body", groups: jsonGroups(pairCodeAnswer, {
        code_id: "8 characters from the same alphabet. It names this pairing on the server. Single use.",
        expires: "Unix time, 5 minutes from now.",
      }) },
      { caption: "Shown on screen and in the QR code (the secret never goes to the server)", groups: textGroups(qrLines) },
    ],
    after: `<p>It also opens a second WebSocket (<code>&amp;purpose=pair</code>) that only receives pairing requests, so the running bridge's connection isn't replaced.</p>`,
  },
  {
    type: "record", id: "pair-request", from: "device", to: "server", channel: "HTTPS :8443", title: "Device pairs",
    html: `<p>The app scans the QR code, splits the code into id and secret, and generates its own long-term key pair (<code>s_d</code>). It sends its public key with a proof that it knows the secret, but not the secret itself. This request needs no token: the code id is what identifies the bridge.</p>`,
    blocks: [
      { caption: "Device → server", groups: lineGroups(pairRequestLines) },
      { caption: "Body (serde_json: keys sorted)", groups: jsonGroups(pairBody, {
        code_id: "The first 8 characters of the code. The server uses it up at once, whatever happens next; wrong codes are rate limited per address.",
        device_proof: `HMAC-SHA512(key = secret, "zr-pair-device" ‖ device_public), first 32 bytes, base64: <code>${hex(deviceProof)}</code>. Only someone who saw the secret can make it, for this key.`,
        device_public: `The device's long-term public key <code>S_d</code>: <code>${hex(S_d)}</code>.`,
        name: "Shown in the bridge's device list.",
        platform: "<code>android</code>, <code>ios</code> or <code>pebble</code>.",
      }) },
    ],
  },
  {
    type: "record", id: "pair-forward", from: "server", to: "bridge", channel: "WSS (pairing connection)", title: "Server asks the bridge",
    html: `<p>The server looks the code id up, finds the bridge, makes a device id, and passes the request to the bridge's pairing connection. It waits up to 60 seconds for an answer.</p>`,
    blocks: [{ groups: jsonGroups(pairForward, {
      t: "The message type.",
      req: "Which pending request this is, for the answer.",
      code_id: "The code id, so the pairing process knows it's its own.",
      device_id: "The id the device will have.",
      name: "From the device.",
      platform: "From the device.",
      device_public: "From the device, unchanged.",
      device_proof: "From the device, unchanged.",
    }) }],
  },
  {
    type: "record", id: "pair-accept", from: "bridge", to: "server", channel: "WSS (pairing connection)", title: "Bridge checks the proof and answers with its own",
    html: `<p>The bridge recomputes <code>device_proof</code> with the secret it generated and compares in constant time. If it matches, this key really comes from whoever saw the code. It saves the device's public key in <code>remote/devices.json</code> and answers with its own public key and a proof over <b>both</b> keys.</p>`,
    blocks: [{ caption: "Bridge → server (serde_json: keys sorted)", groups: jsonGroups(pairAccept, {
      host_proof: `HMAC-SHA512(key = secret, "zr-pair-host" ‖ host_public ‖ device_public), first 32 bytes: <code>${hex(hostProof)}</code>. Covering the device's key too binds the answer to this request.`,
      host_public: `The bridge's long-term public key <code>S_h</code>: <code>${hex(S_h)}</code>.`,
      req: "The request it answers.",
      t: "<code>pair.accept</code>. With a wrong proof it would send <code>pair.reject</code>, and the code would be used up.",
    }) }],
  },
  {
    type: "record", id: "pair-answer", from: "server", to: "device", channel: "HTTPS :8443", title: "Device gets its token",
    html: `<p>The server creates the device and its <b>device token</b>, and answers the device's request with it and the bridge's key and proof. The device recomputes <code>host_proof</code>; only if it matches does it keep the pairing. A server that swapped in its own keys couldn't have made either proof without the secret.</p>`,
    blocks: [{ caption: "Server → device: 200 OK, body", groups: jsonGroups(pairAnswer, {
      device_id: "The device's id.",
      token: `The <b>device token</b>: <code>d.&lt;device id&gt;.&lt;32 random bytes&gt;</code>. Like the host token, it only authenticates to the server, which keeps its SHA-256. This is the token the device connects with from now on.`,
      host: "The bridge's id and name.",
      host_public: "The bridge's public key, from <code>pair.accept</code>.",
      host_proof: "The bridge's proof, from <code>pair.accept</code>.",
    }) }],
    after: `<p>The app stores <code>{server, token, host_public, device_secret}</code> in the phone's secure storage (Android Keystore / iOS Keychain). The pairing secret is forgotten on both sides; it has done its job.</p>`,
  },
  {
    type: "prose", html: `<h2>Before the punch: connecting and the handshake</h2>
<p>A punched connection is claimed with the session keys, so the punch can only start once there's a session. Every time the app connects (it starts, it comes back online, or it lost its connection), it first reaches the server with its device token, then runs the end-to-end handshake with the bridge <b>through the server's relay</b>, and only then asks for a direct path. These are the steps before the punch.</p>`,
  },
  {
    type: "record", id: "ws-open", from: "device", to: "server", channel: "TLS :8443", title: "Device opens the WebSocket",
    html: `<p>The app makes a TLS connection to port 8443 and checks the server's certificate against Zellij Remote's pinned root (not the phone's trust store). Inside TLS it sends an HTTP request asking to switch to the WebSocket protocol, as <code>tokio-tungstenite</code> writes it.</p>`,
    blocks: [{ groups: lineGroups(upgradeRequest) }],
  },
  {
    type: "record", id: "welcome", from: "server", to: "device", channel: "TLS :8443", title: "Server accepts and welcomes it",
    html: `<p>The server checks the token, switches the connection to WebSocket, and sends its first message. From here on, each message is a WebSocket text frame on this connection; this page shows their payloads.</p>`,
    blocks: [
      { caption: "The HTTP answer", groups: lineGroups(upgradeResponse) },
      { caption: "The first WebSocket message", groups: jsonGroups(welcome, {
        t: "The message type.",
        role: "This connection is a device's. The bridge's says <code>host</code>.",
        id: "The device's id, from pairing.",
        host: "The bridge this device is paired with, and whether it's connected right now. If it isn't, the device waits for a <code>presence</code> message before going on.",
        punch_port: "The rendezvous port, or <code>null</code> when the server doesn't do hole punching (then everything is relayed).",
      }) },
    ],
  },
  {
    type: "record", id: "hs-init", from: "device", to: "bridge", channel: "WSS, relayed", title: "Handshake, part 1: the device's ephemeral key",
    html: `<p>The device generates an ephemeral X25519 key pair for this connection and sends the public half to its bridge, through the relay. The server forwards it with the device's id added. It can read this message, but an ephemeral public key is useless to it.</p>`,
    blocks: [
      { caption: "Device → server", groups: jsonGroups(hsInit, {
        e: `The device's ephemeral public key <code>E_d</code>, base64. In hex: <code>${hex(E_d)}</code>.`,
        hs: "Handshake message <code>init</code>.",
        t: "A relay message, for the device's bridge.",
      }) },
      { caption: "Server → bridge", groups: jsonGroups(hsInitForwarded, {
        t: "A relay message.",
        hs: "Unchanged.",
        e: "Unchanged.",
        from: "Added by the server: which device sent it, so the bridge knows whose static key to use.",
      }) },
    ],
  },
  {
    type: "record", id: "hs-resp", from: "bridge", to: "device", channel: "WSS, relayed", title: "Handshake, part 2: the bridge's key and proof",
    html: `<p>The bridge generates its own ephemeral key pair, computes the four Diffie-Hellman results and the session keys (below), and answers with its ephemeral public key and a <b>confirmation</b>: the text <code>zellij-remote-confirm</code> sealed under the bridge-to-device key. Only the real bridge, holding the static key the device learned at pairing, can produce it.</p>`,
    blocks: [
      { caption: "Bridge → server", groups: jsonGroups(hsResp, {
        c: "The confirmation frame, base64. Its bytes are shown below.",
        e: `The bridge's ephemeral public key <code>E_h</code>. In hex: <code>${hex(E_h)}</code>.`,
        hs: "Handshake message <code>resp</code>.",
        t: "A relay message.",
        to: "Which of its devices it's for. The server only forwards to the bridge's own devices.",
      }) },
      { caption: "Server → device", groups: jsonGroups(hsRespForwarded, { t: "A relay message.", hs: "Unchanged.", e: "Unchanged.", c: "Unchanged." }) },
      { caption: "The confirmation c, decoded", groups: frameGroups(confirm, k_hd, "k_hd", `<code>05</code> = Confirm, then <code>zellij-remote-confirm</code> in ASCII. If it opens and says this, the device knows it's talking to its bridge.`) },
    ],
  },
  {
    type: "calc", title: "What the handshake computed",
    html: `<p>Both sides now compute the same two session keys from the four X25519 results (<a href="../ARCHITECTURE.md#key-schedule">key schedule</a>). The device checks the bridge's <code>c</code> with <code>k_hd</code> before it trusts anything. To be reproducible, this page uses the test-vector keys from <code>crypto::tests::test_vectors</code>; real keys are random, and the ephemeral ones are new for every connection.</p>
<pre>device static secret  s_d = ${hex(s_d)}
device static public  S_d = ${hex(S_d)}
bridge static secret  s_h = ${hex(s_h)}
bridge static public  S_h = ${hex(S_h)}
device ephemeral      e_d = ${hex(e_d)}
                      E_d = ${hex(E_d)}
bridge ephemeral      e_h = ${hex(e_h)}
                      E_h = ${hex(E_h)}

ee = X25519(e_d, E_h) = ${hex(ee)}
es = X25519(e_d, S_h) = ${hex(es)}
se = X25519(s_d, E_h) = ${hex(se)}
ss = X25519(s_d, S_h) = ${hex(ss)}

SHA-512("zellij-remote-v1" ‖ S_d ‖ S_h ‖ E_d ‖ E_h ‖ ee ‖ es ‖ se ‖ ss)
  = ${hex(keyHash.slice(0, 32))}
    ${hex(keyHash.slice(32))}

k_dh (device → bridge) = first 32 bytes  = ${hex(k_dh)}
k_hd (bridge → device) = last 32 bytes   = ${hex(k_hd)}</pre>
<p>The bridge has used counter 0 under <code>k_hd</code>, for <code>c</code>; its next frame is counter 1. The device hasn't sealed anything yet, so its first frame will be counter 0.</p>`,
  },
  {
    type: "record", id: "punch-start", from: "device", to: "server", channel: "WSS :8443", title: "Device asks for a punch",
    html: `<p>The session is up, but the device sends nothing on it yet: it <b>holds every message back</b> until a direct path is up or known to be impossible, so that nothing goes through the relay while a direct path may still come. Instead, on the same WebSocket, it asks the server for a punch.</p>`,
    blocks: [{ groups: jsonGroups(punchStart, { t: "The message type. Nothing else is needed: the server knows from the connection's token which device this is and which bridge it's paired with." }) }],
  },
  {
    type: "record", id: "punch-ticket", from: "server", to: "device", channel: "WSS :8443", title: "Server hands out a ticket",
    html: `<p>The server checks that the device's bridge is online and that hole punching is on, then creates a <b>punch</b>: an id, a ticket for each side (18 random bytes each, base64url), and an expiry 30 seconds out. The device gets its ticket; the bridge's comes later.</p>`,
    blocks: [{ groups: jsonGroups(punchTicket, {
      t: "The message type.",
      punch_id: "9 random bytes, base64url. It names this attempt. Later, the device proves on the punched connection that it knows it, sealed with the session keys.",
      ticket: "The device's single-use ticket for the rendezvous port: 18 random bytes, base64url. Whoever hands it in first is taken to be the device.",
      port: "The rendezvous port: plain TCP, separate from the HTTPS port, so that the server sees the TCP connection's real source address and port.",
    }) }],
  },
  {
    type: "prose", html: `<h2>Opening a mapping in NAT A</h2>
<p>Everything so far went over the device's existing WebSocket. Now the device opens a <b>new TCP connection</b> to the rendezvous port, and how it opens it is the core of the technique:</p>
<ul><li>The socket is created with <code>SO_REUSEADDR</code> (and <code>SO_REUSEPORT</code> on Linux and Android), and the local port is remembered.</li>
<li>Later the device will <b>listen</b> on that same port, and <b>connect to the bridge</b> from it, while this connection is still open.</li></ul>
<p>Why? Because of what NAT A does with this connection's first packet.</p>`,
  },
  {
    type: "record", id: "device-syn", from: "device", to: "server", channel: "IP packet", title: "Device connects to the rendezvous port",
    html: `<p>The phone sends a SYN from <code>${addr(DEVICE.local)}</code> to <code>${SERVER.ip}:${SERVER.port}</code>. NAT A, the café's router, rewrites its source to one of the router's public ports and remembers the <b>mapping</b>. The server never sees <code>${addr(DEVICE.local)}</code>, only <code>${addr(DEVICE.public)}</code>.</p>
<p>Below is the packet as the phone sends it, and as it arrives at the server. Only the highlighted fields differ.</p>`,
    blocks: [
      { caption: `Leaving the phone: ${addr(DEVICE.local)} → ${SERVER.ip}:${SERVER.port}`, groups: packet(deviceSynOut) },
      { caption: `Arriving at the server, after NAT A: ${addr(DEVICE.public)} → ${SERVER.ip}:${SERVER.port}`, groups: packet(deviceSynIn) },
    ],
    nat: [natRow("A", addr(DEVICE.local), addr(DEVICE.public), `${SERVER.ip}:${SERVER.port}`)],
    after: `<p>Most home and café routers keep this mapping <b>endpoint-independent</b>: as long as the phone sends from port ${DEVICE.local[1]}, NAT A uses ${DEVICE.public[1]}, whatever the destination. That's what makes the address the server sees useful to the bridge. A <b>symmetric</b> NAT, common on mobile carriers and in corporate networks, picks a new port per destination instead. Punching then fails, and the connection stays on the relay.</p>`,
  },
  {
    type: "record", id: "device-rendezvous", from: "device", to: "server", channel: "TCP :8788", title: "Device hands in its ticket",
    html: `<p>The first and only thing the device writes on the rendezvous connection is a length-prefixed JSON frame: its ticket and the address it has <b>on its own network</b>. The keys are in alphabetical order because <code>serde_json</code> without <code>preserve_order</code> sorts them.</p>`,
    blocks: [{ groups: [r4.lengthGroup, ...jsonGroups(deviceHello, {
      local: `The phone's own address and the port of this connection. It helps when both sides are behind the <b>same</b> NAT (the phone on the same Wi-Fi as the PC), where the public address may not loop back. If the socket's address is loopback, the LAN address is reported instead (<code>punch::reported_local</code>).`,
      ticket: "The ticket from <code>punch.ticket</code>. The server deletes it as soon as it's used: single use, valid 30 seconds.",
    })] }],
    after: `<p>The server now knows the device's <b>public</b> address: the source of this TCP connection, <code>${addr(DEVICE.public)}</code>. It keeps the connection open, because it will answer on it later, and because closing it could make NAT A drop the mapping.</p>`,
  },
  {
    type: "record", id: "punch-to-host", from: "server", to: "bridge", channel: "WSS :8443", title: "Server tells the bridge",
    html: `<p>Over the bridge's WebSocket, the server passes on the device's two addresses and gives the bridge its own ticket.</p>`,
    blocks: [{ groups: jsonGroups(punchToHost, {
      t: "The message type.",
      punch_id: "The same punch id the device got.",
      device_id: "Which paired device is punching, so the bridge can match it to that device's session.",
      ticket: "The bridge's own single-use ticket.",
      port: "The rendezvous port.",
      peer: `<code>public</code>: what the server saw. <code>local</code>: what the device reported.`,
    }) }],
  },
  {
    type: "prose", html: `<h2>The bridge's side: one SYN that's meant to fail</h2>
<p>The bridge does what the device did, connecting to the rendezvous port from a reusable port (NAT B gives it the mapping <code>${addr(BRIDGE.local)}</code> ⇄ <code>${addr(BRIDGE.public)}</code>), with one extra step <b>before</b> handing in its ticket. This step is what RustDesk's rendezvous mediator does, and it's why the punch works with the most common NATs.</p>`,
  },
  {
    type: "record", id: "opening-syn", from: "bridge", to: "device", channel: "IP packet", title: "Bridge's opening SYN (30 ms)",
    html: `<p>From the port of its rendezvous connection, the bridge sends one SYN straight at the device's <b>public</b> address, and gives up after 30 ms (<code>OPENING_ATTEMPT</code>). It isn't expected to connect:</p>
<ul><li><b>In NAT B</b>, it opens the door. Most NATs only let an inbound packet through a mapping if the inside machine has sent to that remote address first (<i>address-dependent filtering</i>). This SYN makes NAT B expect traffic from <code>${addr(DEVICE.public)}</code>, so the device's SYN will be let in when it comes.</li>
<li><b>At NAT A</b>, it's dropped, or answered with a reset. NAT A's mapping for port ${DEVICE.public[1]} only accepts packets from the server so far. That's fine.</li></ul>`,
    blocks: [
      { caption: `Leaving the PC: ${addr(BRIDGE.local)} → ${addr(DEVICE.public)}`, groups: packet(bridgeOpening) },
      { caption: `After NAT B: ${addr(BRIDGE.public)} → ${addr(DEVICE.public)} (dropped at NAT A)`, groups: packet(bridgeOpeningOut) },
    ],
    nat: [
      natRow("A", addr(DEVICE.local), addr(DEVICE.public), `${SERVER.ip}:${SERVER.port}`),
      natRow("B", addr(BRIDGE.local), addr(BRIDGE.public), `${SERVER.ip}:${SERVER.port}, ${addr(DEVICE.public)}`),
    ],
  },
  {
    type: "record", id: "bridge-rendezvous", from: "bridge", to: "server", channel: "TCP :8788", title: "Bridge hands in its ticket",
    html: `<p>Same format as the device's. The server sees the bridge's public address, <code>${addr(BRIDGE.public)}</code>, as this connection's source.</p>`,
    blocks: [{ groups: [r8.lengthGroup, ...jsonGroups(bridgeHello, {
      local: "The PC's own address and port, for the same-network case.",
      ticket: "The bridge's ticket. It's the second ticket of this punch, so the server now has both sides' addresses.",
    })] }],
  },
  {
    type: "record", id: "addresses-to-device", from: "server", to: "device", channel: "TCP :8788", title: "Server tells the device where the bridge is",
    html: `<p>On the rendezvous connection the device has kept open, the server answers with the bridge's addresses. It closes that connection for good after another 30 seconds; the device has its own mapping by then.</p>`,
    blocks: [{ groups: [r9.lengthGroup, ...jsonGroups(toDevice, { peer: `<code>public</code>: the bridge as NAT B presents it. <code>local</code>: the bridge on its own network.` })] }],
  },
  {
    type: "record", id: "addresses-to-bridge", from: "server", to: "bridge", channel: "TCP :8788", title: "Server tells the bridge, and hangs up",
    html: `<p>The bridge gets the device's addresses again, now from the rendezvous port, which confirms the punch is live. The server then closes this connection, and the bridge drops its end so its <b>listener</b> can take the port over.</p>`,
    blocks: [{ groups: [r10.lengthGroup, ...jsonGroups(toBridge, { peer: "The device's addresses, as in the WebSocket message." })] }],
  },
  {
    type: "prose", html: `<h2>Punching: 8 seconds of trying from both ends</h2>
<p>Both sides now do the same thing, until a connection gets through or <code>PUNCH_WINDOW</code> (8 s) is over:</p>
<ul><li><b>Listen</b> on the port they used for the rendezvous (<code>punch::listen_on</code>, bound to every interface).</li>
<li><b>Connect from that port</b> to each of the other side's addresses, public and then local, retrying every 150 ms after a refusal or a 1-second timeout.</li></ul>
<p>Either one side's SYN reaches the other's listener through a door the other side opened, or both SYNs cross in flight: TCP's <i>simultaneous open</i>, where each side's SYN works as the other's SYN-ACK. Either way the result is one ordinary TCP connection.</p>`,
  },
  {
    type: "record", id: "punch-syn", from: "device", to: "bridge", channel: "IP packet", title: "Device's SYN gets through",
    html: `<p>The phone connects from port ${DEVICE.local[1]} to <code>${addr(BRIDGE.public)}</code>. NAT A reuses the mapping it already has for that port (endpoint-independent), so the packet leaves as <code>${addr(DEVICE.public)}</code>. NAT B was told by the bridge's opening SYN to expect exactly that address, so it forwards the packet to the bridge's listener at <code>${addr(BRIDGE.local)}</code>.</p>`,
    blocks: [
      { caption: `Leaving the phone: ${addr(DEVICE.local)} → ${addr(BRIDGE.public)}`, groups: packet(punchSyn) },
      { caption: `Arriving at the PC, after NAT A and NAT B: ${addr(DEVICE.public)} → ${addr(BRIDGE.local)}`, groups: packet(punchSynArrives) },
    ],
    nat: [
      natRow("A", addr(DEVICE.local), addr(DEVICE.public), `${SERVER.ip}:${SERVER.port}, ${addr(BRIDGE.public)}`),
      natRow("B", addr(BRIDGE.local), addr(BRIDGE.public), `${SERVER.ip}:${SERVER.port}, ${addr(DEVICE.public)}`),
    ],
    after: `<p>The SYN's TTL went from 64 to 52: twelve routers between the café and the house. The packet itself is unchanged apart from the rewritten addresses and ports, and the checksums that cover them.</p>`,
  },
  {
    type: "record", id: "punch-synack", from: "bridge", to: "device", channel: "IP packet", title: "Bridge's listener answers",
    html: `<p>The bridge's operating system accepts the connection on the listener and answers SYN-ACK. The device's own SYN to <code>${addr(BRIDGE.public)}</code> has just added the bridge to NAT A's filter, so the answer gets in. The device ACKs, and both sides have a connected socket. The bridge's own outgoing attempts may also connect, and so may the attempts to the local addresses on a shared network. More than one connection is fine: the first one claimed wins, as below.</p>`,
    blocks: [{ caption: `Leaving the PC: ${addr(BRIDGE.local)} → ${addr(DEVICE.public)}`, groups: packet(punchSynAck) }],
  },
  {
    type: "prose", html: `<h2>Claiming the connection</h2>
<p>A punched TCP connection is <b>not trusted</b>. Anyone could have connected to a punched port, including the server, which knows both addresses. So nothing travels on it until it's claimed with the session keys from the end-to-end handshake. On the direct path, frames are length-prefixed (<code>wire::write_frame</code>). The frames are the same bytes the relay would have carried as base64.</p>`,
  },
  {
    type: "record", id: "path-hello", from: "device", to: "bridge", channel: "direct TCP", title: "PathHello",
    html: `<p>On every connection that gets through, the device writes the same frame: kind <code>PathHello</code> with the punch id, sealed under <code>k_dh</code>, then waits up to 3 seconds (<code>CLAIM_TIMEOUT</code>) for an answer. Only the real bridge can open it, and only the real device could have sealed it.</p>`,
    blocks: [{ groups: [lengthPrefix(pathHello.frame, "frame"), ...frameGroups(pathHello, k_dh, "k_dh", `<code>03</code> = PathHello, then the punch id <code>${PUNCH_ID}</code> in ASCII.`)] }],
    after: `<p>If two connections got through, they both carry this same frame, counter 0. The bridge accepts the first one, and its replay window then refuses counter 0 on the second. A copy of this frame replayed by someone else can't claim anything either.</p>`,
  },
  {
    type: "record", id: "path-ok", from: "bridge", to: "device", channel: "direct TCP", title: "PathOk",
    html: `<p>The bridge opens the frame and checks that it's a <code>PathHello</code> for <b>this</b> punch id. It answers on the same connection with <code>PathOk</code> and the punch id, sealed under <code>k_hd</code>, and from now on sends this device's frames on it. When the device opens <code>PathOk</code>, the path is <b>direct</b>.</p>`,
    blocks: [{ groups: [lengthPrefix(pathOk.frame, "frame"), ...frameGroups(pathOk, k_hd, "k_hd", `<code>04</code> = PathOk, then the punch id in ASCII.`)] }],
  },
  {
    type: "record", id: "first-message", from: "device", to: "bridge", channel: "direct TCP", title: "The first message, peer to peer",
    html: `<p>The device releases what it held back. The first message is always <code>{"t":"hello"}</code>, to which the bridge answers with the full state and recent notifications. It's a kind <code>01</code> frame, counter 1, on the punched connection. From here on, nothing about this session passes through the server.</p>`,
    blocks: [{ groups: [lengthPrefix(hello.frame, "frame"), ...frameGroups(hello, k_dh, "k_dh", `<code>01</code> = message, then <code>{"t":"hello"}</code> in UTF-8, padded with spaces (<code>20</code>) to 256 bytes. Every message is padded to 256 bytes, the next power of two up to 4 KiB, or a multiple of 4 KiB, so that its size doesn't tell what it holds, such as how many keys were typed. JSON ignores the spaces.`)] }],
  },
  {
    type: "prose", html: `<h2>When it doesn't work</h2>
<table class="facts"><tr><th>What happens</th><th>Then</th></tr>
<tr><td>A symmetric NAT on either side (a new public port for each destination)</td><td>The address the server saw is wrong for the other side. Nothing connects within 8 s, and the device goes to the relay.</td></tr>
<tr><td>A firewall that drops unsolicited SYNs and doesn't open for the opening SYN</td><td>Same: relay.</td></tr>
<tr><td>The rendezvous port is unreachable (blocked outbound, or the cloud firewall)</td><td>The rendezvous times out after 10 s: relay.</td></tr>
<tr><td>A connection gets through but doesn't answer the claim within 3 s</td><td>It's dropped. Others may still be claimed.</td></tr>
<tr><td>On the relay</td><td>The app says so ("slower, still end-to-end encrypted") and tries direct again every 2 minutes, or when you tap the banner. If a direct path breaks, it falls back at once and retries after 5 s.</td></tr>
<tr><td>The Pebble app</td><td>PebbleKit JS has no raw sockets, so it always relays.</td></tr></table>
<h2>Compared with RustDesk</h2>
<p>This is the TCP technique of RustDesk's rendezvous server (hbbs) and its <code>rendezvous_mediator</code>: tickets handed in on a TCP rendezvous port from reusable ports, the controlled side's short opening connect to the controller's public address before it reports in, then both sides connecting and accepting on those ports until one connection survives. What differs here:</p>
<ul><li><b>The messages</b> are length-prefixed JSON on the rendezvous port and JSON on the WebSocket, instead of RustDesk's protobuf messages.</li>
<li><b>Claiming</b> uses the end-to-end session from a Noise-KK-like handshake (<code>PathHello</code> / <code>PathOk</code>), so the server can neither read nor take over a punched connection.</li>
<li><b>Holding back:</b> the device waits for the punch to finish before sending anything, so nothing goes through the relay while a direct path may still come.</li>
<li><b>Ports</b> are 8443 / 8787 / 8788 rather than RustDesk's 21115–21119, to stay in the range the server's firewall allows.</li></ul>
<h2>See also</h2>
<ul><li><a href="../ARCHITECTURE.md">ARCHITECTURE.md</a>: the parts, the key schedule and the threat model.</li>
<li><a href="../PROTOCOL.md">PROTOCOL.md</a>: every message.</li>
<li><a href="../TLS.md">TLS.md</a>: the server's certificates and the pinned root.</li>
<li>Code: <code>zellij-remote/src/punch.rs</code> (sockets, rendezvous, punching), <code>link.rs</code> (claiming), <code>crypto.rs</code> (frames), <code>remote/server/src/server.ts</code> (tickets and the rendezvous port).</li></ul>`,
  },
];

// ── the page ──────────────────────────────────────────────────────────────────────────────────

const toData = (groups) => groups.map((g) => ({ ...g, bytes: hex(g.bytes) }));
const data = sections.map((s) => (s.blocks ? { ...s, blocks: s.blocks.map((b) => ({ ...b, groups: toData(b.groups) })) } : s));

const cast = {
  device: { name: "Device", sub: "phone, café Wi-Fi", addr: addr(DEVICE.local) },
  natA: { name: "NAT A", sub: "café router", addr: DEVICE.public[0] },
  server: { name: "Server", sub: "rendezvous port", addr: `${SERVER.ip}:${SERVER.port}` },
  natB: { name: "NAT B", sub: "home router", addr: BRIDGE.public[0] },
  bridge: { name: "Bridge", sub: "zellij, home PC", addr: addr(BRIDGE.local) },
};

const page = `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Illustrated Hole Punch</title>
<meta name="description" content="Every byte of a direct connection being punched between the Zellij Remote app and the bridge, explained and reproduced.">
<style>
:root {
  --bg: #f7f6f2; --panel: #ffffff; --ink: #1d1d1f; --muted: #6b6b70; --rule: #e3e1da;
  --code-bg: #f0eee7; --device: #2f6fde; --server: #7a4fd1; --bridge: #1f9d63; --nat: #c47a12;
  --changed: #d9363e;
  --g0: #fde2b8; --g1: #cfe6ff; --g2: #d8f3dc; --g3: #f6d5f7; --g4: #fff3a8; --g5: #d9e0ff; --g6: #ffd6d1; --g7: #d4f1f4;
  --hl: #1d1d1f;
}
@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --bg: #141416; --panel: #1d1d20; --ink: #ececef; --muted: #9a9aa2; --rule: #2e2e33;
    --code-bg: #26262b; --device: #6b9cff; --server: #a98bff; --bridge: #4cc68e; --nat: #e7a54a; --changed: #ff6b72;
    --g0: #5a4320; --g1: #23405f; --g2: #23452c; --g3: #4c2a4d; --g4: #4f4a1c; --g5: #2c3463; --g6: #5a2f2b; --g7: #1f4a4f;
    --hl: #ececef;
  }
}
:root[data-theme="dark"] {
  --bg: #141416; --panel: #1d1d20; --ink: #ececef; --muted: #9a9aa2; --rule: #2e2e33;
  --code-bg: #26262b; --device: #6b9cff; --server: #a98bff; --bridge: #4cc68e; --nat: #e7a54a; --changed: #ff6b72;
  --g0: #5a4320; --g1: #23405f; --g2: #23452c; --g3: #4c2a4d; --g4: #4f4a1c; --g5: #2c3463; --g6: #5a2f2b; --g7: #1f4a4f;
  --hl: #ececef;
}
* { box-sizing: border-box; }
html { -webkit-text-size-adjust: 100%; }
body { margin: 0; background: var(--bg); color: var(--ink); font: 16px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; }
code, pre, .hex { font-family: ui-monospace, "SF Mono", Menlo, Consolas, monospace; }
code { background: var(--code-bg); padding: 1px 5px; border-radius: 4px; font-size: .88em; word-break: break-all; }
a { color: var(--device); }
header.top { position: sticky; top: 0; z-index: 10; background: color-mix(in srgb, var(--bg) 88%, transparent); backdrop-filter: blur(8px); border-bottom: 1px solid var(--rule); }
header.top .bar { max-width: 980px; margin: 0 auto; padding: 10px 16px; display: flex; gap: 12px; align-items: center; justify-content: space-between; }
header.top .brand { font-weight: 650; font-size: 15px; }
header.top .controls { display: flex; gap: 8px; }
button { white-space: nowrap; font: inherit; font-size: 13px; color: var(--ink); background: var(--panel); border: 1px solid var(--rule); border-radius: 6px; padding: 5px 10px; cursor: pointer; }
button[aria-pressed="true"] { background: var(--ink); color: var(--bg); border-color: var(--ink); }
main { max-width: 980px; margin: 0 auto; padding: 24px 16px 80px; }
h1 { font-size: clamp(28px, 5vw, 42px); line-height: 1.15; margin: 24px 0 8px; letter-spacing: -.02em; }
.lede { font-size: 18px; color: var(--muted); max-width: 720px; }
h2 { font-size: 22px; margin: 48px 0 8px; letter-spacing: -.01em; }
.cast { display: grid; grid-template-columns: repeat(5, 1fr); gap: 8px; margin: 28px 0 8px; }
.actor { background: var(--panel); border: 1px solid var(--rule); border-top: 4px solid var(--c); border-radius: 8px; padding: 10px; text-align: center; min-width: 0; }
.actor b { display: block; color: var(--c); }
.actor small { display: block; color: var(--muted); font-size: 12px; }
.actor code { display: inline-block; margin-top: 6px; font-size: 11px; }
.wire { display: grid; grid-template-columns: repeat(5, 1fr); font-size: 11px; color: var(--muted); text-align: center; margin-bottom: 8px; }
.record { background: var(--panel); border: 1px solid var(--rule); border-radius: 10px; margin: 22px 0; overflow: hidden; }
.record > .head { display: flex; flex-wrap: wrap; gap: 6px 12px; align-items: baseline; padding: 12px 16px; border-left: 5px solid var(--c); background: color-mix(in srgb, var(--c) 7%, var(--panel)); cursor: pointer; }
.record > .head .dir { font-weight: 650; color: var(--c); font-size: 13px; text-transform: uppercase; letter-spacing: .04em; }
.record > .head h3 { margin: 0; font-size: 18px; flex: 1 1 260px; }
.record > .head .chan { font-size: 12px; color: var(--muted); border: 1px solid var(--rule); border-radius: 999px; padding: 1px 8px; background: var(--panel); }
.record > .body { padding: 4px 16px 14px; }
.record.collapsed > .body { display: none; }
.caption { font-size: 13px; color: var(--muted); margin: 14px 0 6px; }
.hex { display: flex; flex-wrap: wrap; gap: 3px 0; font-size: 13.5px; line-height: 1.5; padding: 10px; background: var(--code-bg); border-radius: 8px; }
.hex .g { display: inline-flex; flex-wrap: wrap; padding: 1px 4px; margin-right: 4px; border-radius: 4px; cursor: pointer; background: var(--gc); outline: 2px solid transparent; transition: outline-color .1s; }
.hex .g span { padding: 0 2px; }
.hex .g .txt { white-space: pre-wrap; word-break: break-all; }
.hex.lines { display: block; }
.hex.lines .g, .hex.lines .plain { display: table; margin: 2px 0; }
.hex.lines .plain { padding: 1px 4px; white-space: pre; }
.hex.lines .g .txt { white-space: pre-wrap; }
.hex .g.changed { box-shadow: inset 0 -2px 0 var(--changed); }
.hex .g.hot, .notes li.hot { outline-color: var(--hl); }
.notes { list-style: none; padding: 0; margin: 10px 0 0; display: none; }
.record.annotated .notes { display: block; }
.notes li { display: none; border-left: 4px solid var(--gc); background: color-mix(in srgb, var(--gc) 35%, transparent); padding: 6px 10px; margin: 6px 0; border-radius: 0 6px 6px 0; outline: 2px solid transparent; }
.notes li.open, .record.annotated.all .notes li { display: block; }
.notes li b { display: block; font-size: 14px; }
.notes li .t { display: block; font-size: 12.5px; color: var(--muted); word-break: break-all; }
.notes li .changed-tag { color: var(--changed); font-size: 12px; font-weight: 600; margin-left: 6px; }
.notes li div { font-size: 14px; }
.nat { width: 100%; border-collapse: collapse; margin: 14px 0 4px; font-size: 13px; }
.nat caption { text-align: left; color: var(--muted); font-size: 12px; padding-bottom: 4px; }
.nat th, .nat td { border: 1px solid var(--rule); padding: 4px 8px; text-align: left; }
.nat th { background: var(--code-bg); font-weight: 600; }
.nat td:first-child { color: var(--nat); font-weight: 650; white-space: nowrap; }
.calc { border: 1px dashed var(--rule); border-radius: 10px; padding: 4px 16px 12px; margin: 22px 0; background: var(--panel); }
.calc h3 { font-size: 16px; margin: 12px 0 4px; }
.calc pre { background: var(--code-bg); padding: 12px; border-radius: 8px; overflow-x: auto; font-size: 12.5px; line-height: 1.55; }
table.facts { border-collapse: collapse; width: 100%; font-size: 14px; }
table.facts th, table.facts td { border: 1px solid var(--rule); padding: 6px 10px; text-align: left; vertical-align: top; }
table.facts th { background: var(--code-bg); }
.hint { font-size: 13px; color: var(--muted); }
footer { color: var(--muted); font-size: 13px; border-top: 1px solid var(--rule); margin-top: 48px; padding-top: 16px; }
@media (max-width: 640px) {
  .cast { grid-template-columns: repeat(5, minmax(0, 1fr)); gap: 4px; }
  .actor { padding: 6px 2px; }
  .actor small, .wire { display: none; }
  .actor code { font-size: 9px; padding: 1px 2px; }
  .hex { font-size: 12px; }
  header.top .brand { font-size: 13px; }
}
</style>
</head>
<body>
<header class="top"><div class="bar">
  <div class="brand">The Illustrated Zellij Remote Hole Punch</div>
  <div class="controls">
    <button id="annotate" aria-pressed="false" title="Show every byte group's explanation">Annotate all</button>
    <button id="collapse" aria-pressed="false" title="Collapse every record">Collapse</button>
  </div>
</div></header>
<main>
<h1>The Illustrated Zellij Remote Hole Punch</h1>
<p class="lede">Every byte of a direct, peer-to-peer TCP connection being punched through two NATs, between the Zellij Remote app on a phone and the bridge in Zellij on a PC, the way RustDesk does it. Click any field or group of bytes for its explanation.</p>
<div class="cast" id="cast"></div>
<div class="wire"><div>private network</div><div>public internet ⇄</div><div></div><div>⇄ public internet</div><div>private network</div></div>
<p class="hint">Addresses are from documentation ranges (RFC 5737), except the server's. Keys are the crate's test-vector keys. Every frame on this page is computed by <code>generate.mjs</code> and checked against <code>crypto.rs</code>'s test vectors. JSON is shown pretty-printed; on the wire it's compact, and lengths count the compact form.</p>
<div id="content"></div>
<footer>Generated by <code>remote/docs/hole-punch/generate.mjs</code>. Inspired by Michael Driscoll's <a href="https://tls12.xargs.org/">The Illustrated TLS 1.2 Connection</a>.</footer>
</main>
<script>
const DATA = ${JSON.stringify(data)};
const CAST = ${JSON.stringify(cast)};
const COLORS = { device: "var(--device)", server: "var(--server)", bridge: "var(--bridge)", nat: "var(--nat)" };
const NAMES = { device: "Device", server: "Server", bridge: "Bridge" };

const el = (tag, attrs = {}, html) => {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
  if (html !== undefined) node.innerHTML = html;
  return node;
};
const esc = (s) => s.replace(/[&<>]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;" })[c]);

const cast = document.getElementById("cast");
for (const [key, actor] of Object.entries(CAST)) {
  const color = key.startsWith("nat") ? COLORS.nat : COLORS[key];
  const node = el("div", { class: "actor", style: "--c:" + color }, "<b>" + actor.name + "</b><small>" + actor.sub + "</small><code>" + actor.addr + "</code>");
  cast.append(node);
}

const content = document.getElementById("content");
DATA.forEach((section, si) => {
  if (section.type === "prose") { content.append(el("section", {}, section.html)); return; }
  if (section.type === "calc") { const box = el("section", { class: "calc" }, "<h3>" + section.title + "</h3>" + section.html); content.append(box); return; }
  const record = el("section", { class: "record", id: section.id, style: "--c:" + COLORS[section.from] });
  const head = el("div", { class: "head", role: "button", tabindex: "0", "aria-expanded": "true" },
    '<span class="dir">' + NAMES[section.from] + " → " + NAMES[section.to] + '</span><h3>' + section.title + '</h3><span class="chan">' + section.channel + "</span>");
  const body = el("div", { class: "body" }, section.html);
  head.addEventListener("click", () => { record.classList.toggle("collapsed"); head.setAttribute("aria-expanded", String(!record.classList.contains("collapsed"))); });
  head.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); head.click(); } });
  section.blocks.forEach((block) => {
    if (block.caption) body.append(el("div", { class: "caption" }, block.caption));
    const lines = block.groups.some((g) => g.text);
    const hexBox = el("div", { class: lines ? "hex lines" : "hex" });
    const notes = el("ol", { class: "notes" });
    let colorIndex = 0;
    block.groups.forEach((g) => {
      if (g.plain) { hexBox.append(el("span", { class: "plain" }, esc(g.text))); return; }
      const color = "var(--g" + (colorIndex++ % 8) + ")";
      const bytes = g.text ? '<span class="txt">' + esc(g.text) + "</span>" : g.bytes.match(/../g).map((b) => "<span>" + b + "</span>").join("");
      const chip = el("span", { class: "g" + (g.changed ? " changed" : ""), style: "--gc:" + color, title: g.label, tabindex: "0" }, bytes);
      const note = el("li", { style: "--gc:" + color },
        "<b>" + esc(g.label) + (g.changed ? '<span class="changed-tag">changed by the NAT</span>' : "") + "</b>" +
        "<div>" + g.note + "</div>");
      const toggle = () => { note.classList.toggle("open"); record.classList.add("annotated"); };
      chip.addEventListener("click", toggle);
      chip.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); toggle(); } });
      const hot = (on) => { chip.classList.toggle("hot", on); note.classList.toggle("hot", on); };
      for (const n of [chip, note]) { n.addEventListener("mouseenter", () => hot(true)); n.addEventListener("mouseleave", () => hot(false)); }
      hexBox.append(chip); notes.append(note);
    });
    body.append(hexBox, notes);
  });
  if (section.nat) {
    const rows = section.nat.map((r) => "<tr><td>NAT " + r.nat + "</td><td><code>" + r.inside + "</code></td><td><code>" + r.outside + "</code></td><td>" + r.allows.split(", ").map((a) => "<code>" + a + "</code>").join(" ") + "</td></tr>").join("");
    body.append(el("table", { class: "nat" }, "<caption>NAT mappings after this step</caption><tr><th>NAT</th><th>Inside</th><th>Outside</th><th>Lets in packets from</th></tr>" + rows));
  }
  if (section.after) body.append(el("div", {}, section.after));
  record.append(head, body);
  content.append(record);
});

const annotate = document.getElementById("annotate");
annotate.addEventListener("click", () => {
  const on = annotate.getAttribute("aria-pressed") !== "true";
  annotate.setAttribute("aria-pressed", String(on));
  document.querySelectorAll(".record").forEach((r) => { r.classList.toggle("annotated", on); r.classList.toggle("all", on); });
});
const collapse = document.getElementById("collapse");
collapse.addEventListener("click", () => {
  const on = collapse.getAttribute("aria-pressed") !== "true";
  collapse.setAttribute("aria-pressed", String(on));
  collapse.textContent = on ? "Expand" : "Collapse";
  document.querySelectorAll(".record").forEach((r) => r.classList.toggle("collapsed", on));
});
</script>
</body>
</html>
`;

writeFileSync(join(here, "index.html"), page);
console.log(`wrote ${join(here, "index.html")} (${page.length} bytes)`);
