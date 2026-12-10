<#
.SYNOPSIS
    Builds the Zellij Remote mobile app (remote/mobile) for Android, and optionally installs and
    starts it, runs it with flutter run (-Run), or runs its tests (-Test). (scripts/build.ps1
    builds zellij for the PC.)

.DESCRIPTION
    Does what is needed, and skips what is up to date:
      1. the native library (remote/mobile/native: the zellij-remote device client, with the
         pinned root CA) for arm64-v8a, armeabi-v7a and x86_64, with cargo-ndk, when the Rust
         sources, the root CA or the Cargo files are newer than the built libraries
      2. what the app needs that is not in the repository: the xterm.dart submodule
         (remote/mobile/packages/xterm, the zellij branch of github.com/ironyman/xterm.dart) when
         it is not checked out, and the fallback fonts in remote/mobile/assets/fonts (each
         downloaded once, from a pinned release or commit, checked against its SHA-256, and kept
         in %LOCALAPPDATA%\zellij-remote\fonts, or $env:ZELLIJ_REMOTE_FONT_CACHE)
      3. flutter pub get, when pubspec.yaml changed
      4. the APK (flutter build apk)
    then, when asked, installs it (-Install) and starts it (-Launch). With -Run it does 1-3, then
    flutter run instead; with -Test, 2 then flutter test.

    Without -Device it uses a connected phone (USB or wireless debugging). It uses an emulator only
    with -Emulator: a running one, else it boots one (-Avd).

    Needs Flutter, the Android SDK and NDK, and the Rust targets and cargo-ndk:
      rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
      cargo install cargo-ndk

.PARAMETER Release
    Build the release APK instead of the debug one.

.PARAMETER Run
    Run the app with flutter run (hot reload) instead of building the APK: on -Device when given.

.PARAMETER Test
    Run the app's tests (flutter test) instead of building it.

.PARAMETER Assets
    Only get the submodule and the fonts (step 2): before using flutter by hand.

.PARAMETER FlutterArgs
    More arguments for flutter run or flutter test, eg. -FlutterArgs test\chat_test.dart

.PARAMETER NoBuild
    Build nothing: install and start the APK that is there.

.PARAMETER Install
    Install the APK on the device.

.PARAMETER Launch
    Install the APK and start the app.

.PARAMETER Device
    The adb serial of the device to use (adb devices). Defaults to a connected phone.

.PARAMETER Emulator
    Use an emulator instead of a phone: a running one, else boot -Avd.

.PARAMETER Avd
    The emulator to boot for -Emulator when none is running (emulator -list-avds).

.PARAMETER Force
    Build the native library even if it looks up to date.

.EXAMPLE
    .\scripts\build_mobile.ps1

.EXAMPLE
    .\scripts\build_mobile.ps1 -Launch

.EXAMPLE
    .\scripts\build_mobile.ps1 -Launch -Emulator

.EXAMPLE
    .\scripts\build_mobile.ps1 -NoBuild -Install
#>
[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$NoBuild,
    [switch]$Run,
    [switch]$Test,
    [switch]$Assets,
    [string[]]$FlutterArgs = @(),
    [switch]$Install,
    [switch]$Launch,
    [string]$Device,
    [switch]$Emulator,
    [string]$Avd = 'Medium_Phone_API_36.1',
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$mobile = Join-Path $repo 'remote\mobile'
$native = Join-Path $mobile 'native'
$jniLibs = Join-Path $mobile 'android\app\src\main\jniLibs'
$abis = 'arm64-v8a', 'armeabi-v7a', 'x86_64'
$package = 'io.github.ironyman.zellij_remote'
$flavor = if ($Release) { 'release' } else { 'debug' }
$apk = Join-Path $mobile "build\app\outputs\flutter-apk\app-$flavor.apk"

# Runs a program: Invoke-Native <what it does> <program> <arguments>. (No named parameters: an
# argument such as adb's -W would be taken for an abbreviation of one.)
function Invoke-Native {
    $what, $program, $arguments = $args
    & $program @arguments
    if ($LASTEXITCODE -ne 0) { throw "$what failed (exit code $LASTEXITCODE)" }
}

# the tools: from the environment, else where their installers put them
if (-not $env:ANDROID_HOME) { $env:ANDROID_HOME = Join-Path $env:LOCALAPPDATA 'Android\Sdk' }
if (-not (Test-Path $env:ANDROID_HOME)) { throw "no Android SDK at $env:ANDROID_HOME (set ANDROID_HOME)" }
if (-not $env:JAVA_HOME) {
    $jbr = 'C:\Program Files\Android\Android Studio\jbr'
    if (Test-Path $jbr) { $env:JAVA_HOME = $jbr }
}
$flutter = (Get-Command flutter -ErrorAction SilentlyContinue).Source
if (-not $flutter) {
    $flutter = @("$env:USERPROFILE\flutter\flutter\bin\flutter.bat", "$env:USERPROFILE\flutter\bin\flutter.bat") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
}
# (the SDK's adb, not another one on the PATH, eg. scrcpy's, whose server version may differ)
$adb = Join-Path $env:ANDROID_HOME 'platform-tools\adb.exe'
if (-not (Test-Path $adb)) { $adb = (Get-Command adb -ErrorAction SilentlyContinue).Source }
$emulatorExe = Join-Path $env:ANDROID_HOME 'emulator\emulator.exe'

# The app's fallback fonts (declared in remote/mobile/pubspec.yaml), downloaded rather than kept
# in the repository. Licences: the Noto fonts are under the SIL Open Font License
# (assets/fonts/OFL-Noto.txt), Symbols Nerd Font under assets/fonts/LICENSE-NerdFonts.txt.
$notoFonts = 'https://raw.githubusercontent.com/notofonts/notofonts.github.io/e454dbec6cefaa8ecabfbab59881a68a1af43cb9/fonts'
$fonts = @(
    @{ Name = 'NotoSansSymbols2-Regular.ttf'
       Url = "$notoFonts/NotoSansSymbols2/hinted/ttf/NotoSansSymbols2-Regular.ttf"
       Sha256 = 'c4a0a80f0041ce4be81e2478faad22776d23edb98ae3f0d19bd37044820ecf9d' }
    @{ Name = 'NotoSansSymbols-Regular.ttf'
       Url = "$notoFonts/NotoSansSymbols/hinted/ttf/NotoSansSymbols-Regular.ttf"
       Sha256 = 'd0e98e9a2c046594c5021437273943be7e79e0fd980fde125279e22302212595' }
    @{ Name = 'NotoSansMath-Regular.ttf'
       Url = "$notoFonts/NotoSansMath/hinted/ttf/NotoSansMath-Regular.ttf"
       Sha256 = 'd51afd5739c7ba6c44fcab35a88160e25dfb69a2d4ad0bd99533f8d894af1f96' }
    @{ Name = 'SymbolsNerdFontMono-Regular.ttf'
       Url = 'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/NerdFontsSymbolsOnly/SymbolsNerdFontMono-Regular.ttf'
       Sha256 = 'fe471e538392f51910faab985fa8e192a39dd3426125edd15b71b3680df0e749' }
)

function Test-FontFile([string]$Path, [string]$Sha256) {
    (Test-Path $Path) -and (Get-FileHash $Path -Algorithm SHA256).Hash -eq $Sha256
}

# What the app needs that is not in the repository: the xterm.dart submodule and the fonts.
function Get-Assets {
    if (-not (Test-Path (Join-Path $mobile 'packages\xterm\pubspec.yaml'))) {
        Write-Host 'Getting the xterm.dart submodule...'
        Invoke-Native 'git submodule update' git -C $repo submodule update --init remote/mobile/packages/xterm
    }
    $fontDir = Join-Path $mobile 'assets\fonts'
    $cache = if ($env:ZELLIJ_REMOTE_FONT_CACHE) { $env:ZELLIJ_REMOTE_FONT_CACHE } else { Join-Path $env:LOCALAPPDATA 'zellij-remote\fonts' }
    New-Item -ItemType Directory -Force $fontDir, $cache | Out-Null
    foreach ($font in $fonts) {
        $placed = Join-Path $fontDir $font.Name
        if (Test-FontFile $placed $font.Sha256) { continue }
        # (named by its hash, so that a font of another version is never taken for it)
        $cached = Join-Path $cache "$($font.Sha256)-$($font.Name)"
        if (-not (Test-FontFile $cached $font.Sha256)) {
            Write-Host "Downloading $($font.Name)..."
            $partial = "$cached.part"
            Invoke-WebRequest -Uri $font.Url -OutFile $partial -UseBasicParsing
            if (-not (Test-FontFile $partial $font.Sha256)) {
                Remove-Item $partial -ErrorAction SilentlyContinue
                throw "$($font.Name) from $($font.Url) is not the expected file (SHA-256 mismatch)"
            }
            Move-Item -Force $partial $cached
        }
        Copy-Item $cached $placed -Force
    }
}

if ($Assets) {
    Get-Assets
    Write-Host 'The submodule and the fonts are in place.'
    return
}
if ($Test) {
    if (-not $flutter) { throw 'flutter is not on the PATH (https://docs.flutter.dev/get-started/install)' }
    Get-Assets
    Push-Location $mobile
    try {
        & $flutter test @FlutterArgs
        exit $LASTEXITCODE
    } finally {
        Pop-Location
    }
}

if (-not $NoBuild) {
    if (-not $flutter) { throw 'flutter is not on the PATH (https://docs.flutter.dev/get-started/install)' }

    # 1. the native library, when its inputs are newer than every built ABI's library
    $libraries = $abis | ForEach-Object { Join-Path $jniLibs "$_\libzellij_remote_ffi.so" }
    $inputs = @(
        Get-ChildItem -Recurse -File (Join-Path $repo 'zellij-remote\src'), (Join-Path $native 'src')
        Get-Item (Join-Path $repo 'zellij-remote\Cargo.toml'), (Join-Path $repo 'zellij-remote\build.rs'),
            (Join-Path $repo 'zellij-remote\certs\root.pem'), (Join-Path $native 'Cargo.toml')
        Get-Item (Join-Path $native 'Cargo.lock') -ErrorAction SilentlyContinue
    )
    $newestInput = ($inputs | Measure-Object LastWriteTimeUtc -Maximum).Maximum
    $missing = @($libraries | Where-Object { -not (Test-Path $_) })
    $oldestLibrary = if ($missing.Count -eq 0) { ($libraries | Get-Item | Measure-Object LastWriteTimeUtc -Minimum).Minimum }
    # (a root CA from ZELLIJ_REMOTE_ROOT_CA can't be compared: build, and let cargo decide)
    if ($Force -or $missing.Count -gt 0 -or $newestInput -gt $oldestLibrary -or $env:ZELLIJ_REMOTE_ROOT_CA) {
        if (-not $env:ANDROID_NDK_HOME) {
            $ndk = Get-ChildItem (Join-Path $env:ANDROID_HOME 'ndk') -Directory -ErrorAction SilentlyContinue |
                Sort-Object { [version]$_.Name } | Select-Object -Last 1
            if (-not $ndk) { throw "no Android NDK in $env:ANDROID_HOME\ndk (install it with the SDK manager, or set ANDROID_NDK_HOME)" }
            $env:ANDROID_NDK_HOME = $ndk.FullName
        }
        if (-not (Get-Command cargo-ndk -ErrorAction SilentlyContinue)) { throw 'cargo-ndk is needed: cargo install cargo-ndk' }
        Write-Host "Building the native library (NDK $(Split-Path -Leaf $env:ANDROID_NDK_HOME))..."
        Push-Location $native
        try {
            $targets = $abis | ForEach-Object { '-t'; $_ }
            Invoke-Native 'building the native library' cargo ndk @targets -o $jniLibs build --release
        } finally {
            Pop-Location
        }
        # (cargo leaves an up-to-date library untouched: mark them built, for the next run)
        $libraries | ForEach-Object { (Get-Item $_).LastWriteTimeUtc = [DateTime]::UtcNow }
    } else {
        Write-Host 'The native library is up to date.'
    }

    # 2. the submodule and the fonts
    Get-Assets

    Push-Location $mobile
    try {
        # 3. the Dart packages, when the pubspec changed
        $config = Join-Path $mobile '.dart_tool\package_config.json'
        $pubspecs = Get-Item (Join-Path $mobile 'pubspec.yaml'), (Join-Path $mobile 'pubspec.lock') -ErrorAction SilentlyContinue
        if (-not (Test-Path $config) -or ($pubspecs | Where-Object { $_.LastWriteTimeUtc -gt (Get-Item $config).LastWriteTimeUtc })) {
            Write-Host 'Getting the Dart packages...'
            Invoke-Native 'flutter pub get' $flutter pub get
        }

        if ($Run) {
            $runOn = if ($Device) { @('-d', $Device) } else { @() }
            Write-Host "flutter run $(($runOn + $FlutterArgs) -join ' ')"
            & $flutter run @runOn @FlutterArgs
            exit $LASTEXITCODE
        }

        # 4. the APK (flutter and gradle skip what is up to date)
        Write-Host "Building the $flavor APK..."
        Invoke-Native 'flutter build apk' $flutter build apk "--$flavor"
    } finally {
        Pop-Location
    }
}

if (-not ($Install -or $Launch)) {
    if (Test-Path $apk) { Write-Host "APK: $apk" } else { Write-Warning "There is no $flavor APK yet: run without -NoBuild." }
    return
}
if (-not (Test-Path $apk)) { throw "there is no $flavor APK ($apk): run without -NoBuild" }
if (-not $adb) { throw "adb is missing: install the Android SDK platform tools" }

function Get-Devices {
    & $adb devices | Select-Object -Skip 1 | Where-Object { $_ -match "^(\S+)\s+device$" } | ForEach-Object { $Matches[1] }
}

# the device: the one named, else a phone; an emulator only with -Emulator (a running one, else a
# new one)
$devices = @(Get-Devices)
if ($Device) {
    if ($devices -notcontains $Device) { throw "$Device is not connected (adb devices: $($devices -join ', '))" }
} elseif (-not $Emulator) {
    $phones = @($devices | Where-Object { $_ -notlike 'emulator-*' })
    if ($phones.Count -eq 0) {
        throw 'no phone is connected (USB or wireless debugging, and allowed on the phone): connect one, or use -Emulator'
    }
    $Device = $phones[0]
    if ($phones.Count -gt 1) { Write-Host "Phones: $($phones -join ', '); using $Device (-Device picks another)" }
} else {
    $Device = $devices | Where-Object { $_ -like 'emulator-*' } | Select-Object -First 1
    if (-not $Device) {
        if (-not (Test-Path $emulatorExe)) { throw "no emulator at $emulatorExe" }
        $avds = & $emulatorExe -list-avds
        if ($avds -notcontains $Avd) { throw "no emulator named $Avd (emulator -list-avds: $($avds -join ', '))" }
        Write-Host "Booting the emulator $Avd..."
        Start-Process $emulatorExe -ArgumentList '-avd', $Avd -WindowStyle Minimized
        $deadline = (Get-Date).AddMinutes(4)
        while (-not $Device) {
            if ((Get-Date) -gt $deadline) { throw "the emulator $Avd did not come up" }
            Start-Sleep -Seconds 2
            $Device = Get-Devices | Where-Object { $_ -like 'emulator-*' } | Select-Object -First 1
        }
        while ((& $adb -s $Device shell getprop sys.boot_completed 2>$null) -ne '1') {
            if ((Get-Date) -gt $deadline) { throw "the emulator $Avd did not finish booting" }
            Start-Sleep -Seconds 2
        }
    }
}
Write-Host "Installing on $Device..."
Invoke-Native 'adb install' $adb -s $Device install -r $apk
if ($Launch) {
    Write-Host 'Starting the app...'
    Invoke-Native 'starting the app' $adb -s $Device shell am start -W -n "$package/.MainActivity"
}
