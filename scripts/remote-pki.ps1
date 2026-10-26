<#
.SYNOPSIS
    Zellij Remote's own certificate authority: makes the root and intermediate CAs, and issues
    the signaling server's TLS certificate.

.DESCRIPTION
    The hierarchy (see remote/docs/TLS.md):

      Zellij Remote Root CA          EC P-384, 20 years, signs only intermediates (pathlen 1)
        Zellij Remote Intermediate   EC P-256, 5 years, signs only servers (pathlen 0)
          the server                 EC P-256, 397 days, serverAuth, the server's IP address/name

    The root's certificate is built into the clients (zellij-remote/certs/root.pem, which this
    script writes and which is committed): they trust only it, not the public CAs. The private
    keys are never in the repository:

      root and intermediate keys     -PkiDir, by default %USERPROFILE%\.zellij-remote\pki
                                     (readable only by you; keep a backup, offline)
      the server's key               made on the server (/etc/zellij-remote/tls/server.key),
                                     never leaves it: only its signing request comes here

    Actions:
      init           makes the root and the intermediate CA, and writes the root into the repo
      intermediate   makes a new intermediate CA (signed by the root; clients need no rebuild)
      issue          issues the server's certificate: on -Target over ssh (and restarts the
                     service), or with -OutDir, a key and certificate in a local folder (tests)
      show           shows the CAs and when they expire

.PARAMETER Action
    init, intermediate, issue or show.

.PARAMETER PkiDir
    Where the CA keys and certificates are. Defaults to %USERPROFILE%\.zellij-remote\pki.

.PARAMETER Target
    issue: the server's ssh destination (a Host from ~/.ssh/config or user@host). Defaults to the
    current user at 34.27.220.175.

.PARAMETER IpAddress
    issue: the IP addresses the certificate is for. Defaults to the Target's HostName when it is
    an IP address.

.PARAMETER DnsName
    issue: the host names the certificate is for.

.PARAMETER OutDir
    issue: write server.key and server.pem (the chain) to this folder instead of to a server.

.PARAMETER NewKey
    issue: make a new key on the server, even if it has one.

.PARAMETER Force
    init: replace an existing root (every client then needs a rebuild).

.EXAMPLE
    .\scripts\remote-pki.ps1 init

.EXAMPLE
    .\scripts\remote-pki.ps1 issue

.EXAMPLE
    .\scripts\remote-pki.ps1 issue -OutDir $env:TEMP\zr-tls -IpAddress 127.0.0.1 -DnsName localhost
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory, Position = 0)]
    [ValidateSet('init', 'intermediate', 'issue', 'show')]
    [string]$Action,
    [string]$PkiDir = (Join-Path $env:USERPROFILE '.zellij-remote\pki'),
    [string]$Target = "$env:USERNAME@34.27.220.175",
    [string[]]$IpAddress = @(),
    [string[]]$DnsName = @(),
    [string]$OutDir,
    [switch]$NewKey,
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
# Runs the script it is sent as root. It reads all of it before running it (with `bash -s`, a
# command that reads stdin, such as loginctl, would swallow the rest of the script), without the
# carriage returns PowerShell adds when piping to a program (`touch x` would make "x\r").
$RemoteBash = 'sudo bash -c "$(tr -d ''\r'')"'
$repo = Split-Path -Parent $PSScriptRoot
$repoRoot = Join-Path $repo 'zellij-remote\certs\root.pem'
$rootKey = Join-Path $PkiDir 'root\root.key'
$rootCert = Join-Path $PkiDir 'root\root.pem'
$interKey = Join-Path $PkiDir 'intermediate\intermediate.key'
$interCert = Join-Path $PkiDir 'intermediate\intermediate.pem'

$openssl = (Get-Command openssl -ErrorAction SilentlyContinue).Source
if (-not $openssl -and (Test-Path 'C:\Program Files\Git\usr\bin\openssl.exe')) {
    $openssl = 'C:\Program Files\Git\usr\bin\openssl.exe'
}
if (-not $openssl) { throw 'openssl is needed (it comes with Git for Windows)' }

function Invoke-OpenSsl {
    & $openssl @args
    if ($LASTEXITCODE -ne 0) { throw "openssl $($args[0]) failed" }
}

# (only the current user may read it)
function Protect-File([string]$Path) {
    icacls $Path /inheritance:r /grant:r "${env:USERNAME}:F" | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "could not restrict access to $Path" }
}

function New-Serial {
    '0x' + (Invoke-OpenSsl rand -hex 16)
}

function New-Extensions([string]$Text) {
    $path = Join-Path ([IO.Path]::GetTempPath()) "zr-pki-$([guid]::NewGuid()).cnf"
    Set-Content -Path $path -Value $Text -Encoding ascii
    $path
}

function New-Intermediate {
    New-Item -ItemType Directory -Force (Split-Path $interKey) | Out-Null
    $csr = "$interKey.csr"
    $ext = New-Extensions @'
[ext]
basicConstraints = critical, CA:TRUE, pathlen:0
keyUsage = critical, keyCertSign, cRLSign
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
'@
    try {
        Invoke-OpenSsl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $interKey
        Protect-File $interKey
        Invoke-OpenSsl req -new -key $interKey -subj '/O=Zellij Remote/CN=Zellij Remote Intermediate CA' -out $csr
        Invoke-OpenSsl x509 -req -in $csr -CA $rootCert -CAkey $rootKey -set_serial (New-Serial) `
            -days 1826 -sha384 -extfile $ext -extensions ext -out $interCert
    } finally {
        Remove-Item $csr, $ext -ErrorAction SilentlyContinue
    }
    Write-Host "Intermediate CA: $interCert"
}

function Assert-Ca {
    foreach ($file in $rootKey, $rootCert, $interKey, $interCert) {
        if (-not (Test-Path $file)) { throw "$file is missing: run '.\scripts\remote-pki.ps1 init' first" }
    }
}

# Signs a server's certificate signing request; returns the chain (server, intermediate) as PEM.
function New-ServerChain([string]$CsrPath, [string[]]$Ips, [string[]]$Names) {
    $alt = @($Ips | ForEach-Object { "IP:$_" }) + @($Names | ForEach-Object { "DNS:$_" })
    if ($alt.Count -eq 0) { throw 'the certificate needs an -IpAddress or a -DnsName' }
    $cn = if ($Names.Count -gt 0) { $Names[0] } else { $Ips[0] }
    $ext = New-Extensions @"
[ext]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = $($alt -join ', ')
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid:always
"@
    $leaf = "$CsrPath.pem"
    try {
        # (the request only gives the key: the names and uses are the ones above)
        Invoke-OpenSsl x509 -req -in $CsrPath -CA $interCert -CAkey $interKey -set_serial (New-Serial) `
            -days 397 -sha256 -subj "/O=Zellij Remote/CN=$cn" -extfile $ext -extensions ext -out $leaf
        Invoke-OpenSsl verify -CAfile $rootCert -untrusted $interCert $leaf | Out-Null
        $issued = Join-Path $PkiDir 'issued'
        New-Item -ItemType Directory -Force $issued | Out-Null
        Copy-Item $leaf (Join-Path $issued "$($cn -replace '[^A-Za-z0-9.-]', '_')-$(Get-Date -Format yyyyMMdd-HHmmss).pem")
        ((Get-Content -Raw $leaf).TrimEnd() + "`n" + (Get-Content -Raw $interCert).TrimEnd() + "`n") -replace "`r`n", "`n"
    } finally {
        Remove-Item $leaf, $ext -ErrorAction SilentlyContinue
    }
}

function Show-Cert([string]$Label, [string]$Path) {
    if (-not (Test-Path $Path)) {
        Write-Host "${Label}: (none)"
        return
    }
    $subject = Invoke-OpenSsl x509 -in $Path -noout -subject -enddate -fingerprint -sha256
    Write-Host "${Label}: $Path"
    $subject | ForEach-Object { Write-Host "    $_" }
}

switch ($Action) {
    'init' {
        if ((Test-Path $rootKey) -and -not $Force) {
            throw "there is a root CA already ($rootKey); -Force replaces it, and every client then needs a rebuild"
        }
        New-Item -ItemType Directory -Force (Split-Path $rootKey) | Out-Null
        $ext = New-Extensions @'
[req]
distinguished_name = dn
prompt = no
[dn]
O = Zellij Remote
CN = Zellij Remote Root CA
[ext]
basicConstraints = critical, CA:TRUE, pathlen:1
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
'@
        try {
            Invoke-OpenSsl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-384 -out $rootKey
            Protect-File $rootKey
            Invoke-OpenSsl req -x509 -new -key $rootKey -config $ext -extensions ext -set_serial (New-Serial) `
                -days 7305 -sha384 -out $rootCert
        } finally {
            Remove-Item $ext -ErrorAction SilentlyContinue
        }
        Write-Host "Root CA: $rootCert"
        New-Intermediate
        New-Item -ItemType Directory -Force (Split-Path $repoRoot) | Out-Null
        Copy-Item $rootCert $repoRoot
        Write-Host ''
        Write-Host "Wrote $repoRoot (built into the clients: rebuild Zellij and the app)."
        Write-Host "Back up $PkiDir somewhere offline; the root key is only needed to make a new intermediate."
    }
    'intermediate' {
        Assert-Ca
        New-Intermediate
        Write-Host 'Issue the server a new certificate: .\scripts\remote-pki.ps1 issue'
    }
    'show' {
        Show-Cert 'Root CA' $rootCert
        Show-Cert 'Intermediate CA' $interCert
        Show-Cert 'Built into the clients' $repoRoot
        if ((Test-Path $rootCert) -and (Test-Path $repoRoot) -and
            (Get-FileHash $rootCert).Hash -ne (Get-FileHash $repoRoot).Hash) {
            Write-Warning "the repo's root is not this PKI's root"
        }
    }
    'issue' {
        Assert-Ca
        if ($OutDir) {
            New-Item -ItemType Directory -Force $OutDir | Out-Null
            $key = Join-Path $OutDir 'server.key'
            $csr = Join-Path $OutDir 'server.csr'
            Invoke-OpenSsl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out $key
            Invoke-OpenSsl req -new -key $key -subj '/CN=server' -out $csr
            $chain = New-ServerChain $csr $IpAddress $DnsName
            Remove-Item $csr
            Set-Content -Path (Join-Path $OutDir 'server.pem') -Value $chain -NoNewline -Encoding ascii
            Write-Host "Wrote $key and $(Join-Path $OutDir 'server.pem')"
            return
        }
        if ($IpAddress.Count -eq 0 -and $DnsName.Count -eq 0) {
            $hostName = ((ssh -G $Target | Select-String '^hostname ').ToString() -split ' ')[1]
            if ($hostName -match '^[0-9.]+$' -or $hostName -match ':') { $IpAddress = @($hostName) } else { $DnsName = @($hostName) }
        }

        # the key is made on the server and stays there; its signing request comes back
        $makeKey = @'
set -euo pipefail
install -d -m 750 -o root -g zellij-remote /etc/zellij-remote/tls
cd /etc/zellij-remote/tls
if [ ! -f server.key ] || [ "__NEW_KEY__" = 1 ]; then
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out server.key.new 2>/dev/null
    chown root:zellij-remote server.key.new
    chmod 640 server.key.new
    mv server.key.new server.key
fi
openssl req -new -key server.key -subj /CN=server
'@.Replace('__NEW_KEY__', $(if ($NewKey) { '1' } else { '0' })) -replace "`r`n", "`n"
        Write-Host "Getting a signing request from $Target..."
        $csrText = $makeKey | ssh -o ConnectTimeout=30 $Target $RemoteBash
        if ($LASTEXITCODE -ne 0) { throw "making the key on $Target failed (is it set up? scripts\remote-server-setup.ps1)" }
        $csr = Join-Path ([IO.Path]::GetTempPath()) "zr-server-$([guid]::NewGuid()).csr"
        Set-Content -Path $csr -Value (($csrText -join "`n") + "`n") -NoNewline -Encoding ascii
        try {
            $chain = New-ServerChain $csr $IpAddress $DnsName
        } finally {
            Remove-Item $csr -ErrorAction SilentlyContinue
        }

        $install = @"
set -euo pipefail
cat > /etc/zellij-remote/tls/server.pem.new <<'CHAIN'
$($chain.TrimEnd())
CHAIN
chmod 644 /etc/zellij-remote/tls/server.pem.new
mv /etc/zellij-remote/tls/server.pem.new /etc/zellij-remote/tls/server.pem
command -v restorecon >/dev/null && restorecon -R /etc/zellij-remote || true
ENV=/etc/zellij-remote/env
grep -q '^ZRS_TLS_CERT=' `$ENV || printf 'ZRS_TLS_PORT=8443\nZRS_TLS_CERT=/etc/zellij-remote/tls/server.pem\nZRS_TLS_KEY=/etc/zellij-remote/tls/server.key\n' >> `$ENV
systemctl try-restart zellij-remote
openssl x509 -in /etc/zellij-remote/tls/server.pem -noout -subject -enddate -ext subjectAltName
"@ -replace "`r`n", "`n"
        Write-Host "Installing the certificate on $Target..."
        $install | ssh -o ConnectTimeout=30 $Target $RemoteBash
        if ($LASTEXITCODE -ne 0) { throw "installing the certificate on $Target failed" }
        Write-Host "Done: the server answers on https://$(@($DnsName + $IpAddress)[0]):8443"
    }
}
