// Starts the signaling server, configured by environment variables:
//
//   ZRS_PORT                 port to listen on (8787)
//   ZRS_HOST                 address to listen on (all)
//   ZRS_TLS_PORT             HTTPS and WSS port (8443), when ZRS_TLS_CERT and ZRS_TLS_KEY are set
//   ZRS_TLS_CERT             certificate chain (PEM: the server's, then the intermediate CA's)
//   ZRS_TLS_KEY              its private key (PEM)
//   ZRS_PUNCH_PORT           TCP rendezvous port for hole punching (8788; "off" to turn it off)
//   ZRS_DB                   SQLite database (./zellij-remote.db)
//   ZRS_REGISTRATION_KEY     when set, registering a host needs it
//   ZRS_FCM_SERVICE_ACCOUNT  Firebase service account JSON, to push to the mobile app
//   ZRS_TIMELINE_URL         Pebble timeline API (https://timeline-api.rebble.io)
//   ZRS_TRUST_PROXY          "1": client addresses from X-Forwarded-For (only behind a proxy)
//
// Limits, for a server open to the public (sizes in bytes, or 512K, 1M, 20G; "off": no limit):
//
//   ZRS_RELAY_RATE_PER_IP    relayed bytes per second per client address (64K)
//   ZRS_RELAY_RATE_TOTAL     relayed bytes per second in all (256K)
//   ZRS_RELAY_DAILY_PER_IP   relayed bytes per day (UTC) per client address (16M)
//   ZRS_RELAY_DAILY_TOTAL    relayed bytes per day (UTC) in all (64M)
//   ZRS_RELAY_MONTHLY_TOTAL  relayed bytes per month (UTC) in all, kept across restarts (1G)
//   ZRS_REGISTRATIONS_PER_IP hosts registered per day per client address (10)
//   ZRS_ABANDONED_DAYS       days without its bridge connecting before a host is abandoned (30)
//   ZRS_MAX_ABANDONED_HOSTS  abandoned hosts kept; the longest unseen beyond it are deleted (1000)
//   ZRS_CONNECTIONS_PER_HOST WebSocket connections per host, besides its bridge's (32)
//
// (A client address is an IPv4 address or an IPv6 /64.)
//
// The certificates come from Zellij Remote's own CA, whose root is built into the clients (see
// remote/docs/TLS.md). Plain HTTP stays for the Pebble app, which cannot trust a private root; the
// payload is end-to-end encrypted either way. The rendezvous port must be reachable directly (plain TCP: it only carries single-use tickets
// and addresses).

import { existsSync, readFileSync } from "node:fs";
import { startServer } from "./server.ts";
import { Pusher } from "./push.ts";
import { DEFAULT_LIMITS, parseLimit } from "./limits.ts";

const env = process.env;
// (until a certificate is issued, scripts/remote-pki.ps1 issue: plain HTTP only)
const tls =
  env.ZRS_TLS_CERT && env.ZRS_TLS_KEY && existsSync(env.ZRS_TLS_CERT) && existsSync(env.ZRS_TLS_KEY)
    ? {
        port: Number(env.ZRS_TLS_PORT ?? 8443),
        cert: readFileSync(env.ZRS_TLS_CERT),
        key: readFileSync(env.ZRS_TLS_KEY),
      }
    : undefined;
const server = await startServer({
  port: Number(env.ZRS_PORT ?? 8787),
  host: env.ZRS_HOST || undefined,
  databasePath: env.ZRS_DB ?? "zellij-remote.db",
  tls,
  punchPort: env.ZRS_PUNCH_PORT === "off" ? undefined : Number(env.ZRS_PUNCH_PORT ?? 8788),
  registrationKey: env.ZRS_REGISTRATION_KEY || undefined,
  trustProxy: env.ZRS_TRUST_PROXY === "1",
  limits: {
    relayRatePerAddress: parseLimit(env.ZRS_RELAY_RATE_PER_IP, DEFAULT_LIMITS.relayRatePerAddress),
    relayRateTotal: parseLimit(env.ZRS_RELAY_RATE_TOTAL, DEFAULT_LIMITS.relayRateTotal),
    relayDailyPerAddress: parseLimit(env.ZRS_RELAY_DAILY_PER_IP, DEFAULT_LIMITS.relayDailyPerAddress),
    relayDailyTotal: parseLimit(env.ZRS_RELAY_DAILY_TOTAL, DEFAULT_LIMITS.relayDailyTotal),
    relayMonthlyTotal: parseLimit(env.ZRS_RELAY_MONTHLY_TOTAL, DEFAULT_LIMITS.relayMonthlyTotal),
    registrationsPerAddress: parseLimit(env.ZRS_REGISTRATIONS_PER_IP, DEFAULT_LIMITS.registrationsPerAddress),
    abandonedAfterDays: parseLimit(env.ZRS_ABANDONED_DAYS, DEFAULT_LIMITS.abandonedAfterDays),
    maxAbandonedHosts: parseLimit(env.ZRS_MAX_ABANDONED_HOSTS, DEFAULT_LIMITS.maxAbandonedHosts),
    connectionsPerHost: parseLimit(env.ZRS_CONNECTIONS_PER_HOST, DEFAULT_LIMITS.connectionsPerHost),
  },
  pusher: new Pusher({
    serviceAccountPath: env.ZRS_FCM_SERVICE_ACCOUNT || undefined,
    timelineUrl: env.ZRS_TIMELINE_URL || undefined,
  }),
});

for (const signal of ["SIGINT", "SIGTERM"] as const) {
  process.on(signal, async () => {
    await server.close();
    process.exit(0);
  });
}
