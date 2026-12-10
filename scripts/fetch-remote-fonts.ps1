<#
.SYNOPSIS
    Puts the Zellij Remote app's fallback fonts in remote/mobile/assets/fonts, which the app's
    pubspec.yaml declares (they are not in the repository).

.DESCRIPTION
    Each font is downloaded once, from a pinned release or commit, checked against its SHA-256,
    and kept in a cache outside the repository (%LOCALAPPDATA%\zellij-remote\fonts, or
    -CacheDir), from which later runs copy it. Fonts already in place and intact are left alone.

    build-flutter.ps1 runs this before it builds. Run it by hand before `flutter run` or
    `flutter test` in a fresh checkout.

    Licences: the Noto fonts are under the SIL Open Font License (assets/fonts/OFL-Noto.txt),
    Symbols Nerd Font under the licences in assets/fonts/LICENSE-NerdFonts.txt.

.PARAMETER CacheDir
    Where downloaded fonts are kept.

.EXAMPLE
    .\scripts\fetch-remote-fonts.ps1
#>
[CmdletBinding()]
param(
    [string]$CacheDir = (Join-Path $env:LOCALAPPDATA 'zellij-remote\fonts')
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$target = Join-Path $repo 'remote\mobile\assets\fonts'

$noto = 'https://raw.githubusercontent.com/notofonts/notofonts.github.io/e454dbec6cefaa8ecabfbab59881a68a1af43cb9/fonts'
$fonts = @(
    @{ Name = 'NotoSansSymbols2-Regular.ttf'
       Url = "$noto/NotoSansSymbols2/hinted/ttf/NotoSansSymbols2-Regular.ttf"
       Sha256 = 'c4a0a80f0041ce4be81e2478faad22776d23edb98ae3f0d19bd37044820ecf9d' }
    @{ Name = 'NotoSansSymbols-Regular.ttf'
       Url = "$noto/NotoSansSymbols/hinted/ttf/NotoSansSymbols-Regular.ttf"
       Sha256 = 'd0e98e9a2c046594c5021437273943be7e79e0fd980fde125279e22302212595' }
    @{ Name = 'NotoSansMath-Regular.ttf'
       Url = "$noto/NotoSansMath/hinted/ttf/NotoSansMath-Regular.ttf"
       Sha256 = 'd51afd5739c7ba6c44fcab35a88160e25dfb69a2d4ad0bd99533f8d894af1f96' }
    @{ Name = 'SymbolsNerdFontMono-Regular.ttf'
       Url = 'https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/NerdFontsSymbolsOnly/SymbolsNerdFontMono-Regular.ttf'
       Sha256 = 'fe471e538392f51910faab985fa8e192a39dd3426125edd15b71b3680df0e749' }
)

function Test-Font([string]$Path, [string]$Sha256) {
    (Test-Path $Path) -and (Get-FileHash $Path -Algorithm SHA256).Hash -eq $Sha256
}

New-Item -ItemType Directory -Force $target, $CacheDir | Out-Null
foreach ($font in $fonts) {
    $placed = Join-Path $target $font.Name
    if (Test-Font $placed $font.Sha256) { continue }
    # (named by its hash, so that a font of another version is never taken for it)
    $cached = Join-Path $CacheDir "$($font.Sha256)-$($font.Name)"
    if (-not (Test-Font $cached $font.Sha256)) {
        Write-Host "Downloading $($font.Name)..."
        $partial = "$cached.part"
        Invoke-WebRequest -Uri $font.Url -OutFile $partial -UseBasicParsing
        if (-not (Test-Font $partial $font.Sha256)) {
            Remove-Item $partial -ErrorAction SilentlyContinue
            throw "$($font.Name) from $($font.Url) is not the expected file (SHA-256 mismatch)"
        }
        Move-Item -Force $partial $cached
    }
    Copy-Item $cached $placed -Force
}
Write-Host 'The fonts are in place.'
