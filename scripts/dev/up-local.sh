#!/usr/bin/env bash
# Builds LINA for this computer and runs it:
#   scripts/dev/up-local.sh [--build-only] [CONFIG]
# CONFIG is ~/lina/lina.conf unless named. docs/operations/one-mac.md says what goes in it.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
run=true
[ "${1:-}" = "--build-only" ] && { run=false; shift; }
[ $# -le 1 ] || { echo "usage: scripts/dev/up-local.sh [--build-only] [CONFIG]" >&2; exit 2; }
config=${1:-$HOME/lina/lina.conf}
if $run && [ ! -f "$config" ]; then
    echo "up-local: there is no $config. docs/operations/one-mac.md shows how to write it" >&2
    exit 2
fi
command -v cargo >/dev/null || { echo "up-local: cargo is missing. Install Rust from https://rustup.rs" >&2; exit 2; }

target=${CARGO_TARGET_DIR:-$root/crates/target}
case $target in /*) ;; *) target=$PWD/$target ;; esac
build() { cargo build --release --locked --manifest-path "$root/crates/Cargo.toml" --target-dir "$target" "$@"; }
build -p lina-core -p lina-telegram
# The lock file holds the commit of Psyche that the bridge names, so this is the worker that the
# core accepts. Cargo builds a program of a dependency only by itself.
build -p psys-tools --bin psyche-worker

# The core looks for its product beside itself, like for the two other programs.
programs=$target/release
ln -sfn "$root/agents" "$programs/agents"
if $run; then
    exec "$programs/lina-core" up --config "$config"
fi
echo "$programs/lina-core"
