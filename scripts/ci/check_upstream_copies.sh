#!/usr/bin/env bash
# Each outside source copy must match its record byte for byte: every file listed in the
# sha256 block of <source>/UPSTREAM.md hashes as recorded, and no file in the copy is unlisted.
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
exit "$status"
