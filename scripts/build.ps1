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
      3. Builds the zellij binary.
      4. With -BundledConpty, puts a conpty.dll + OpenConsole.exe (from the
         Microsoft.Windows.Console.ConPTY NuGet package) next to the binary.
      5. Optionally launches it.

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
    Build with the `bundled_conpty` feature and put Microsoft's conpty.dll + OpenConsole.exe next
    to the binary, to use as the console host for panes. Without it, panes use the installed
    Windows Terminal's OpenConsole.exe, or conhost (see zellij-server/src/console_host_windows.rs).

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
    [switch]$BundledConpty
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
    if ($running.Count -gt 0) {
        throw "$exe is still running (pids: $($running.Id -join ', ')). Quit those sessions " +
            "(eg. '& `"$exe`" kill-all-sessions') or stop the processes, then build again."
    }
    Write-Host '>> Building zellij' -ForegroundColor Cyan
    # without `plugins_from_target` the binary embeds the assets from step 2
    $features = @('web_server_capability')
    if ($VendoredCurl) { $features += 'vendored_curl' }
    if ($BundledConpty) { $features += 'bundled_conpty' }
    $cargoArgs = @('build', '--no-default-features', '--features', ($features -join ','))
    if ($Release) { $cargoArgs += '--release' }
    Invoke-Cargo $cargoArgs

    Write-Host ">> Built $exe" -ForegroundColor Green

    # 4. bundled ConPTY
    if ($BundledConpty) {
        $conptyVersion = '1.25.260930003'
        $conptyCache = Join-Path $repo "target\conpty\$conptyVersion"
        $conptyFiles = @{
            'conpty.dll'      = 'runtimes\win-x64\native\conpty.dll'
            'OpenConsole.exe' = 'build\native\runtimes\x64\OpenConsole.exe'
        }
        if (-not (Test-Path (Join-Path $conptyCache 'conpty.dll'))) {
            Write-Host ">> Downloading ConPTY $conptyVersion from NuGet" -ForegroundColor Cyan
            New-Item -ItemType Directory -Force $conptyCache | Out-Null
            $package = Join-Path $conptyCache 'conpty.zip'
            $url = 'https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/' +
                "$conptyVersion/microsoft.windows.console.conpty.$conptyVersion.nupkg"
            Invoke-WebRequest -Uri $url -OutFile $package -UseBasicParsing
            Expand-Archive -Path $package -DestinationPath (Join-Path $conptyCache 'package') -Force
            foreach ($name in $conptyFiles.Keys) {
                Copy-Item -Path (Join-Path $conptyCache "package\$($conptyFiles[$name])") `
                    -Destination (Join-Path $conptyCache $name) -Force
            }
        }
        foreach ($name in $conptyFiles.Keys) {
            Copy-Item -Path (Join-Path $conptyCache $name) -Destination (Split-Path $exe) -Force
        }
    }

    # 5. launch
    if ($Launch) {
        $passThrough = @($ZellijArgs | Where-Object { $_ -ne '--' })
        Write-Host ">> Launching zellij $($passThrough -join ' ')" -ForegroundColor Cyan
        & $exe @passThrough
        exit $LASTEXITCODE
    }
} finally {
    Pop-Location
}
