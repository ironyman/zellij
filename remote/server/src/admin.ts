// Shows what the running server sees, on the machine it runs on (the status is only served on
// loopback). Installed as `zellij-remote-admin` by scripts/remote-server-deploy.ps1:
//
//   zellij-remote-admin                  connected bridges, their devices, and recent punches
//   zellij-remote-admin bridges          connected bridges and their devices
//   zellij-remote-admin punches [N]      the last N punches (20)
//   zellij-remote-admin json             the raw status
//
// It reads ZRS_PORT (8787) from the environment, as the server does.

import { bytes, duration, type PunchRecord } from "./server.ts";

interface Connection {
  address: string;
  since: number;
  relayed_in: number;
  relayed_out: number;
  punches: number;
}

interface Status {
  now: number;
  started: number;
  punch_port: number | null;
  relay_month: { month: string; bytes: number; budget: number | null };
  bridges: (Connection & {
    id: string;
    name: string;
    pairing_connections: number;
    devices: { id: string; name: string; platform: string; seen: number; connections: Connection[] }[];
  })[];
  orphans: { id: string; name: string; host_id: string; host_name: string; connections: Connection[] }[];
  punches: PunchRecord[];
}

const port = Number(process.env.ZRS_PORT ?? 8787);
const [command = "all", arg] = process.argv.slice(2);

async function fetchStatus(): Promise<Status> {
  const url = `http://127.0.0.1:${port}/v1/admin/status`;
  let response: Response;
  try {
    response = await fetch(url);
  } catch (e) {
    throw new Error(`the server does not answer on ${url} (is zellij-remote running? ${e})`);
  }
  if (!response.ok) throw new Error(`${url}: ${response.status} ${await response.text()} (an older server has no status: deploy)`);
  return (await response.json()) as Status;
}

const ago = (now: number, ms: number) => `${duration(now - ms)} ago`;
const relayed = (c: Connection) => (c.relayed_in || c.relayed_out ? `relayed ${bytes(c.relayed_in)} in / ${bytes(c.relayed_out)} out` : "nothing relayed");

function printBridges(status: Status) {
  const { now } = status;
  const budget = status.relay_month.budget === null ? "no budget" : `of ${bytes(status.relay_month.budget)}`;
  console.log(
    `server up ${duration(now - status.started)}, rendezvous port ${status.punch_port ?? "off"}, ` +
      `relayed ${bytes(status.relay_month.bytes)} ${budget} in ${status.relay_month.month}`,
  );
  console.log(`\n${status.bridges.length} bridge${status.bridges.length === 1 ? "" : "s"} connected`);
  for (const bridge of status.bridges) {
    const pairing = bridge.pairing_connections ? `, ${bridge.pairing_connections} pairing connection(s)` : "";
    console.log(`\n  ${bridge.name} (${bridge.id})`);
    console.log(`    from ${bridge.address}, for ${duration(now - bridge.since)}, ${relayed(bridge)}, ${bridge.punches} punches${pairing}`);
    if (bridge.devices.length === 0) console.log("    no paired devices");
    for (const device of bridge.devices) {
      const head = `    - ${device.name} (${device.platform}, ${device.id})`;
      if (device.connections.length === 0) {
        console.log(`${head}: offline, seen ${ago(now, device.seen * 1000)}`);
        continue;
      }
      console.log(`${head}: ${device.connections.length} connection(s)`);
      for (const c of device.connections) {
        console.log(`        from ${c.address}, for ${duration(now - c.since)}, ${relayed(c)}, ${c.punches} punches`);
      }
    }
  }
  if (status.orphans.length) {
    console.log(`\n${status.orphans.length} device(s) connected whose bridge is not`);
    for (const device of status.orphans) {
      console.log(`  - ${device.name} (${device.id}) of ${device.host_name} (${device.host_id}): ${device.connections.map((c) => c.address).join(", ")}`);
    }
  }
}

function printPunches(status: Status, count: number) {
  const { now } = status;
  const punches = status.punches.slice(0, count);
  console.log(`\nlast ${punches.length} punch${punches.length === 1 ? "" : "es"} (newest first; "exchanged" = both sides got the addresses, not that the direct link held)`);
  const names = new Map<string, string>();
  for (const bridge of status.bridges) {
    names.set(bridge.id, bridge.name);
    for (const device of bridge.devices) names.set(device.id, device.name);
  }
  for (const p of punches) {
    const took = p.took === undefined ? "" : ` in ${p.took} ms`;
    console.log(`  ${p.id}  ${ago(now, p.started).padEnd(12)} ${names.get(p.deviceId) ?? p.deviceId} -> ${names.get(p.hostId) ?? p.hostId}: ${p.outcome}${took}`);
    if (p.device) console.log(`      device  public ${p.device.public}  local ${p.device.local ?? "?"}`);
    if (p.host) console.log(`      bridge  public ${p.host.public}  local ${p.host.local ?? "?"}`);
  }
}

try {
  const status = await fetchStatus();
  switch (command) {
    case "all":
      printBridges(status);
      printPunches(status, 10);
      break;
    case "bridges":
      printBridges(status);
      break;
    case "punches":
      printPunches(status, Number(arg ?? 20));
      break;
    case "json":
      console.log(JSON.stringify(status, null, 2));
      break;
    default:
      console.error(`unknown command ${command}: bridges, punches [N], json, or none for all`);
      process.exit(2);
  }
} catch (e) {
  console.error(e instanceof Error ? e.message : e);
  process.exit(1);
}
