#!/usr/bin/env bash
# The core's own turn loop, MCP client, hook runner and web seed were deleted for the engine (#106, #115): every
# turn runs on the engine. None of their modules comes back as a file, a folder or a `mod` line, and neither does the turn host crate.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
src="$repo/core/src"
# Module paths under src/, without ".rs".
modules=(
    turn round steer compress serve/questions hooks mcp web
    tools/checklist tools/checkpoint tools/fuzzy tools/guard tools/patch tools/probe tools/read_file
    tools/search_files tools/terminal tools/v4a tools/write_file
)
# Keep the original paths and their counterparts after serve and tools moved under adapters.
modules+=("${modules[@]/#/adapters/}")

if [[ ! -f "$src/lib.rs" ]]; then
    echo "core/src/lib.rs is not there: this check reads the core's sources" >&2
    exit 1
fi

found=()
for module in "${modules[@]}"; do
    if [[ -e "$src/$module.rs" || -e "$src/$module" ]]; then
        found+=("core/src/$module is back")
    fi
    name="${module##*/}"
    if [[ "$module" == */* ]]; then
        declaring="$src/${module%/*}.rs"
    else
        declaring="$src/lib.rs"
    fi
    # Comment lines dropped; an attribute before the declaration does not hide it.
    if [[ -f "$declaring" ]] && grep -v -E '^[[:space:]]*//' "$declaring" | grep -E "(^|[^A-Za-z0-9_])mod[[:space:]]+$name([^A-Za-z0-9_]|\$)" >/dev/null; then
        found+=("${declaring#"$repo/"} declares mod $name")
    fi
done
if [[ -e "$repo/crates/lina-turn-host/Cargo.toml" ]]; then
    found+=("crates/lina-turn-host is back")
fi

if (( ${#found[@]} )); then
    printf '%s\n' "${found[@]}" >&2
    echo "the core's own turn loop, MCP client, hook runner and web seed stay deleted. Psyche runs each turn." >&2
    exit 1
fi
