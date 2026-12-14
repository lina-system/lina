#!/usr/bin/env bash
# A workflow or composite action runs an outside action only at a 40-character commit SHA: a tag
# or a branch can be moved to other code after review (docs/development/ci.md).
set -euo pipefail

repo="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
cd "$repo"

unpinned="$(
    grep -rnE '^[[:space:]]*(-[[:space:]]+)?uses:' .github --include='*.yml' --include='*.yaml' |
        grep -vE 'uses:[[:space:]]*(\./|[^@[:space:]]+@[0-9a-f]{40}([[:space:]]|$))' ||
        true
)"
if [[ -n "$unpinned" ]]; then
    printf '%s\n' "$unpinned" >&2
    echo "pin the action to its commit SHA and keep the tag as a comment:" \
        "uses: <owner>/<action>@<40-character sha> # <tag>" >&2
    exit 1
fi
