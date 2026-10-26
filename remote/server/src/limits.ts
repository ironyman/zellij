// Limits for a server open to the public: relay bandwidth per client address and in all,
// registrations per address, how many abandoned hosts are kept, and connections per host. None of
// them protects one user from another (end-to-end encryption does); they keep the server's cost and
// size bounded.

export interface Limits {
  /** Relayed bytes per second, per client address. */
  relayRatePerAddress: number;
  /** Relayed bytes per second, in all. */
  relayRateTotal: number;
  /** Relayed bytes per day (UTC), per client address. */
  relayDailyPerAddress: number;
  /** Relayed bytes per day (UTC), in all. */
  relayDailyTotal: number;
  /** Relayed bytes per calendar month (UTC), in all: the egress budget. Kept in the database, so
   * that restarts don't reset it. */
  relayMonthlyTotal: number;
  /** Hosts registered per client address, per day (UTC). */
  registrationsPerAddress: number;
  /** Days without its bridge connecting after which a host is abandoned. */
  abandonedAfterDays: number;
  /** Abandoned hosts kept: beyond it, the longest unseen are deleted, with their devices. */
  maxAbandonedHosts: number;
  /** WebSocket connections per host: its devices' and its pairing connections (the bridge's own
   * connection replaces the previous one, and isn't counted). */
  connectionsPerHost: number;
}

const KiB = 1024;
const MiB = 1024 * KiB;
const GiB = 1024 * MiB;

/** For a relay budget of 1 GiB a month. A terminal relays a few KiB/s, more for a pane full of
 * fast output; most pairs connect directly after the punch and relay nothing at all. A day may use
 * about twice its share of the month, an address a quarter of a day's. Infinity: no limit. */
export const DEFAULT_LIMITS: Limits = {
  relayRatePerAddress: 64 * KiB,
  relayRateTotal: 256 * KiB,
  relayDailyPerAddress: 16 * MiB,
  relayDailyTotal: 64 * MiB,
  relayMonthlyTotal: 1 * GiB,
  registrationsPerAddress: 10,
  abandonedAfterDays: 30,
  maxAbandonedHosts: 1000,
  connectionsPerHost: 32,
};

/** The longest a sender is paused for, so that its heartbeat isn't missed. */
const MAX_WAIT_MS = 10_000;

/** The day, in UTC, that daily limits count in. */
export const today = (time = Date.now()) => Math.floor(time / 86_400_000);

/** The month, in UTC, that the monthly limit counts in ("2026-10"). */
export const thisMonth = (time = Date.now()) => new Date(time).toISOString().slice(0, 7);

/** Bytes over time: a token bucket for the rate (a second of burst), and a count for the day. */
export class Meter {
  private rate: number;
  private daily: number;
  private tokens: number;
  private updated: number;
  day: number;
  used = 0;

  constructor(rate: number, daily: number, time = Date.now()) {
    this.rate = rate;
    this.daily = daily;
    this.tokens = rate;
    this.updated = time;
    this.day = today(time);
  }

  /** Whether the day's budget leaves room for these bytes. */
  allows(bytes: number, time = Date.now()): boolean {
    if (today(time) !== this.day) {
      this.day = today(time);
      this.used = 0;
    }
    return this.used + bytes <= this.daily;
  }

  /** Counts the bytes; returns how long (ms) the sender should wait to keep to the rate. */
  take(bytes: number, time = Date.now()): number {
    this.used += bytes;
    this.tokens = Math.min(this.rate, this.tokens + ((time - this.updated) / 1000) * this.rate) - bytes;
    this.updated = time;
    return this.tokens >= 0 ? 0 : Math.min(MAX_WAIT_MS, (-this.tokens / this.rate) * 1000);
  }
}

/** What happens to a relayed message: its wait (ms), or refused when a budget is used up. */
export type Charge = { wait: number } | { refused: "address" | "day" | "month" };

/** The relay's meters: one per client address, one for everything, and the month's count. */
export class RelayMeters {
  private limits: Limits;
  private total: Meter;
  private addresses = new Map<string, Meter>();
  month: string;
  monthUsed = 0;

  constructor(limits: Limits, time = Date.now()) {
    this.limits = limits;
    this.total = new Meter(limits.relayRateTotal, limits.relayDailyTotal, time);
    this.month = thisMonth(time);
  }

  charge(address: string, bytes: number, time = Date.now()): Charge {
    let meter = this.addresses.get(address);
    if (!meter) {
      meter = new Meter(this.limits.relayRatePerAddress, this.limits.relayDailyPerAddress, time);
      this.addresses.set(address, meter);
    }
    if (thisMonth(time) !== this.month) {
      this.month = thisMonth(time);
      this.monthUsed = 0;
    }
    if (!meter.allows(bytes, time)) return { refused: "address" };
    if (!this.total.allows(bytes, time)) return { refused: "day" };
    if (this.monthUsed + bytes > this.limits.relayMonthlyTotal) return { refused: "month" };
    this.monthUsed += bytes;
    return { wait: Math.max(meter.take(bytes, time), this.total.take(bytes, time)) };
  }

  /** Forgets the addresses that relayed nothing today. */
  sweep(time = Date.now()) {
    for (const [address, meter] of this.addresses) {
      if (meter.day !== today(time)) this.addresses.delete(address);
    }
  }
}

/** Counts events per key per day (UTC), eg. registrations per address. */
export class DailyCounter {
  private max: number;
  private counts = new Map<string, { day: number; count: number }>();

  constructor(max: number) {
    this.max = max;
  }

  /** Counts one, if the key has any left today. */
  take(key: string, time = Date.now()): boolean {
    const day = today(time);
    const entry = this.counts.get(key);
    const count = entry?.day === day ? entry.count : 0;
    if (count >= this.max) return false;
    this.counts.set(key, { day, count: count + 1 });
    return true;
  }

  sweep(time = Date.now()) {
    for (const [key, entry] of this.counts) {
      if (entry.day !== today(time)) this.counts.delete(key);
    }
  }
}

/** The key that per-address limits count by: an IPv4 address, or an IPv6 address's /64, which is
 * what one subscriber usually gets. */
export function addressKey(ip: string): string {
  const v4 = /^(?:::ffff:)?(\d+\.\d+\.\d+\.\d+)$/i.exec(ip);
  if (v4) return v4[1];
  if (!ip.includes(":")) return ip;
  const address = ip.split("%")[0].toLowerCase();
  const [head, tail] = address.split("::");
  const left = head ? head.split(":") : [];
  const right = tail ? tail.split(":") : [];
  const groups = tail === undefined ? left : [...left, ...Array(Math.max(0, 8 - left.length - right.length)).fill("0"), ...right];
  return groups.slice(0, 4).map((group) => parseInt(group || "0", 16).toString(16)).join(":") + "::/64";
}

/** A size or count from the environment: "512K", "1M", "20G" (powers of 1024), a plain number, or
 * "off" for no limit. */
export function parseLimit(value: string | undefined, fallback: number): number {
  if (value === undefined || value.trim() === "") return fallback;
  const text = value.trim().toLowerCase();
  if (text === "off") return Infinity;
  const match = /^(\d+(?:\.\d+)?)\s*([kmg]?)i?b?$/.exec(text);
  if (!match) throw new Error(`invalid limit: ${value}`);
  const unit = { "": 1, k: KiB, m: MiB, g: GiB }[match[2] as "" | "k" | "m" | "g"];
  return Math.round(Number(match[1]) * unit);
}
