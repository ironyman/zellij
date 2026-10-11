<#
.SYNOPSIS
    Installs the zellij binary built by build.ps1 to a folder on the user's PATH.

.DESCRIPTION
    Copies target\<profile>\zellij.exe to the install folder (by default
    %LOCALAPPDATA%\Zellij) and adds that folder to the user's PATH if it is not there yet.

    Windows does not allow overwriting a running executable, but it does allow renaming one, so
    the installed zellij.exe is moved aside to zellij.exe.old first. Sessions that are still
    running keep using the old binary until they are quit, new ones use the new binary. Leftover
    .old files are removed on the next install once nothing uses them anymore.

.PARAMETER Release
    Install the release build (target\release) instead of the debug build (target\debug).

.PARAMETER Build
    Run build.ps1 first (with -Release if given).

.PARAMETER Destination
    The folder to install to, defaults to %LOCALAPPDATA%\Zellij.

.EXAMPLE
    .\scripts\install.ps1 -Build
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$Build,
    [string]$Destination = (Join-Path $env:LOCALAPPDATA 'Zellij')
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot

if ($Build) {
    $buildArgs = @{}
    if ($Release) { $buildArgs['Release'] = $true }
    & (Join-Path $PSScriptRoot 'build.ps1') @buildArgs
}

$profileDir = if ($Release) { 'release' } else { 'debug' }
$source = Join-Path $repo "target\$profileDir\zellij.exe"
if (-not (Test-Path $source)) {
    $hint = if ($Release) { '.\scripts\build.ps1 -Release' } else { '.\scripts\build.ps1' }
    throw "$source does not exist, build it first ($hint) or pass -Build."
}

if (-not (Test-Path $Destination)) {
    New-Item -ItemType Directory -Path $Destination | Out-Null
}
$target = Join-Path $Destination 'zellij.exe'

# remove the binaries moved aside by earlier installs, the ones still in use stay locked
foreach ($old in @(Get-ChildItem -Path $Destination -Filter 'zellij.exe*.old' -ErrorAction SilentlyContinue)) {
    try { Remove-Item -LiteralPath $old.FullName -Force -ErrorAction Stop } catch {}
}

if (Test-Path $target) {
    $aside = Join-Path $Destination "zellij.exe.$(Get-Date -Format 'yyyyMMddHHmmss').old"
    Move-Item -LiteralPath $target -Destination $aside
    try {
        Remove-Item -LiteralPath $aside -Force -ErrorAction Stop
    } catch {
        Write-Host ">> The installed zellij is still running, it was moved to $aside" -ForegroundColor DarkGray
    }
}
Copy-Item -LiteralPath $source -Destination $target
Write-Host ">> Installed $source to $target" -ForegroundColor Green

# add the folder to the user's PATH
$normalize = { param($p) $p.Trim().TrimEnd('\').ToLowerInvariant() }
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$entries = @(($userPath -split ';') | Where-Object { $_.Trim() -ne '' })
$onPath = @($entries | Where-Object { (& $normalize $_) -eq (& $normalize $Destination) }).Count -gt 0
if (-not $onPath) {
    $newPath = (@($entries) + $Destination) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
    $env:Path = "$env:Path;$Destination"
    Write-Host ">> Added $Destination to your user PATH (open a new terminal for other shells to see it)" -ForegroundColor Cyan
}

# warn if another zellij.exe comes first on the PATH
$resolved = @(Get-Command zellij.exe -All -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
if ($resolved.Count -gt 0 -and (& $normalize $resolved[0]) -ne (& $normalize $target)) {
    Write-Host ">> Note: '$($resolved[0])' comes before $target on your PATH" -ForegroundColor Yellow
}

& $target --version
