#!/usr/bin/env bash
set -euo pipefail

source_dir=$1
key=$2
binary="$source_dir/lina-engine"
[[ -f "$binary" && -x "$binary" && ! -L "$binary" && -f "$source_dir/manifest" ]] || exit 1
digest=$(sha256sum < "$binary")
[[ $(<"$source_dir/manifest") == "$key ${digest%% *}" ]] || exit 1
mkdir -p engine/packages/coding-agent/dist
install -m 755 "$binary" engine/packages/coding-agent/dist/lina-engine
