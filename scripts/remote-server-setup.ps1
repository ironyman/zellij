<#
.SYNOPSIS
    Sets up a Linux machine (over ssh) to run the Zellij Remote signaling server as a systemd
    service, then deploys it.

.DESCRIPTION
    remote-server-deploy.ps1 runs it when the machine is not set up yet, so a first deploy is
    enough; afterwards deploying only updates the server. It is safe to run again: it keeps the
    existing configuration (/etc/zellij-remote/env) unless told otherwise.

    On the machine (with sudo) it:
      - installs Node.js 24 (the official build, in /opt/zellij-remote/node)
      - creates the zellij-remote system user and /var/lib/zellij-remote (the database)
      - writes /etc/zellij-remote/env (the server's ZRS_* settings)
      - installs and enables the zellij-remote systemd service
      - keeps the ssh user's programs running after they log out (tmux, zellij sessions):
        logind's KillUserProcesses=no, and lingering for the user (their systemd user instance
        and its services stay up without a login)
      - opens the HTTP, HTTPS and rendezvous ports in the firewall (firewalld, ufw or iptables)
    then deploys the server and issues its TLS certificate (remote-pki.ps1 issue: the key is made
    on the server, and signed by Zellij Remote's intermediate CA here).

    Cloud providers usually have a firewall of their own as well (on Google Cloud: VPC firewall
    rules), where TCP ports 8443, 8787 and 8788 must be allowed too.

.PARAMETER Target
    The ssh destination: a Host from ~/.ssh/config or user@host. Defaults to the current user at 34.27.220.175.

.PARAMETER Port
    The plain HTTP and WebSocket port (ZRS_PORT), for the Pebble app.

.PARAMETER TlsPort
    The HTTPS and WSS port (ZRS_TLS_PORT), for Zellij and the mobile app.

.PARAMETER PunchPort
    The TCP rendezvous port for hole punching (ZRS_PUNCH_PORT).

.PARAMETER RegistrationKey
    When given, registering a machine with the server needs this key (the bridge's setup asks for
    it, or reads ZELLIJ_REMOTE_REGISTRATION_KEY). Without it, anyone may register.

.PARAMETER Reconfigure
    Write /etc/zellij-remote/env again even if it exists (the database is kept).

.PARAMETER NoDeploy
    Only set the machine up; do not deploy the server or issue its certificate.

.PARAMETER SkipTests
    Deploy without running the server's tests first.

.EXAMPLE
    .\scripts\remote-server-setup.ps1

.EXAMPLE
    .\scripts\remote-server-setup.ps1 -Target admin@34.27.220.175 -RegistrationKey (New-Guid)
#>
[CmdletBinding()]
param(
    [string]$Target = "$env:USERNAME@34.27.220.175",
    [int]$Port = 8787,
    [int]$TlsPort = 8443,
    [int]$PunchPort = 8788,
    [string]$RegistrationKey = '',
    [switch]$Reconfigure,
    [switch]$NoDeploy,
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
# Runs the script it is sent as root. It reads all of it before running it (with `bash -s`, a
# command that reads stdin, such as loginctl, would swallow the rest of the script), without the
# carriage returns PowerShell adds when piping to a program (`touch x` would make "x\r").
# No double quotes in it: Windows PowerShell 5.1 strips them from a native command's arguments.
$RemoteBash = 'f=$(mktemp) && tr -d ''\r'' > $f && sudo bash $f; r=$?; rm -f $f; exit $r'

if ($RegistrationKey -notmatch '^[A-Za-z0-9._-]*$') {
    throw 'The registration key may only have letters, digits, dots, dashes and underscores.'
}

# (runs as root on the machine; the values are put in by PowerShell below)
$script = @'
set -euo pipefail

PORT=__PORT__
TLS_PORT=__TLS_PORT__
PUNCH_PORT=__PUNCH_PORT__
REGISTRATION_KEY='__KEY__'
RECONFIGURE=__RECONFIGURE__
BASE=/opt/zellij-remote
DATA=/var/lib/zellij-remote

echo "== Node.js 24"
case "$(uname -m)" in
    x86_64) ARCH=x64 ;;
    aarch64|arm64) ARCH=arm64 ;;
    *) echo "unsupported architecture $(uname -m)"; exit 1 ;;
esac
command -v curl >/dev/null || { command -v dnf >/dev/null && dnf install -y curl || apt-get install -y curl; }
command -v tar >/dev/null || { command -v dnf >/dev/null && dnf install -y tar || apt-get install -y tar; }
command -v xz >/dev/null || { command -v dnf >/dev/null && dnf install -y xz || apt-get install -y xz-utils; }
SUMS=$(curl -fsSL https://nodejs.org/dist/latest-v24.x/SHASUMS256.txt)
FILE=$(echo "$SUMS" | awk '{print $2}' | grep -E "^node-v24\.[0-9.]+-linux-$ARCH\.tar\.xz$")
VERSION=$(echo "$FILE" | sed -E 's/^node-(v[0-9.]+)-.*/\1/')
if [ -x "$BASE/node/bin/node" ] && [ "$("$BASE/node/bin/node" -v)" = "$VERSION" ]; then
    echo "Node.js $VERSION is installed"
else
    echo "installing Node.js $VERSION"
    TMP=$(mktemp -d)
    curl -fsSL -o "$TMP/$FILE" "https://nodejs.org/dist/latest-v24.x/$FILE"
    (cd "$TMP" && echo "$SUMS" | grep " $FILE\$" | sha256sum -c -)
    mkdir -p "$BASE"
    rm -rf "$BASE/node.new"
    mkdir "$BASE/node.new"
    tar -xJf "$TMP/$FILE" -C "$BASE/node.new" --strip-components=1
    rm -rf "$BASE/node"
    mv "$BASE/node.new" "$BASE/node"
    rm -rf "$TMP"
fi

echo "== user and folders"
id zellij-remote >/dev/null 2>&1 || useradd --system --home-dir "$DATA" --shell /usr/sbin/nologin zellij-remote
mkdir -p "$BASE/app" "$DATA" /etc/zellij-remote
install -d -m 750 -o root -g zellij-remote /etc/zellij-remote/tls
chown zellij-remote:zellij-remote "$DATA"
chmod 750 "$DATA"

echo "== configuration"
if [ ! -f /etc/zellij-remote/env ] || [ "$RECONFIGURE" = 1 ]; then
    cat > /etc/zellij-remote/env <<EOF
# Zellij Remote signaling server (see remote/README.md); restart the service after a change:
#   sudo systemctl restart zellij-remote
ZRS_PORT=$PORT
# (when the certificate is there: scripts/remote-pki.ps1 issue)
ZRS_TLS_PORT=$TLS_PORT
ZRS_TLS_CERT=/etc/zellij-remote/tls/server.pem
ZRS_TLS_KEY=/etc/zellij-remote/tls/server.key
ZRS_PUNCH_PORT=$PUNCH_PORT
ZRS_DB=$DATA/zellij-remote.db
ZRS_REGISTRATION_KEY=$REGISTRATION_KEY
# ZRS_FCM_SERVICE_ACCOUNT=/etc/zellij-remote/firebase.json
# Limits for public use, here with their defaults (sizes: 512K, 1M, 20G; "off": no limit):
# ZRS_RELAY_RATE_PER_IP=64K
# ZRS_RELAY_RATE_TOTAL=256K
# ZRS_RELAY_DAILY_PER_IP=16M
# ZRS_RELAY_DAILY_TOTAL=64M
# ZRS_RELAY_MONTHLY_TOTAL=1G
# ZRS_REGISTRATIONS_PER_IP=10
# ZRS_ABANDONED_DAYS=30
# ZRS_MAX_ABANDONED_HOSTS=1000
# ZRS_CONNECTIONS_PER_HOST=32
EOF
    echo "wrote /etc/zellij-remote/env"
else
    echo "kept /etc/zellij-remote/env (-Reconfigure writes it again)"
fi
chown root:zellij-remote /etc/zellij-remote/env
chmod 640 /etc/zellij-remote/env
. /etc/zellij-remote/env

echo "== systemd service"
cat > /etc/systemd/system/zellij-remote.service <<EOF
[Unit]
Description=Zellij Remote signaling server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=zellij-remote
Group=zellij-remote
EnvironmentFile=/etc/zellij-remote/env
WorkingDirectory=$DATA
ExecStart=$BASE/node/bin/node $BASE/app/src/main.ts
Restart=always
RestartSec=3
NoNewPrivileges=true
ProtectSystem=strict
ProtectHome=true
PrivateTmp=true
PrivateDevices=true
ProtectKernelTunables=true
ProtectKernelModules=true
ProtectControlGroups=true
RestrictSUIDSGID=true
LockPersonality=true
ReadWritePaths=$DATA

[Install]
WantedBy=multi-user.target
EOF
command -v restorecon >/dev/null && restorecon -R "$BASE" /etc/zellij-remote "$DATA" || true
systemctl daemon-reload
systemctl enable zellij-remote >/dev/null
echo "zellij-remote.service is enabled"

echo "== keeping user programs running after logout"
# (Debian's default, but some images and admins turn it on: it would kill tmux and zellij sessions
# when their user's last ssh session ends)
mkdir -p /etc/systemd/logind.conf.d
cat > /etc/systemd/logind.conf.d/zellij-remote.conf <<EOF
# Written by Zellij Remote's remote-server-setup.ps1: keep tmux and zellij sessions (and anything
# else a user leaves running) alive after the user logs out.
[Login]
KillUserProcesses=no
EOF
KILLS=$(busctl get-property org.freedesktop.login1 /org/freedesktop/login1 org.freedesktop.login1.Manager KillUserProcesses 2>/dev/null || echo "b unknown")
if [ "$KILLS" != "b false" ]; then
    # (logind applies its configuration when it starts; restarting it keeps existing sessions)
    systemctl restart systemd-logind
    echo "logind: KillUserProcesses=no (restarted logind)"
else
    echo "logind: KillUserProcesses=no"
fi
if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != root ]; then
    # (the user's systemd instance, and services started with systemctl --user, stay up without a login)
    loginctl enable-linger "$SUDO_USER"
    echo "lingering on for $SUDO_USER"
fi

echo "== firewall"
PORTS="$ZRS_PORT ${ZRS_TLS_PORT:-$TLS_PORT}"
[ "$ZRS_PUNCH_PORT" != off ] && PORTS="$PORTS $ZRS_PUNCH_PORT"
if systemctl is-active --quiet firewalld; then
    for p in $PORTS; do firewall-cmd --quiet --permanent --add-port="$p/tcp"; done
    firewall-cmd --quiet --reload
    echo "firewalld: opened $PORTS"
elif command -v ufw >/dev/null && ufw status | grep -q "Status: active"; then
    for p in $PORTS; do ufw allow "$p/tcp" >/dev/null; done
    echo "ufw: opened $PORTS"
elif command -v iptables >/dev/null; then
    # (some cloud images, eg. Oracle Cloud's Ubuntu, reject everything but ssh with iptables rules)
    for p in $PORTS; do
        iptables -C INPUT -p tcp --dport "$p" -j ACCEPT 2>/dev/null \
            || iptables -I INPUT -p tcp -m state --state NEW --dport "$p" -j ACCEPT
    done
    command -v netfilter-persistent >/dev/null && netfilter-persistent save >/dev/null 2>&1 || true
    echo "iptables: opened $PORTS"
else
    echo "no firewall found"
fi

# (last: remote-server-deploy.ps1 sets up a machine that does not have it, eg. after a failed setup)
touch /etc/zellij-remote/setup-v1
'@

$script = $script.
    Replace('__PORT__', "$Port").
    Replace('__TLS_PORT__', "$TlsPort").
    Replace('__PUNCH_PORT__', "$PunchPort").
    Replace('__KEY__', $RegistrationKey).
    Replace('__RECONFIGURE__', $(if ($Reconfigure) { '1' } else { '0' })) -replace "`r`n", "`n"

Write-Host "Setting up $Target..."
$script | ssh -o ConnectTimeout=30 $Target $RemoteBash
if ($LASTEXITCODE -ne 0) { throw "setting up $Target failed (exit code $LASTEXITCODE)" }

if (-not $NoDeploy) {
    if (Test-Path (Join-Path $env:USERPROFILE '.zellij-remote\pki\intermediate\intermediate.key')) {
        & (Join-Path $PSScriptRoot 'remote-pki.ps1') issue -Target $Target
    } else {
        Write-Warning "No certificate authority here (.\scripts\remote-pki.ps1 init): the server runs on plain HTTP only until '.\scripts\remote-pki.ps1 issue'."
    }
    & (Join-Path $PSScriptRoot 'remote-server-deploy.ps1') -Target $Target -SkipTests:$SkipTests -NoSetup
}

Write-Host ''
Write-Host "Done. If the server can't be reached from outside, allow TCP $TlsPort, $Port and $PunchPort in the"
Write-Host "cloud provider's firewall as well (Google Cloud: a VPC firewall rule)."
