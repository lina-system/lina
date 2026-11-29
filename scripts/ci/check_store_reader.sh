#!/usr/bin/env bash
# Require the packaged executable before the Linux tests can fall back or skip.
set -euo pipefail

if ! reader=$(type -P lina-store-reader); then
    echo "lina-store-reader is missing from PATH" >&2
    exit 1
fi

response=$(printf '%s\n' '{"agent_id":"ci","query":"check","sources":[],"limit":1}' |
    timeout 10 "$reader" serve)
if [[ "$response" != '[]' ]]; then
    echo "lina-store-reader did not return the expected empty response" >&2
    exit 1
fi
