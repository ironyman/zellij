<#
.SYNOPSIS
    Sets up Google Cloud for the Zellij Remote signaling server: the VPC firewall rule that lets
    clients reach its ports.

.DESCRIPTION
    The server's application ports are in 8000-9000 (8443 HTTPS, 8787 HTTP, 8788 hole punching rendezvous),
    which the "application" firewall rule allows, for VMs with the "application" network tag.

    This script passes the account and project on each gcloud call, without changing gcloud's
    active configuration; without -Account or -Project it uses the active configuration's. It finds the VM by its external IP address, then makes sure that:
      - the firewall rule exists and allows the ports from anywhere (0.0.0.0/0)
      - the VM has the rule's network tag
    It is safe to run again. Setting up the machine itself is remote-server-setup.ps1's job.

.PARAMETER Account
    The Google account. It must be logged in: gcloud auth login <account>. Defaults to gcloud's
    active account.

.PARAMETER Project
    The project the VM is in. Defaults to gcloud's active project.

.PARAMETER Address
    The VM's external IP address.

.PARAMETER Rule
    The firewall rule's name, which is also the network tag it targets.

.PARAMETER Ports
    What the rule allows.

.PARAMETER Status
    Only show the VM and the firewall rules; change nothing.

.EXAMPLE
    .\scripts\remote-gcloud.ps1 -Account you@gmail.com -Project my-project-123456

.EXAMPLE
    .\scripts\remote-gcloud.ps1 -Account you@gmail.com -Project my-project-123456 -Status
#>
[CmdletBinding()]
param(
    [string]$Account,
    [string]$Project,
    [string]$Address = '34.27.220.175',
    [string]$Rule = 'application',
    [string]$Ports = 'tcp:8000-9000,udp:8000-9000',
    [switch]$Status
)

$ErrorActionPreference = 'Stop'

$gcloud = (Get-Command gcloud -ErrorAction SilentlyContinue).Source
$sdk = Join-Path $env:LOCALAPPDATA 'Google\Cloud SDK\google-cloud-sdk\bin\gcloud.cmd'
if (-not $gcloud -and (Test-Path $sdk)) { $gcloud = $sdk }
if (-not $gcloud) { throw 'gcloud is needed: https://cloud.google.com/sdk/docs/install' }

# the account and project: given, else gcloud's active ones
if (-not $Account) { $Account = & $gcloud config get-value account 2>$null }
if (-not $Project) { $Project = & $gcloud config get-value project 2>$null }
if (-not $Account) { throw 'no account: pass -Account, or log in with gcloud auth login' }
if (-not $Project) { throw 'no project: pass -Project, or set one with gcloud config set project <project>' }
Write-Host "Account $Account, project $Project"

function Invoke-Gcloud {
    $output = & $gcloud @args --account $Account --project $Project --quiet 2>&1
    if ($LASTEXITCODE -ne 0) { throw "gcloud $($args[0..2] -join ' ') failed:`n$($output -join "`n")" }
    $output | ForEach-Object { "$_" }
}

$accounts = & $gcloud auth list --format 'value(account)' 2>$null
if ($accounts -notcontains $Account) {
    throw "$Account is not logged in to gcloud: run 'gcloud auth login $Account' first"
}

# the VM, by its external address
$vm = Invoke-Gcloud compute instances list `
    --filter "networkInterfaces[0].accessConfigs[0].natIP=$Address" `
    --format 'value(name,zone.basename(),networkInterfaces[0].network.basename(),tags.items.list(";"))'
if (-not $vm) { throw "no VM with the address $Address in $Project" }
$name, $zone, $network, $tags = ($vm | Select-Object -First 1) -split "`t"
$tags = @($tags -split '[;,]' | Where-Object { $_ })
Write-Host "VM: $name ($zone, network $network, tags: $($tags -join ', '))"

$rules = Invoke-Gcloud compute firewall-rules list --filter "name=$Rule" `
    --format 'value(name,sourceRanges.list(";"),allowed[].map().firewall_rule().list(";"),targetTags.list(";"),disabled)'
if ($Status) {
    Invoke-Gcloud compute firewall-rules list --filter "network~/$network`$" `
        --format 'table(name,direction,sourceRanges.list(),allowed[].map().firewall_rule().list(),targetTags.list(),disabled)' |
        Write-Host
    return
}

$allow = $Ports -replace ';', ','
if ($rules) {
    $null, $sources, $allowed, $targets, $disabled = ($rules | Select-Object -First 1) -split "`t"
    $wanted = ($sources -eq '0.0.0.0/0') -and (($allowed -replace ';', ',') -eq $allow) -and ($targets -eq $Rule) -and ($disabled -ne 'True')
    if ($wanted) {
        Write-Host "Firewall rule ${Rule}: $allow from anywhere, for the tag $Rule (as it should be)"
    } else {
        Write-Host "Firewall rule $Rule was: $($allowed -replace ';', ',') from $($sources -replace ';', ', ') for the tag $targets$(if ($disabled -eq 'True') { ', disabled' })"
        Invoke-Gcloud compute firewall-rules update $Rule --source-ranges '0.0.0.0/0' --allow $allow `
            --target-tags $Rule --no-disabled | Out-Null
        Write-Host "Firewall rule ${Rule}: now $allow from anywhere, for the tag $Rule"
    }
} else {
    Invoke-Gcloud compute firewall-rules create $Rule --network $network --direction INGRESS `
        --source-ranges '0.0.0.0/0' --allow $allow --target-tags $Rule `
        --description 'Zellij Remote signaling server (scripts/remote-gcloud.ps1)' | Out-Null
    Write-Host "Firewall rule ${Rule}: created, $allow from anywhere, for the tag $Rule"
}

if ($tags -notcontains $Rule) {
    Invoke-Gcloud compute instances add-tags $name --zone $zone --tags $Rule | Out-Null
    Write-Host "VM ${name}: added the tag $Rule"
}

Write-Host ''
Write-Host 'Check it from here: .\scripts\remote-server-deploy.ps1 -Test'
