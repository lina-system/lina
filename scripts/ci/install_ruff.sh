#!/usr/bin/env bash
# Print only the verified installation directory for GITHUB_PATH or immediate use.
set -euo pipefail

version=0.15.13
sha256=66ac0b0582c8d24badc210b8e933e9aa0ad6707414e236409c9b9ad638972fb9
name=ruff-x86_64-unknown-linux-musl
archive="$RUNNER_TEMP/ruff.tar.gz"

curl -fsSL --retry 3 -o "$archive" "https://github.com/astral-sh/ruff/releases/download/$version/$name.tar.gz"
echo "$sha256  $archive" | sha256sum -c - >&2
tar -xzf "$archive" -C "$RUNNER_TEMP"
echo "$RUNNER_TEMP/$name"
