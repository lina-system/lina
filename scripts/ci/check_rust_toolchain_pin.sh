#!/usr/bin/env bash
# rust-toolchain.toml is the one place that names the Rust compiler version. A `cargo +1.x`
# or a `rustup toolchain install 1.x` in a workflow or script would override it (docs/development/ci.md).
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
named="$(
    cd "$repo"
    grep -n -I -E \
        '(cargo|rustc|rustdoc) \+[^ ]|rustup (toolchain install|install|run|default|override set) +[^- ]|RUSTUP_TOOLCHAIN=[^ ]' \
        -r .github/workflows scripts \
        --exclude=check_rust_toolchain_pin.sh \
        --exclude-dir=__pycache__ \
        --exclude-dir=node_modules \
        || true
)"
if [[ -n "$named" ]]; then
    printf '%s\n' "$named" >&2
    echo "name the Rust toolchain only in rust-toolchain.toml" >&2
    exit 1
fi
