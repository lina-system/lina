#!/usr/bin/env bash
# Each outside source copy must match its record byte for byte: every file listed in the
# sha256 block of <source>/UPSTREAM.md hashes as recorded, and no file in the copy is unlisted.
# crates/ and scripts/ may not name those copies. This script is the one exception.
set -euo pipefail
export LC_ALL=C

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
status=0
for source in paperthin pstack; do
    record="$repo/$source/UPSTREAM.md"
    copy="$repo/$source/upstream"
    sums="$(awk '/^```sha256$/{on=1; next} /^```$/{on=0} on' "$record")"
    if ! (cd "$copy" && sha256sum --check --strict --quiet <<<"$sums"); then
        echo "$source: a file in upstream/ differs from $source/UPSTREAM.md" >&2
        status=1
    fi
    unlisted="$(comm -13 <(cut -c67- <<<"$sums" | sort) <(cd "$copy" && find . -type f -printf '%P\n' | sort))"
    if [[ -n "$unlisted" ]]; then
        printf '%s: files in upstream/ missing from UPSTREAM.md:\n%s\n' "$source" "$unlisted" >&2
        status=1
    fi
done
# paperthin/upstream/* is an exclude glob, not a path into the copy.
named="$(
    cd "$repo"
    grep -n -I -E 'paperthin/upstream/($|[^*])|pstack/upstream/($|[^*])' \
        -r crates scripts \
        --exclude=check_upstream_copies.sh \
        --exclude-dir=target \
        --exclude-dir=__pycache__ \
        --exclude-dir=node_modules \
        || true
)"
if [[ -n "$named" ]]; then
    printf '%s\n' "$named" >&2
    status=1
fi
exit "$status"
