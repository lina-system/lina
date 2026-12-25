#!/usr/bin/env bash
# previous_release.sh <tag> < <published tags, one per line>
#
# Prints the published release just before <tag>, which <tag> must upgrade from (docs/development/versioning.md). It is
# not always the newest one: the fix release v0.1.1 may come after v0.2.0. The order is the one install.sh upgrades by.
set -euo pipefail

if (($# != 1)); then
    echo "usage: previous_release.sh <tag> < <published tags, one per line>" >&2
    exit 2
fi

{ cat; echo "$1"; } | tr - '~' | sort -V -u | tr '~' - |
    awk -v tag="$1" '$0 == tag { found = before } { before = $0 } END { if (found == "") exit 1; print found }' || {
    echo "previous_release: no published release comes before $1" >&2
    exit 1
}
