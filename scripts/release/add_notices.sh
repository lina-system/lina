#!/usr/bin/env bash
# add_notices.sh ARCHIVE DIR: copies every licence and notice file LICENSES/release-notices.txt lists for ARCHIVE
# (lina-server or lina-agent-runtime) into DIR/licenses/, each at its path in this repository, so two files of one name do not meet.
# Fails when the list names no file for ARCHIVE or a listed file is missing.
set -euo pipefail

archive="$1"
dir="$2"
repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

mapfile -t paths < <(awk -v archive="$archive" '
    /^[[:space:]]*(#|$)/ { next }
    { for (i = 2; i <= NF; i++) if ($i == archive) print $1 }
' "$repo/LICENSES/release-notices.txt")
if ((${#paths[@]} == 0)); then
    echo "LICENSES/release-notices.txt lists no file for the archive $archive" >&2
    exit 1
fi
for path in "${paths[@]}"; do
    mkdir -p "$dir/licenses/$(dirname "$path")"
    cp "$repo/$path" "$dir/licenses/$path"
done
