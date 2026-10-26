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
//
// The certificates come from Zellij Remote's own CA, whose root is built into the clients (see
// remote/docs/TLS.md). Plain HTTP stays for the Pebble app, which cannot trust a private root; the
// payload is end-to-end encrypted either way. The rendezvous port must be reachable directly (plain TCP: it only carries single-use tickets
// and addresses).

import { existsSync, readFileSync } from "node:fs";
import { startServer } from "./server.ts";
import { Pusher } from "./push.ts";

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
