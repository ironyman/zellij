#!/usr/bin/env bash
# Builds Zellij on macOS (the counterpart of scripts/build.ps1).
#
# Steps:
#   1. Ensures the wasm32-wasip1 Rust target is installed.
#   2. Rebuilds (in release mode) every default plugin whose sources are newer than its asset in
#      zellij-utils/assets/plugins, and copies the result there. The zellij binary embeds these
#      assets at compile time.
#   3. Builds the zellij binary (without `vendored_curl`, using the system libcurl).
#   4. Optionally launches it.
#
# Usage: scripts/build.sh [options] [-- zellij args...]
#   --release        Build the zellij binary in release mode (plugins are always release).
#   --launch         Run zellij after building. Arguments after `--` are passed through,
#                    eg. scripts/build.sh --launch -- --layout compact
#   --all-plugins    Rebuild every plugin, even if its asset looks up to date.
#   --skip-plugins   Do not build plugins, use the assets already in zellij-utils/assets/plugins.
#   --vendored-curl  Build with the `vendored_curl` feature (compiles curl/OpenSSL from source).
#   -h, --help       Show this help.

# note: macOS ships bash 3.2, so no associative arrays / mapfile here
set -euo pipefail

release=0
launch=0
all_plugins=0
skip_plugins=0
vendored_curl=0
zellij_args=()

while [ $# -gt 0 ]; do
    case "$1" in
        --release) release=1 ;;
        --launch) launch=1 ;;
        --all-plugins) all_plugins=1 ;;
        --skip-plugins) skip_plugins=1 ;;
        --vendored-curl) vendored_curl=1 ;;
        -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        --) shift; zellij_args=("$@"); break ;;
        *) echo "unknown option: $1 (zellij arguments go after --)" >&2; exit 2 ;;
    esac
    shift
done

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
assets="$repo/zellij-utils/assets/plugins"
# plugins that are only used by tests, built by `cargo xtask` with extra artifacts
test_only_plugins=" fixture-plugin-for-tests "

info() { printf '\033[36m>> %s\033[0m\n' "$*"; }
run_cargo() {
    printf '\033[90m> cargo %s\033[0m\n' "$*"
    cargo "$@"
}

# true if any .rs / Cargo.toml under $1 (outside target/) is newer than file $2
sources_newer_than() {
    [ -n "$(find "$1" -path '*/target' -prune -o \
        \( -name '*.rs' -o -name 'Cargo.toml' \) -newer "$2" -print 2>/dev/null | head -n 1)" ]
}

cd "$repo"

# rustup installs into ~/.cargo/bin, which isn't on PATH in non-login shells
if ! command -v cargo >/dev/null 2>&1 && [ -x "${CARGO_HOME:-$HOME/.cargo}/bin/cargo" ]; then
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
fi
for tool in cargo rustup; do
    command -v "$tool" >/dev/null 2>&1 || { echo "$tool not found - install Rust from https://rustup.rs" >&2; exit 1; }
done

# 1. wasm target
if ! rustup target list --installed | grep -qx 'wasm32-wasip1'; then
    info 'Installing the wasm32-wasip1 target'
    rustup target add wasm32-wasip1
fi

# 2. plugins
if [ "$skip_plugins" -eq 0 ]; then
    stale=()
    for dir in "$repo"/default-plugins/*/; do
        dir="${dir%/}"
        name="$(basename "$dir")"
        case "$test_only_plugins" in *" $name "*) continue ;; esac
        asset="$assets/$name.wasm"
        if [ "$all_plugins" -eq 1 ] || [ ! -f "$asset" ] || sources_newer_than "$dir" "$asset"; then
            stale+=("$name")
        fi
    done
    if [ ${#stale[@]} -gt 0 ]; then
        info "Building plugins: ${stale[*]}"
        cargo_args=(build --target wasm32-wasip1 --release)
        for name in "${stale[@]}"; do cargo_args+=(-p "$name"); done
        run_cargo "${cargo_args[@]}"
        for name in "${stale[@]}"; do
            cp -f "$repo/target/wasm32-wasip1/release/$name.wasm" "$assets/$name.wasm"
        done
    else
        info 'Plugin assets are up to date'
    fi
fi

# 3. zellij
if [ "$release" -eq 1 ]; then profile_dir=release; else profile_dir=debug; fi
exe="$repo/target/$profile_dir/zellij"
info 'Building zellij'
# without `plugins_from_target` the binary embeds the assets from step 2
features=web_server_capability
if [ "$vendored_curl" -eq 1 ]; then features="$features,vendored_curl"; fi
cargo_args=(build --no-default-features --features "$features")
if [ "$release" -eq 1 ]; then cargo_args+=(--release); fi
run_cargo "${cargo_args[@]}"

printf '\033[32m>> Built %s\033[0m\n' "$exe"

# 4. launch
if [ "$launch" -eq 1 ]; then
    info "Launching zellij ${zellij_args[*]:-}"
    exec "$exe" ${zellij_args[@]+"${zellij_args[@]}"}
fi
