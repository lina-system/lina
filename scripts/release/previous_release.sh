#!/usr/bin/env bash
# previous_release.sh <tag> < <published tags, one per line>
# previous_release.sh --github <tag>
# Only a successful GitHub lookup may return success with no predecessor.
#
# Prints the published release just before <tag>, which <tag> must upgrade from (docs/development/versioning.md). It is
# not always the newest one: the fix release v0.1.1 may come after v0.2.0. The order is the one install.sh upgrades by.
set -euo pipefail

github=false
if [[ ${1:-} == --github ]]; then
    github=true
    shift
fi
if (($# != 1)) || [[ ! $1 =~ ^v[0-9]+\.[0-9]+\.[0-9]+([-+][a-zA-Z0-9._+-]+)?$ ]]; then
    echo "usage: previous_release.sh [--github] <tag>" >&2
    exit 2
fi

# Read every page before printing a tag. A failed request can still have written a valid first page.
if $github; then
    tags=$(gh api --paginate "repos/${GITHUB_REPOSITORY:?}/releases?per_page=100" |
        jq -sr '
            if length == 0 or any(.[]; type != "array") then error("expected release pages") else .[][] end |
            if (.draft | type) != "boolean" then error("missing release status")
            elif .draft then empty
            elif (.tag_name | test("^v[0-9]+\\.[0-9]+\\.[0-9]+([-+][a-zA-Z0-9._+-]+)?\\z")) then .tag_name
            else error("invalid published release tag") end
        ') || { echo "previous_release: could not read published releases" >&2; exit 1; }
else
    tags=$(cat)
fi

previous=$(printf '%s\n' "$tags" "$1" | tr - '~' | sort -V -u | tr '~' - |
    awk -v tag="$1" '$0 == tag { found = before } { before = $0 } END { if (found != "") print found }')
if [[ -n $previous ]]; then
    echo "$previous"
elif ! $github; then
    echo "previous_release: no published release comes before $1" >&2
    exit 1
fi
