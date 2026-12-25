<#
.SYNOPSIS
    Builds Zellij on Windows without needing Perl/OpenSSL.

.DESCRIPTION
    The default cargo features include `vendored_curl`, which compiles OpenSSL from source and
    needs a full Perl install (eg. Strawberry Perl - the Perl that ships with Git Bash is missing
    modules). This script builds without it and uses the system's curl/Schannel instead.

    Steps:
      1. Ensures the wasm32-wasip1 Rust target is installed.
      2. Rebuilds (in release mode) every default plugin whose sources are newer than its asset in
         zellij-utils/assets/plugins, and copies the result there. The zellij binary embeds these
         assets at compile time.
      3. Builds the zellij binary, with the `terminal` feature (Zellij's own terminal window, opened
         by `zellij terminal`) and its launcher zellij-terminal.exe, unless -NoTerminal.
      4. Optionally replaces the config file with the default one (-ResetConfig).
      5. Optionally moves the running sessions to the new build (-Handoff).
      6. Optionally launches it.

.PARAMETER Release
    Build the zellij binary in release mode (plugins are always built in release mode).

.PARAMETER Launch
    Run zellij after building. Arguments after -Launch are passed through,
    eg. .\scripts\build.ps1 -Launch -- --layout compact

.PARAMETER AllPlugins
    Rebuild every plugin, even if its asset looks up to date.

.PARAMETER SkipPlugins
    Do not build plugins, use the assets that are already in zellij-utils/assets/plugins.

.PARAMETER BundledConpty
    Build with the `bundled_conpty` feature: embeds Microsoft's conpty.dll + OpenConsole.exe
    (downloaded from NuGet on the first build) in the binary, to use as the console host for
    panes. Without it, panes use the installed Windows Terminal's OpenConsole.exe, or conhost
    (see zellij-server/src/console_host_windows.rs).

.PARAMETER NoTerminal
    Build without the `terminal` feature: no terminal window (`zellij terminal` only prints an
    error) and no zellij-terminal.exe. Faster to build.

.PARAMETER ResetConfig
    After building, replace the config file with the default one of the new build
    (`zellij setup --reset-config`). The old file is kept next to it as config.kdl.bak (or
    config.kdl.bak.N if that exists).

.PARAMETER Handoff
    Build even while sessions run from this build, then move them to the new one with
    `zellij handoff --all`: the programs in their panes keep running, and attached terminals come
    back by themselves. The executable in use is moved aside, to zellij.handoff-<time>.exe, and
    removed by a later -Handoff once nothing runs it.

.PARAMETER VendoredCurl
    Build with the default `vendored_curl` feature (requires Perl, eg. `winget install StrawberryPerl.StrawberryPerl`).
#>
# not an advanced script ([CmdletBinding()]) so that unknown arguments such as `--layout` end up in
# $args and can be passed through to zellij
param(
    [switch]$Release,
    [switch]$Launch,
    [switch]$AllPlugins,
    [switch]$SkipPlugins,
    [switch]$VendoredCurl,
    [switch]$BundledConpty,
    [switch]$NoTerminal,
    [switch]$ResetConfig,
    [switch]$Handoff
)
$ZellijArgs = @($args)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$assets = Join-Path $repo 'zellij-utils\assets\plugins'
# plugins that are only used by tests, built by `cargo xtask` with extra artifacts
$testOnlyPlugins = @('fixture-plugin-for-tests')

function Invoke-Cargo {
    param([string[]]$CargoArgs)
    Write-Host "> cargo $($CargoArgs -join ' ')" -ForegroundColor DarkGray
    # cargo reports progress on stderr, which PowerShell 5.1 turns into terminating errors under
    # 'Stop' when the output is redirected - rely on the exit code instead
    $ErrorActionPreference = 'Continue'
    & cargo @CargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $($CargoArgs[0]) failed with exit code $LASTEXITCODE"
    }
}

function Get-NewestSourceTime {
    param([string]$PluginDir)
    $files = @(Get-ChildItem -Path $PluginDir -Recurse -File -Include '*.rs', 'Cargo.toml' |
        Where-Object { $_.FullName -notlike '*\target\*' })
    if ($files.Count -eq 0) { return [datetime]::MinValue }
    return ($files | Measure-Object -Property LastWriteTime -Maximum).Maximum
}

Push-Location $repo
try {
    # 1. wasm target
    $installedTargets = & rustup target list --installed
    if ($installedTargets -notcontains 'wasm32-wasip1') {
        Write-Host '>> Installing the wasm32-wasip1 target' -ForegroundColor Cyan
        & rustup target add wasm32-wasip1
        if ($LASTEXITCODE -ne 0) { throw 'failed to install the wasm32-wasip1 target' }
    }

    # 2. plugins
    if (-not $SkipPlugins) {
        $stale = @()
        foreach ($dir in Get-ChildItem -Path (Join-Path $repo 'default-plugins') -Directory) {
            if ($testOnlyPlugins -contains $dir.Name) { continue }
            $asset = Join-Path $assets "$($dir.Name).wasm"
            $needsBuild = $AllPlugins -or -not (Test-Path $asset) -or
                ((Get-NewestSourceTime $dir.FullName) -gt (Get-Item $asset).LastWriteTime)
            if ($needsBuild) { $stale += $dir.Name }
        }
        if ($stale.Count -gt 0) {
            Write-Host ">> Building plugins: $($stale -join ', ')" -ForegroundColor Cyan
            $cargoArgs = @('build', '--target', 'wasm32-wasip1', '--release')
            foreach ($name in $stale) { $cargoArgs += @('-p', $name) }
            Invoke-Cargo $cargoArgs
            foreach ($name in $stale) {
                $built = Join-Path $repo "target\wasm32-wasip1\release\$name.wasm"
                Copy-Item -Path $built -Destination (Join-Path $assets "$name.wasm") -Force
            }
        } else {
            Write-Host '>> Plugin assets are up to date' -ForegroundColor Cyan
        }
    }

    # 3. zellij
    $profileDir = if ($Release) { 'release' } else { 'debug' }
    $exe = Join-Path $repo "target\$profileDir\zellij.exe"
    # Windows locks running executables, and zellij's session servers outlive the terminal
    $running = @(Get-Process -Name zellij -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -eq $exe })
    if ($running.Count -gt 0 -and -not $Handoff) {
        throw "$exe is still running (pids: $($running.Id -join ', ')). Move those sessions to " +
            "the new build with -Handoff, quit them (eg. '& `"$exe`" kill-all-sessions') or stop " +
            "the processes, then build again."
    }
    $movedAside = $null
    if ($Handoff) {
        # those that still run cannot be deleted
        Get-ChildItem -Path (Split-Path $exe) -Filter 'zellij.handoff-*.exe' |
            Remove-Item -Force -ErrorAction SilentlyContinue
        if ($running.Count -gt 0) {
            # a running executable can be renamed, just not overwritten
            $movedAside = Join-Path (Split-Path $exe) "zellij.handoff-$(Get-Date -Format 'yyyyMMdd-HHmmss').exe"
            Move-Item -Path $exe -Destination $movedAside
        }
    }
    Write-Host '>> Building zellij' -ForegroundColor Cyan
    # without `plugins_from_target` the binary embeds the assets from step 2
    $features = @('web_server_capability')
    if ($VendoredCurl) { $features += 'vendored_curl' }
    if ($BundledConpty) { $features += 'bundled_conpty' }
    if (-not $NoTerminal) { $features += 'terminal' }
    $cargoArgs = @('build', '--no-default-features', '--features', ($features -join ','))
    if ($Release) { $cargoArgs += '--release' }
    try {
        Invoke-Cargo $cargoArgs
    } catch {
        # the sessions still run the old one
        if ($movedAside -and -not (Test-Path $exe)) { Move-Item -Path $movedAside -Destination $exe }
        throw
    }

    Write-Host ">> Built $exe" -ForegroundColor Green

    # 4. config
    if ($ResetConfig) {
        Write-Host '>> Resetting the config file to the default one' -ForegroundColor Cyan
        & $exe setup --reset-config
        if ($LASTEXITCODE -ne 0) { throw "resetting the config failed with exit code $LASTEXITCODE" }
    }

    # 5. handoff
    if ($Handoff) {
        Write-Host '>> Moving the running sessions to the new build' -ForegroundColor Cyan
        & $exe handoff --all
        if ($LASTEXITCODE -ne 0) {
            Write-Warning 'Some sessions still run the old build (see above).'
        }
    }

    # 6. launch
    if ($Launch) {
        $passThrough = @($ZellijArgs | Where-Object { $_ -ne '--' })
        Write-Host ">> Launching zellij $($passThrough -join ' ')" -ForegroundColor Cyan
        & $exe @passThrough
        exit $LASTEXITCODE
    }
} finally {
    Pop-Location
}
