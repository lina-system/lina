#!/usr/bin/env bash
# pack_server.sh VERSION TARGET BINARIES ENGINE APP CRATE_NOTICES NPM_NOTICES OUT
#
# Writes OUT/lina-server-VERSION-TARGET.tar.gz: the one archive `deploy/server/install.sh` unpacks into
# ~/lina-server. This script is the only definition of its layout; release.yml calls it and a build host can run it
# by hand. The archive holds one folder of the same name:
#
#   lina-core lina-node lina-telegram lina-agent-runtime   mode 755
#   install.sh install-node.sh                      mode 755
#   lina-node.apparmor
#   lina-server.service
#   app/                                            the web app's build
#   skills/                                         toolbox/skills
#   store/compose.yaml store/initdb/                from storage/postgres
#   licenses/                                       LICENSES/release-notices.txt for lina-server, and both notice files
#
# BINARIES is a folder with lina-core, lina-node and lina-telegram. ENGINE is the lina-agent-runtime binary. APP is the
# web app's build folder. Fails when a part is missing, so an archive never ships short.
#
# PACK_SERVER_SOURCE names the tree that holds services/ and toolbox/skills (default: this repository). Only the
# tests set it, to pack a small fake tree.
set -euo pipefail
umask 022

if (($# != 8)); then
    echo "usage: pack_server.sh VERSION TARGET BINARIES ENGINE APP CRATE_NOTICES NPM_NOTICES OUT" >&2
    exit 2
fi
version="$1" target="$2" binaries="$3" engine="$4" app="$5" crate_notices="$6" npm_notices="$7" out="$8"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source="${PACK_SERVER_SOURCE:-$(cd "$here/../.." && pwd)}"
name="lina-server-$version-$target"

missing=()
for bin in lina-core lina-node lina-telegram; do
    [[ -f "$binaries/$bin" ]] || missing+=("$binaries/$bin")
done
for file in "$engine" "$app/index.html" "$crate_notices" "$npm_notices" \
    "$source/deploy/server/install.sh" "$source/deploy/server/lina-server.service" \
    "$source/deploy/server/install-node.sh" "$source/deploy/server/lina-node.apparmor" \
    "$source/storage/postgres/compose.yaml"; do
    [[ -f "$file" ]] || missing+=("$file")
done
for dir in "$source/storage/postgres/initdb" "$source/toolbox/skills"; do
    [[ -d "$dir" ]] || missing+=("$dir")
done
if ((${#missing[@]} > 0)); then
    printf 'pack_server.sh: missing part: %s\n' "${missing[@]}" >&2
    exit 1
fi

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
mkdir -p "$root/store" "$root/licenses" "$out"
out="$(cd "$out" && pwd)"

cp "$binaries/lina-core" "$binaries/lina-node" "$binaries/lina-telegram" "$root/"
cp "$engine" "$root/lina-agent-runtime"
cp "$source/deploy/server/install.sh" "$source/deploy/server/lina-server.service" "$root/"
install -m 755 "$source/deploy/server/install-node.sh" "$root/"
install -m 644 "$source/deploy/server/lina-node.apparmor" "$root/"
cp -R "$app" "$root/app"
cp -R "$source/toolbox/skills" "$root/skills"
cp "$source/storage/postgres/compose.yaml" "$root/store/"
cp -R "$source/storage/postgres/initdb" "$root/store/"
cp "$crate_notices" "$npm_notices" "$root/licenses/"
"$here/add_notices.sh" lina-server "$root"

chmod 755 "$root"/lina-core "$root"/lina-node "$root"/lina-telegram "$root"/lina-agent-runtime "$root"/install.sh

# COPYFILE_DISABLE: on macOS, tar adds a ._ entry for every file with extended attributes.
COPYFILE_DISABLE=1 tar -C "$stage" -czf "$out/$name.tar.gz" --owner=0 --group=0 --numeric-owner "$name"
echo "$out/$name.tar.gz"
