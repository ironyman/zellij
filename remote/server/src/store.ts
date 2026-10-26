// Hosts, devices and pairing codes, in SQLite (node:sqlite). Secrets are kept as SHA-256 hashes,
// so that a leaked database does not hand out working tokens.

import { DatabaseSync } from "node:sqlite";
import { createHash, randomBytes, randomInt, timingSafeEqual } from "node:crypto";

export type Role = "host" | "device";
export type Platform = "android" | "ios" | "pebble";
export type PushKind = "fcm" | "pebble_timeline";

export interface Push {
  kind: PushKind;
  token: string;
}

export interface Host {
  id: string;
  name: string;
  created: number;
  /** When its bridge was last connected. */
  seen: number;
}

export interface Device {
  id: string;
  hostId: string;
  name: string;
  platform: Platform;
  push: Push | null;
  paired: number;
  seen: number;
}

/** What is pushed (FCM, Pebble timeline): the only content the server sees in the clear. */
export interface Notification {
  id: string;
  title: string;
  body: string;
  kind: string;
  task_id?: string;
  session_id?: string;
  time: number;
}

/** Pairing code ids avoid characters that are easy to mix up (0/O, 1/I/L, U/V). The bridge adds
 * the secret part of the code, which the server never sees. */
const CODE_ALPHABET = "23456789ABCDEFGHJKMNPQRSTVWXYZ";
export const CODE_LENGTH = 8;
export const CODE_TTL_SECONDS = 5 * 60;

export const now = () => Math.floor(Date.now() / 1000);

const hash = (secret: string) => createHash("sha256").update(secret).digest();
export const newId = () => randomBytes(9).toString("base64url");
const newSecret = () => randomBytes(32).toString("base64url");

export function newCode(): string {
  let code = "";
  for (let i = 0; i < CODE_LENGTH; i++) {
    code += CODE_ALPHABET[randomInt(CODE_ALPHABET.length)];
  }
  return code;
}

/** A code id as typed: without spaces or dashes, upper case. */
export function normalizeCode(code: string): string {
  return code.replace(/[\s-]/g, "").toUpperCase();
}

/** The parts of a token (`h.<id>.<secret>` or `d.<id>.<secret>`). */
export function parseToken(token: string): { role: Role; id: string; secret: string } | null {
  const match = /^([hd])\.([A-Za-z0-9_-]+)\.([A-Za-z0-9_-]+)$/.exec(token);
  if (!match) return null;
  return { role: match[1] === "h" ? "host" : "device", id: match[2], secret: match[3] };
}

export class Store {
  private db: DatabaseSync;

  constructor(path: string) {
    this.db = new DatabaseSync(path);
    this.db.exec(`
      PRAGMA journal_mode = WAL;
      PRAGMA foreign_keys = ON;
      CREATE TABLE IF NOT EXISTS hosts (
        id TEXT PRIMARY KEY,
        secret_hash BLOB NOT NULL,
        name TEXT NOT NULL,
        created INTEGER NOT NULL,
        seen INTEGER NOT NULL DEFAULT 0
      );
      CREATE TABLE IF NOT EXISTS devices (
        id TEXT PRIMARY KEY,
        host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
        secret_hash BLOB NOT NULL,
        name TEXT NOT NULL,
        platform TEXT NOT NULL,
        push_kind TEXT,
        push_token TEXT,
        paired INTEGER NOT NULL,
        seen INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS pairing_codes (
        code TEXT PRIMARY KEY,
        host_id TEXT NOT NULL REFERENCES hosts(id) ON DELETE CASCADE,
        expires INTEGER NOT NULL
      );
      CREATE TABLE IF NOT EXISTS relay_usage (
        month TEXT PRIMARY KEY,
        bytes INTEGER NOT NULL
      );
      DROP TABLE IF EXISTS notifications;
    `);
    // (databases from before hosts had a last seen time)
    const columns = this.db.prepare("PRAGMA table_info(hosts)").all() as { name: string }[];
    if (!columns.some((column) => column.name === "seen")) {
      this.db.exec("ALTER TABLE hosts ADD COLUMN seen INTEGER NOT NULL DEFAULT 0; UPDATE hosts SET seen = created;");
    }
    this.db.exec("CREATE INDEX IF NOT EXISTS hosts_seen ON hosts (seen)");
  }

  close() {
    this.db.close();
  }

  createHost(name: string): { host: Host; token: string } {
    const id = newId();
    const secret = newSecret();
    const created = now();
    this.db
      .prepare("INSERT INTO hosts (id, secret_hash, name, created, seen) VALUES (?, ?, ?, ?, ?)")
      .run(id, hash(secret), name, created, created);
    return { host: { id, name, created, seen: created }, token: `h.${id}.${secret}` };
  }

  getHost(id: string): Host | null {
    const row = this.db.prepare("SELECT id, name, created, seen FROM hosts WHERE id = ?").get(id) as
      | { id: string; name: string; created: number; seen: number }
      | undefined;
    return row ? { id: row.id, name: row.name, created: row.created, seen: row.seen } : null;
  }

  /** The bytes relayed in a month ("2026-10"), as last saved. */
  relayUsage(month: string): number {
    const row = this.db.prepare("SELECT bytes FROM relay_usage WHERE month = ?").get(month) as { bytes: number } | undefined;
    return row?.bytes ?? 0;
  }

  saveRelayUsage(month: string, bytes: number) {
    this.db
      .prepare("INSERT INTO relay_usage (month, bytes) VALUES (?, ?) ON CONFLICT (month) DO UPDATE SET bytes = excluded.bytes")
      .run(month, bytes);
  }

  /** Notes that these hosts' bridges are connected now. */
  touchHosts(ids: Iterable<string>) {
    const update = this.db.prepare("UPDATE hosts SET seen = ? WHERE id = ?");
    const time = now();
    this.db.exec("BEGIN");
    try {
      for (const id of ids) update.run(time, id);
      this.db.exec("COMMIT");
    } catch (e) {
      this.db.exec("ROLLBACK");
      throw e;
    }
  }

  /** Deletes abandoned hosts (not seen since `before`) beyond the `keep` most recently seen, with
   * their devices and codes. Returns how many it deleted. */
  pruneAbandonedHosts(before: number, keep: number): number {
    if (keep === Infinity) return 0;
    return this.db
      .prepare("DELETE FROM hosts WHERE id IN (SELECT id FROM hosts WHERE seen < ? ORDER BY seen DESC LIMIT -1 OFFSET ?)")
      .run(before, keep).changes as number;
  }

  /** Who the token belongs to, if it is valid. */
  authenticate(token: string): { role: Role; id: string } | null {
    const parsed = parseToken(token);
    if (!parsed) return null;
    const table = parsed.role === "host" ? "hosts" : "devices";
    const row = this.db.prepare(`SELECT secret_hash FROM ${table} WHERE id = ?`).get(parsed.id) as
      | { secret_hash: Uint8Array }
      | undefined;
    if (!row) return null;
    const expected = Buffer.from(row.secret_hash);
    const actual = hash(parsed.secret);
    if (expected.length !== actual.length || !timingSafeEqual(expected, actual)) return null;
    return { role: parsed.role, id: parsed.id };
  }

  createPairingCode(hostId: string): { code: string; expires: number } {
    const time = now();
    this.db.prepare("DELETE FROM pairing_codes WHERE expires < ?").run(time);
    // (a clash is very unlikely, but a code must point to one host)
    for (;;) {
      const code = newCode();
      const expires = time + CODE_TTL_SECONDS;
      const result = this.db
        .prepare("INSERT OR IGNORE INTO pairing_codes (code, host_id, expires) VALUES (?, ?, ?)")
        .run(code, hostId, expires);
      if (result.changes === 1) return { code, expires };
    }
  }

  /** Uses up a pairing code, returning the host it was for. */
  takePairingCode(code: string): string | null {
    const row = this.db
      .prepare("DELETE FROM pairing_codes WHERE code = ? RETURNING host_id, expires")
      .get(normalizeCode(code)) as { host_id: string; expires: number } | undefined;
    if (!row || row.expires < now()) return null;
    return row.host_id;
  }

  createDevice(
    id: string,
    hostId: string,
    name: string,
    platform: Platform,
    push: Push | null,
  ): { device: Device; token: string } {
    const secret = newSecret();
    const time = now();
    this.db
      .prepare(
        `INSERT INTO devices (id, host_id, secret_hash, name, platform, push_kind, push_token, paired, seen)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(id, hostId, hash(secret), name, platform, push?.kind ?? null, push?.token ?? null, time, time);
    return {
      device: { id, hostId, name, platform, push, paired: time, seen: time },
      token: `d.${id}.${secret}`,
    };
  }

  getDevice(id: string): Device | null {
    const row = this.db.prepare("SELECT * FROM devices WHERE id = ?").get(id) as DeviceRow | undefined;
    return row ? toDevice(row) : null;
  }

  devicesOf(hostId: string): Device[] {
    const rows = this.db
      .prepare("SELECT * FROM devices WHERE host_id = ? ORDER BY paired")
      .all(hostId) as unknown as DeviceRow[];
    return rows.map(toDevice);
  }

  setPush(deviceId: string, push: Push | null) {
    this.db
      .prepare("UPDATE devices SET push_kind = ?, push_token = ? WHERE id = ?")
      .run(push?.kind ?? null, push?.token ?? null, deviceId);
  }

  /** Drops a push token that the push service said is no longer valid. */
  dropPushToken(token: string) {
    this.db.prepare("UPDATE devices SET push_kind = NULL, push_token = NULL WHERE push_token = ?").run(token);
  }

  touchDevice(deviceId: string) {
    this.db.prepare("UPDATE devices SET seen = ? WHERE id = ?").run(now(), deviceId);
  }

  deleteDevice(deviceId: string): boolean {
    return this.db.prepare("DELETE FROM devices WHERE id = ?").run(deviceId).changes === 1;
  }
}

interface DeviceRow {
  id: string;
  host_id: string;
  name: string;
  platform: Platform;
  push_kind: PushKind | null;
  push_token: string | null;
  paired: number;
  seen: number;
}

function toDevice(row: DeviceRow): Device {
  return {
    id: row.id,
    hostId: row.host_id,
    name: row.name,
    platform: row.platform,
    push: row.push_kind && row.push_token ? { kind: row.push_kind, token: row.push_token } : null,
    paired: row.paired,
    seen: row.seen,
  };
}
