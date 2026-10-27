// End-to-end encryption with the bridge, as zellij-remote's `crypto` module does it (see there for
// the design), with TweetNaCl. ES5, for PebbleKit JS.

var nacl = require('tweetnacl');

var PROTOCOL = 'zellij-remote-v1';
var CONFIRM = 'zellij-remote-confirm';
var MAX_FRAGMENT = 32 * 1024;
var REPLAY_WINDOW = 1024;

var KIND_MESSAGE = 1;
var KIND_FRAGMENT = 2;
var KIND_CONFIRM = 5;

function utf8(text) {
  var bytes = [];
  var encoded = unescape(encodeURIComponent(text));
  for (var i = 0; i < encoded.length; i++) bytes.push(encoded.charCodeAt(i));
  return new Uint8Array(bytes);
}

function fromUtf8(bytes) {
  var text = '';
  for (var i = 0; i < bytes.length; i++) text += String.fromCharCode(bytes[i]);
  return decodeURIComponent(escape(text));
}

function concat(parts) {
  var length = 0;
  for (var i = 0; i < parts.length; i++) length += parts[i].length;
  var out = new Uint8Array(length);
  var at = 0;
  for (var j = 0; j < parts.length; j++) {
    out.set(parts[j], at);
    at += parts[j].length;
  }
  return out;
}

var B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

function toBase64(bytes) {
  var out = '';
  for (var i = 0; i < bytes.length; i += 3) {
    var n = (bytes[i] << 16) | ((bytes[i + 1] || 0) << 8) | (bytes[i + 2] || 0);
    out += B64[(n >> 18) & 63] + B64[(n >> 12) & 63] +
      (i + 1 < bytes.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < bytes.length ? B64[n & 63] : '=');
  }
  return out;
}

function fromBase64(text) {
  text = text.replace(/[^A-Za-z0-9+/]/g, '');
  var out = [];
  for (var i = 0; i < text.length; i += 4) {
    var n = 0;
    var chars = 0;
    for (var j = 0; j < 4; j++) {
      var c = text.charAt(i + j);
      n = (n << 6) | (c ? B64.indexOf(c) : 0);
      if (c) chars++;
    }
    out.push((n >> 16) & 255);
    if (chars > 2) out.push((n >> 8) & 255);
    if (chars > 3) out.push(n & 255);
  }
  return new Uint8Array(out);
}

function hmacSha512(key, message) {
  var block = 128;
  if (key.length > block) key = nacl.hash(key);
  var padded = new Uint8Array(block);
  padded.set(key);
  var inner = new Uint8Array(block);
  var outer = new Uint8Array(block);
  for (var i = 0; i < block; i++) {
    inner[i] = padded[i] ^ 0x36;
    outer[i] = padded[i] ^ 0x5c;
  }
  return nacl.hash(concat([outer, nacl.hash(concat([inner, message]))]));
}

/** As `pairing_proof`: HMAC-SHA512, keyed with the pairing secret, cut to 32 bytes. */
function pairingProof(secret, label, parts) {
  return hmacSha512(utf8(secret), concat([utf8(label)].concat(parts))).subarray(0, 32);
}

function agree(secret, publicKey) {
  var shared = nacl.scalarMult(secret, publicKey);
  var zero = 0;
  for (var i = 0; i < 32; i++) zero |= shared[i];
  if (zero === 0) throw new Error('invalid public key');
  return shared;
}

function nonce(counter) {
  var bytes = new Uint8Array(24);
  // (counters stay far below 2^53)
  for (var i = 0; i < 8; i++) {
    bytes[i] = counter % 256;
    counter = Math.floor(counter / 256);
  }
  return bytes;
}

function readCounter(frame) {
  var counter = 0;
  for (var i = 7; i >= 0; i--) counter = counter * 256 + frame[i];
  return counter;
}

function Session(sendKey, receiveKey) {
  this.sendKey = sendKey;
  this.receiveKey = receiveKey;
  this.sendCounter = 0;
  this.newest = -1;
  this.seen = {};
  this.parts = [];
}

Session.prototype.seal = function (kind, payload) {
  var counter = this.sendCounter++;
  var sealed = nacl.secretbox(concat([new Uint8Array([kind]), payload]), nonce(counter), this.sendKey);
  return concat([nonce(counter).subarray(0, 8), sealed]);
};

/** As `padded_length` in crypto.rs: 256 bytes, then powers of two up to 4 KiB, then multiples of
 * 4 KiB, so that a message's size says little about what it holds. */
function paddedLength(length) {
  if (length <= 256) return 256;
  if (length <= 4096) {
    var size = 256;
    while (size < length) size *= 2;
    return size;
  }
  return Math.ceil(length / 4096) * 4096;
}

/** Compares in constant time (the lengths aside, which are public). */
function same(a, b) {
  return a.length === b.length && a.length > 0 && nacl.verify(a, b);
}

/** A message (a JS object), as the frames that carry it: padded with spaces, which JSON ignores. */
Session.prototype.sealMessage = function (message) {
  var json = utf8(JSON.stringify(message));
  var bytes = new Uint8Array(paddedLength(json.length));
  bytes.set(json);
  for (var p = json.length; p < bytes.length; p++) bytes[p] = 32;
  var frames = [];
  for (var at = 0; at < bytes.length || at === 0; at += MAX_FRAGMENT) {
    var end = Math.min(at + MAX_FRAGMENT, bytes.length);
    frames.push(this.seal(end < bytes.length ? KIND_FRAGMENT : KIND_MESSAGE, bytes.subarray(at, end)));
    if (end >= bytes.length) break;
  }
  return frames;
};

Session.prototype.open = function (frame) {
  if (frame.length < 25) throw new Error('frame too short');
  var counter = readCounter(frame);
  if (this.seen[counter] || (this.newest >= 0 && counter + REPLAY_WINDOW <= this.newest)) {
    throw new Error('replayed frame');
  }
  var plain = nacl.secretbox.open(frame.subarray(8), nonce(counter), this.receiveKey);
  if (!plain) throw new Error('frame failed authentication');
  this.seen[counter] = true;
  if (counter > this.newest) {
    this.newest = counter;
    for (var old in this.seen) {
      if (+old + REPLAY_WINDOW <= counter) delete this.seen[old];
    }
  }
  return { kind: plain[0], payload: plain.subarray(1) };
};

/** Opens a frame; returns the message (a JS object) once one is whole, else null. */
Session.prototype.openMessage = function (frame) {
  var opened = this.open(frame);
  if (opened.kind === KIND_FRAGMENT) {
    this.parts.push(opened.payload);
    return null;
  }
  if (opened.kind !== KIND_MESSAGE) return null;
  var whole = concat(this.parts.concat([opened.payload]));
  this.parts = [];
  return JSON.parse(fromUtf8(whole));
};

function deriveKeys(deviceStatic, hostStatic, deviceEphemeral, hostEphemeral, ee, es, se, ss) {
  var out = nacl.hash(concat([utf8(PROTOCOL), deviceStatic, hostStatic, deviceEphemeral, hostEphemeral, ee, es, se, ss]));
  return { toHost: out.subarray(0, 32), toDevice: out.subarray(32, 64) };
}

/** The device's side of a handshake: `ephemeral.publicKey` goes to the bridge, then `finish`. */
function DeviceHandshake(identity, hostPublic, ephemeral) {
  this.identity = identity;
  this.hostPublic = hostPublic;
  this.ephemeral = ephemeral || nacl.box.keyPair();
}

DeviceHandshake.prototype.finish = function (hostEphemeral, confirm) {
  var keys = deriveKeys(
    this.identity.publicKey, this.hostPublic, this.ephemeral.publicKey, hostEphemeral,
    agree(this.ephemeral.secretKey, hostEphemeral), agree(this.ephemeral.secretKey, this.hostPublic),
    agree(this.identity.secretKey, hostEphemeral), agree(this.identity.secretKey, this.hostPublic));
  var session = new Session(keys.toHost, keys.toDevice);
  var opened = session.open(confirm);
  if (opened.kind !== KIND_CONFIRM || fromUtf8(opened.payload) !== CONFIRM) {
    throw new Error('the bridge could not prove who it is');
  }
  return session;
};

function identityFromSecret(secret) {
  return nacl.box.keyPair.fromSecretKey(secret);
}

module.exports = {
  utf8: utf8,
  toBase64: toBase64,
  fromBase64: fromBase64,
  pairingProof: pairingProof,
  same: same,
  paddedLength: paddedLength,
  agree: agree,
  deriveKeys: deriveKeys,
  Session: Session,
  DeviceHandshake: DeviceHandshake,
  identityFromSecret: identityFromSecret,
  generateIdentity: function () { return nacl.box.keyPair(); },
  KIND_MESSAGE: KIND_MESSAGE
};
