<#
.SYNOPSIS
    Deploys the Zellij Remote signaling server (remote/server) to a machine set up by
    remote-server-setup.ps1, and restarts it.

.DESCRIPTION
    Sets the machine up first when it is not (remote-server-setup.ps1: Node.js, the service,
    logind, the firewall, the TLS certificate), so it is all a new machine needs. Then it runs the
    server's tests, copies its sources to /opt/zellij-remote/app over ssh, installs its
    dependencies there, restarts the zellij-remote service, and checks that it answers, on the
    machine and from here.

.PARAMETER Target
    The ssh destination: a Host from ~/.ssh/config or user@host. Defaults to the current user at 34.27.220.175.

.PARAMETER SkipTests
    Deploy without running the server's tests first.

.PARAMETER NoSetup
    Never run the setup (remote-server-setup.ps1 passes it, having just run).

.PARAMETER Logs
    Only show the service's recent log (journalctl) and status; deploy nothing. With -Follow,
    keep showing it as it comes (Ctrl+C to stop): connections, punches and their outcomes.

.PARAMETER Follow
    -Logs: follow the log live.

.PARAMETER Lines
    -Logs: how many lines of the log to show (50).

.PARAMETER Bridges
    Only show what the running server sees, deploy nothing: the connected bridges (from where, for
    how long, what they relayed), their devices' connections, and the last punches with the
    addresses each side was seen at. It runs zellij-remote-admin on the machine, which the deploy
    installs; -Admin passes it other arguments ("punches 50", "json").

.PARAMETER Admin
    -Bridges: the arguments for zellij-remote-admin.

.PARAMETER Test
    Only check the server from outside, as the clients reach it, without logging in: HTTPS
    against the pinned root (and that it says it is up), plain HTTP, the rendezvous port and ssh.
    Exits with 1 when a check fails. -Port, -TlsPort and -PunchPort say which ports to check.

.PARAMETER Port
    -Test: the plain HTTP port.

.PARAMETER TlsPort
    -Test: the HTTPS port.

.PARAMETER PunchPort
    -Test: the rendezvous port.

.PARAMETER Status
    Only show diagnostics, deploy nothing: the service, versions, setup, configuration (secrets
    hidden), the certificate, listening ports, the server's own health checks, the database's
    hosts and devices, logind and the firewall, resources, recent errors, and whether each port
    can be reached from here.

.EXAMPLE
    .\scripts\remote-server-deploy.ps1

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Logs

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Status

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Bridges

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Bridges -Admin 'punches 50'

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Logs -Follow

.EXAMPLE
    .\scripts\remote-server-deploy.ps1 -Test
#>
[CmdletBinding()]
param(
    [string]$Target = "$env:USERNAME@34.27.220.175",
    [switch]$SkipTests,
    [switch]$NoSetup,
    [switch]$Logs,
    [switch]$Follow,
    [int]$Lines = 50,
    [switch]$Bridges,
    [string]$Admin = '',
    [switch]$Status,
    [switch]$Test,
    [int]$Port = 8787,
    [int]$TlsPort = 8443,
    [int]$PunchPort = 8788
)

$ErrorActionPreference = 'Stop'
# Runs the script it is sent as root. It reads all of it before running it (with `bash -s`, a
# command that reads stdin, such as loginctl, would swallow the rest of the script), without the
# carriage returns PowerShell adds when piping to a program (`touch x` would make "x\r").
# No double quotes in it: Windows PowerShell 5.1 strips them from a native command's arguments, which
# split the script into words ("!: -c: line 2: syntax error").
$RemoteBash = 'f=$(mktemp) && tr -d ''\r'' > $f && sudo bash $f; r=$?; rm -f $f; exit $r'
$repo = Split-Path -Parent $PSScriptRoot
$server = Join-Path $repo 'remote\server'

function Invoke-Remote([string]$Script) {
    ($Script -replace "`r`n", "`n") | ssh -o ConnectTimeout=30 $Target $RemoteBash
    if ($LASTEXITCODE -ne 0) { throw "the command on $Target failed (exit code $LASTEXITCODE)" }
}

# The address clients use: the Target's host name (from ~/.ssh/config, if it is a Host there).
function Get-ServerHost {
    ((ssh -G $Target | Select-String '^hostname ').ToString() -split ' ')[1]
}

# Checks the server from outside, as the clients reach it: HTTPS against the root they pin (and
# that it says it is up), plain HTTP, the rendezvous port, and ssh. Returns whether all passed.
function Test-External([string]$HostName, [string]$Http, [string]$Https, [string]$Punch) {
    $root = Join-Path $repo 'zellij-remote\certs\root.pem'
    $allPassed = $true
    $report = {
        param([string]$Name, [string]$Where, [bool]$Passed, [string]$Detail)
        $mark = if ($Passed) { 'ok  ' } else { 'FAIL' }
        $color = if ($Passed) { 'Green' } else { 'Red' }
        Write-Host ("  {0} {1,-6} {2,-42} {3}" -f $mark, $Name, $Where, $Detail) -ForegroundColor $color
    }
    $probe = {
        param([string]$Url)
        # (--ssl-no-revoke: Windows' curl checks revocation, and the private CA publishes no list)
        $body = curl.exe -sS --max-time 8 --ssl-no-revoke --cacert $root $Url 2>&1
        $code = $LASTEXITCODE
        $global:LASTEXITCODE = 0
        $text = ($body | ForEach-Object { "$_" }) -join ' '
        $up = $false
        if ($code -eq 0) { try { $up = [bool](($text | ConvertFrom-Json).ok) } catch {} }
        [pscustomobject]@{ Up = $up; Detail = if ($code -eq 0) { $text } else { "curl exit code ${code}: $text" } }
    }
    $tcpOpen = {
        param([string]$Name, [int]$Port)
        $client = [Net.Sockets.TcpClient]::new()
        try { $client.ConnectAsync($Name, $Port).Wait(5000) -and $client.Connected } catch { $false } finally { $client.Dispose() }
    }

    if ($Https -and $Https -ne 'none') {
        $result = & $probe "https://${HostName}:$Https/v1/health"
        & $report 'https' "https://${HostName}:$Https" $result.Up $result.Detail
        $allPassed = $allPassed -and $result.Up
    }
    if ($Http) {
        $result = & $probe "http://${HostName}:$Http/v1/health"
        & $report 'http' "http://${HostName}:$Http" $result.Up $result.Detail
        $allPassed = $allPassed -and $result.Up
    }
    if ($Punch -and $Punch -ne 'off') {
        $open = & $tcpOpen $HostName ([int]$Punch)
        & $report 'punch' "${HostName}:$Punch (tcp)" $open $(if ($open) { 'accepts connections' } else { 'no connection' })
        $allPassed = $allPassed -and $open
    }
    $sshOpen = & $tcpOpen $HostName 22
    & $report 'ssh' "${HostName}:22 (tcp)" $sshOpen $(if ($sshOpen) { 'accepts connections' } else { 'no connection' })

    $fingerprint = [Security.Cryptography.X509Certificates.X509Certificate2]::new($root).GetCertHashString('SHA256')
    Write-Host "  pinned root: zellij-remote\certs\root.pem, sha256 $fingerprint"
    if (-not $allPassed) {
        Write-Host '  A port that the server listens on (see -Status) but that fails here is blocked by the cloud'
        Write-Host '  firewall (Google Cloud: gcloud compute firewall-rules create zellij-remote --allow tcp:8443,tcp:8787,tcp:8788);'
        Write-Host '  a certificate error means the server''s certificate is not from the pinned root (remote-pki.ps1 issue).'
    }
    $allPassed
}

if ($Test) {
    $hostName = Get-ServerHost
    Write-Host "Checking $hostName from here..."
    $passed = Test-External $hostName "$Port" "$TlsPort" "$PunchPort"
    if ($passed) { Write-Host 'The server is up and reachable.' -ForegroundColor Green; exit 0 }
    Write-Host 'Some checks failed.' -ForegroundColor Red
    exit 1
}

if ($Status) {
    Write-Host "== $Target"
    Invoke-Remote @'
BASE=/opt/zellij-remote
ENV=/etc/zellij-remote/env
section() { printf '\n== %s\n' "$1"; }

section "machine"
echo "host      $(hostname) ($(. /etc/os-release; echo "$PRETTY_NAME"), $(uname -r), $(uname -m))"
echo "time      $(date -u '+%Y-%m-%d %H:%M:%S UTC')"
echo "up        $(uptime -p)"

section "service"
echo "active    $(systemctl is-active zellij-remote) (enabled: $(systemctl is-enabled zellij-remote 2>/dev/null))"
systemctl show zellij-remote -p MainPID -p ActiveEnterTimestamp -p NRestarts -p MemoryCurrent -p ExecMainStatus --no-pager | sed 's/^/          /'
echo "node      $("$BASE/node/bin/node" -v 2>/dev/null || echo missing)"
echo "app       version $(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' "$BASE/app/package.json" 2>/dev/null | head -1), deployed $(date -u -r "$BASE/app" '+%Y-%m-%d %H:%M UTC' 2>/dev/null)"
echo "setup     $([ -f /etc/zellij-remote/setup-v1 ] && echo "done ($(date -u -r /etc/zellij-remote/setup-v1 '+%Y-%m-%d %H:%M UTC'))" || echo 'not done (no /etc/zellij-remote/setup-v1)')"

section "configuration ($ENV, secrets hidden)"
sed -E 's/^(ZRS_REGISTRATION_KEY=).+/\1(set)/' "$ENV" | grep -v '^#' | grep -v '^$' | sed 's/^/          /'
. "$ENV"

section "certificate"
if [ -f "${ZRS_TLS_CERT:-/none}" ]; then
    openssl x509 -in "$ZRS_TLS_CERT" -noout -subject -issuer -enddate -ext subjectAltName 2>/dev/null | sed 's/^/          /'
    END=$(date -d "$(openssl x509 -in "$ZRS_TLS_CERT" -noout -enddate | cut -d= -f2)" +%s)
    echo "          $(( (END - $(date +%s)) / 86400 )) days left (renew: scripts\\remote-pki.ps1 issue)"
    echo "          chain: $(grep -c 'BEGIN CERTIFICATE' "$ZRS_TLS_CERT") certificates; key $(stat -c '%U:%G %a' "$ZRS_TLS_KEY" 2>/dev/null || echo missing)"
    if cmp -s <(openssl x509 -in "$ZRS_TLS_CERT" -noout -pubkey) <(openssl pkey -in "$ZRS_TLS_KEY" -pubout 2>/dev/null); then
        echo "          the key matches the certificate"
    else
        echo "          THE KEY DOES NOT MATCH THE CERTIFICATE"
    fi
else
    echo "          none (plain HTTP only): scripts\\remote-pki.ps1 issue"
fi

section "listening"
# (by the service's process: node names its thread "MainThread")
MAIN=$(systemctl show -p MainPID --value zellij-remote)
ss -ltnp 2>/dev/null | awk -v pid="pid=$MAIN," 'NR==1 || index($0, pid)' | sed 's/^/          /'

section "health (from the server itself)"
echo "http      $(curl -fsS --max-time 5 "http://127.0.0.1:$ZRS_PORT/v1/health" 2>&1)"
if [ -f "${ZRS_TLS_CERT:-/none}" ]; then
    NAME=$(openssl x509 -in "$ZRS_TLS_CERT" -noout -ext subjectAltName | grep -oE '(IP Address|DNS):[^,]+' | head -1 | cut -d: -f2)
    echo "https     $(curl -fsS --max-time 5 -k --resolve "$NAME:$ZRS_TLS_PORT:127.0.0.1" "https://$NAME:$ZRS_TLS_PORT/v1/health" 2>&1)"
fi
if [ "${ZRS_PUNCH_PORT:-off}" != off ]; then
    if timeout 3 bash -c "exec 3<>/dev/tcp/127.0.0.1/$ZRS_PUNCH_PORT" 2>/dev/null; then
        echo "punch     port $ZRS_PUNCH_PORT accepts connections"
    else
        echo "punch     port $ZRS_PUNCH_PORT DOES NOT ACCEPT CONNECTIONS"
    fi
fi

section "connected (zellij-remote-admin)"
if command -v zellij-remote-admin >/dev/null; then
    zellij-remote-admin 2>&1 | sed 's/^/          /'
else
    echo "          zellij-remote-admin is not installed yet (deploy installs it)"
fi

section "database ($ZRS_DB)"
if [ -f "$ZRS_DB" ]; then
    ls -la "$ZRS_DB"* | awk '{print "          " $5 " bytes  " $9}'
    "$BASE/node/bin/node" --no-warnings --input-type=module -e '
        import { DatabaseSync } from "node:sqlite";
        const db = new DatabaseSync(process.argv[1], { readOnly: true });
        const now = Math.floor(Date.now() / 1000);
        const ago = (t) => {
            const s = now - t;
            return s < 120 ? s + "s ago" : s < 7200 ? Math.round(s / 60) + "m ago" : s < 172800 ? Math.round(s / 3600) + "h ago" : Math.round(s / 86400) + "d ago";
        };
        const tables = db.prepare("SELECT name FROM sqlite_master WHERE type = ?").all("table").map((t) => t.name);
        if (tables.includes("relay_usage")) {
            const month = new Date().toISOString().slice(0, 7);
            const bytes = db.prepare("SELECT bytes FROM relay_usage WHERE month = ?").get(month)?.bytes ?? 0;
            console.log(`relayed in ${month}: ${(bytes / 1048576).toFixed(1)} MiB (saved every minute; the budget is ZRS_RELAY_MONTHLY_TOTAL, 1G by default)`);
        }
        const seen = db.prepare("PRAGMA table_info(hosts)").all().some((c) => c.name === "seen");
        const hosts = db.prepare(`SELECT id, name, created, ${seen ? "seen" : "created AS seen"} FROM hosts ORDER BY created`).all();
        console.log(`hosts: ${hosts.length}`);
        for (const h of hosts) {
            console.log(`  ${h.id}  ${h.name}  registered ${ago(h.created)}, bridge seen ${ago(h.seen)}`);
            const devices = db.prepare("SELECT id, name, platform, push_kind, paired, seen FROM devices WHERE host_id = ? ORDER BY paired").all(h.id);
            for (const d of devices) {
                console.log(`    device ${d.id}  ${d.name} (${d.platform})  paired ${ago(d.paired)}, seen ${ago(d.seen)}, push ${d.push_kind ?? "none"}`);
            }
        }
        console.log(`pairing codes waiting: ${db.prepare("SELECT count(*) AS n FROM pairing_codes WHERE expires > ?").get(now).n}`);
    ' "$ZRS_DB" 2>&1 | sed 's/^/          /'
else
    echo "          no database yet"
fi

section "keeping user programs after logout"
echo "          KillUserProcesses: $(busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager KillUserProcesses 2>/dev/null | cut -d' ' -f2)"
echo "          lingering: $(ls /var/lib/systemd/linger 2>/dev/null | tr '\n' ' ')"

section "firewall (on the machine; the cloud's is separate)"
if systemctl is-active --quiet firewalld; then
    echo "          firewalld: $(firewall-cmd --list-ports)"
elif command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
    ufw status | sed 's/^/          /'
elif command -v iptables >/dev/null; then
    echo "          iptables INPUT policy $(iptables -S INPUT | head -1 | cut -d' ' -f3)"
    for p in $ZRS_PORT ${ZRS_TLS_PORT:-} ${ZRS_PUNCH_PORT:-}; do
        [ "$p" = off ] && continue
        if iptables -C INPUT -p tcp -m state --state NEW --dport "$p" -j ACCEPT 2>/dev/null; then
            echo "          $p/tcp accepted"
        else
            echo "          $p/tcp no ACCEPT rule"
        fi
    done
else
    echo "          none"
fi

section "resources"
echo "          load $(cut -d' ' -f1-3 /proc/loadavg); memory $(free -m | awk '/Mem:/ {print $3 " of " $2 " MB used"}'); disk / $(df -h / | awk 'NR==2 {print $5 " used, " $4 " free"}')"

section "warnings and errors (24h)"
journalctl -u zellij-remote --since "-24h" --no-pager -p warning -o short-iso 2>/dev/null | tail -15 | sed 's/^/          /'

section "recent log"
journalctl -u zellij-remote --no-pager -n 15 -o short-iso | sed 's/^/          /'
'@

    Write-Host "`n== from here"
    $ports = (Invoke-Remote '. /etc/zellij-remote/env; [ -f "${ZRS_TLS_CERT:-/none}" ] && T=${ZRS_TLS_PORT:-none} || T=none; echo "$ZRS_PORT $T ${ZRS_PUNCH_PORT:-off}"' |
        Select-Object -Last 1).Trim() -split ' '
    Test-External (Get-ServerHost) $ports[0] $ports[1] $ports[2] | Out-Null
    return
}

if ($Logs) {
    if ($Follow) {
        # (a terminal, so that Ctrl+C stops journalctl on the machine too)
        ssh -t -o ConnectTimeout=30 $Target "sudo journalctl --no-pager -u zellij-remote -n $Lines -f -o short-iso"
        return
    }
    Invoke-Remote "systemctl --no-pager status zellij-remote || true; journalctl --no-pager -u zellij-remote -n $Lines -o short-iso"
    return
}

if ($Bridges) {
    if ($Admin -notmatch '^[A-Za-z0-9 ]*$') { throw "-Admin takes plain words and numbers, such as 'punches 50'" }
    Invoke-Remote @"
if ! command -v zellij-remote-admin >/dev/null; then
    echo 'zellij-remote-admin is not installed: deploy first (.\scripts\remote-server-deploy.ps1)'
    exit 1
fi
zellij-remote-admin $Admin
"@
    return
}

# a new machine, one whose setup failed, or one set up by an older setup script: set it up, which
# deploys too (the setup script writes the marker when it is done; bump it when setup changes)
$setUp = '[ -f /etc/zellij-remote/setup-v1 ] && echo yes || echo no'
$state = ssh -o ConnectTimeout=30 $Target $setUp
if ($LASTEXITCODE -ne 0) { throw "could not reach $Target over ssh" }
if (($state | Select-Object -Last 1).Trim() -ne 'yes') {
    if ($NoSetup) { throw "$Target is still not set up (no /etc/zellij-remote/setup-v1): see the setup's output above" }
    Write-Host "$Target is not set up yet: setting it up first."
    & (Join-Path $PSScriptRoot 'remote-server-setup.ps1') -Target $Target -SkipTests:$SkipTests
    return
}

if (-not $SkipTests) {
    Write-Host 'Running the server tests...'
    Push-Location $server
    try {
        if (-not (Test-Path node_modules)) { npm install --no-fund --no-audit | Out-Host }
        npm test | Out-Host
        if ($LASTEXITCODE -ne 0) { throw 'the server tests failed (-SkipTests deploys anyway)' }
    } finally {
        Pop-Location
    }
}

$archive = Join-Path ([IO.Path]::GetTempPath()) 'zellij-remote-server.tgz'
tar -czf $archive -C $server src package.json package-lock.json
if ($LASTEXITCODE -ne 0) { throw 'packing the server failed' }

Write-Host "Copying to $Target..."
scp -q -o ConnectTimeout=30 $archive "${Target}:/tmp/zellij-remote-server.tgz"
if ($LASTEXITCODE -ne 0) { throw "copying to $Target failed" }
Remove-Item $archive

Write-Host 'Installing and restarting...'
Invoke-Remote @'
set -euo pipefail
BASE=/opt/zellij-remote
[ -x "$BASE/node/bin/node" ] || { echo "not set up: run scripts/remote-server-setup.ps1 first"; exit 1; }
export PATH="$BASE/node/bin:$PATH"
rm -rf "$BASE/app.new"
mkdir "$BASE/app.new"
tar -xzf /tmp/zellij-remote-server.tgz -C "$BASE/app.new"
rm /tmp/zellij-remote-server.tgz
(cd "$BASE/app.new" && npm ci --omit=dev --ignore-scripts --no-fund --no-audit --no-update-notifier --loglevel=error)
chown -R root:root "$BASE/app.new"
rm -rf "$BASE/app.old"
[ -d "$BASE/app" ] && mv "$BASE/app" "$BASE/app.old"
mv "$BASE/app.new" "$BASE/app"
command -v restorecon >/dev/null && restorecon -R "$BASE/app" || true
# what the running server sees (its status is only served on loopback): sudo zellij-remote-admin
cat > /usr/local/bin/zellij-remote-admin <<'ADMIN'
#!/bin/sh
# Shows the connected bridges, their devices and recent punches (see remote/server/src/admin.ts).
[ -r /etc/zellij-remote/env ] || { echo "cannot read /etc/zellij-remote/env: run it with sudo" >&2; exit 1; }
set -a; . /etc/zellij-remote/env; set +a
exec /opt/zellij-remote/node/bin/node /opt/zellij-remote/app/src/admin.ts "$@"
ADMIN
chmod 755 /usr/local/bin/zellij-remote-admin
systemctl restart zellij-remote

. /etc/zellij-remote/env
for i in $(seq 1 20); do
    if curl -fsS "http://127.0.0.1:$ZRS_PORT/v1/health" >/dev/null 2>&1; then
        echo "zellij-remote is running (node $(node -v), port $ZRS_PORT, rendezvous port $ZRS_PUNCH_PORT)"
        exit 0
    fi
    sleep 0.5
done
echo "zellij-remote did not start:"
journalctl --no-pager -u zellij-remote -n 30
exit 1
'@

# what Zellij, the apps and the Pebble app see
$ports = (Invoke-Remote '. /etc/zellij-remote/env; [ -f "${ZRS_TLS_CERT:-/none}" ] && T=${ZRS_TLS_PORT:-none} || T=none; echo "$ZRS_PORT $T ${ZRS_PUNCH_PORT:-off}"' |
    Select-Object -Last 1).Trim() -split ' '
Write-Host 'Checking it from here...'
Test-External (Get-ServerHost) $ports[0] $ports[1] $ports[2] | Out-Null
if ($ports[1] -eq 'none') { Write-Warning 'No TLS certificate on the server yet: .\scripts\remote-pki.ps1 issue' }
