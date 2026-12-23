#!/usr/bin/env bash
# check_upgrade.sh <folder with the previous release> <folder with the candidate> <gateway url>
#
# Proves the upgrade and its way back. Runs as the user on a machine with no LINA on it, which check_install.sh sets up;
# each folder holds one lina-server archive for this machine and its SHA256SUMS. It
#   - installs the previous release with that release's own install.sh and says something to LINA;
#   - upgrades with a pg_dump that fails, and asserts that the run stops and the programs, the store's migrations and
#     the running server are the previous release's, untouched;
#   - upgrades, and asserts that the backup is where the output says and that what was said is still there;
#   - writes to the upgraded store, runs the restore command as printed, and asserts that the previous release answers
#     with what was said before the upgrade and without the later write;
#   - upgrades a second time, which keeps the first backup.
set -euo pipefail

if (($# != 3)); then
    echo "usage: check_upgrade.sh <folder with the previous release> <folder with the candidate> <gateway url>" >&2
    exit 2
fi
previous=$1 candidate=$2 gateway=$3
root=$HOME/lina-server
core=http://127.0.0.1:8642
said="The spare key is under the blue flowerpot."
# Not in /tmp, which a throwaway machine mounts noexec: the failing docker below must run.
tmp=$(mktemp -d "$HOME/.check-upgrade.XXXXXX")

cleanup() {
    local status=$?
    trap - EXIT
    if ((status != 0)); then
        for out in "$tmp"/*.out; do
            echo "--- ${out##*/}" >&2
            cat "$out" >&2
        done
    fi
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT

fail() {
    echo "check_upgrade: FAILED: $*" >&2
    exit 1
}

expect() {
    echo "ok: $1"
}

# install_from <folder>: that release's own script, which arrives on stdin as it does from the README command.
install_from() {
    local archive=("$1"/lina-server-*.tar.gz)
    tar -xzf "${archive[0]}" -O --wildcards '*/install.sh' >"$tmp/install.sh"
    bash -s -- --from "$1" --gateway "$gateway" --model mock/mock --name Before <"$tmp/install.sh"
}

setting() {
    sed -n "s/^$1=//p" "$root/env"
}

talk() {
    curl -sS --fail --retry 60 --retry-delay 1 --retry-connrefused --max-time 300 -H "X-Lina-Token: $(setting LINA_APP_TOKEN)" "$@" "$core/api/lina/agents/lina/talk"
}

db() {
    docker exec lina-server-db-1 psql -U lina -d lina -Atc "$1"
}

migrations() {
    db "SELECT count(*), max(version) FROM public.schema_migrations"
}

person() {
    LINA_STORE_OWNER_DSN=$(setting LINA_STORE_OWNER_DSN) "$root/lina-core" person "$@"
}

programs() {
    (cd "$root" && find lina-* install.sh lina-server.service app skills store -type f -exec sha256sum {} + | sort -k 2)
}

heard() {
    talk >"$tmp/history.json"
    grep -qF "$said" "$tmp/history.json"
}

old() {
    [[ $("$root/lina-core" --version) == "$old_version" ]] || fail "$1: lina-core is not the previous release's"
    [[ $(migrations) == "$old_migrations" ]] || fail "$1: the store's migrations are not the previous release's: $(migrations)"
    heard || fail "$1: what was said before the upgrade is not there"
    [[ $(systemctl --user is-active lina-server) == active ]] || fail "$1: lina-server is not active"
}

# --- the previous release, with data ---------------------------------------------------------------------------

install_from "$previous" >"$tmp/previous.out" 2>&1 || fail "the previous release does not install"
talk -N -H 'content-type: application/json' -H 'X-Lina-Client: terminal' \
    -d "{\"parts\":[{\"type\":\"text\",\"text\":\"$said\"}]}" >"$tmp/said.out"
old_version=$("$root/lina-core" --version)
old_migrations=$(migrations)
old "the previous release"
programs >"$tmp/programs"
expect "$old_version is installed and holds what was said"

# --- a backup that fails ---------------------------------------------------------------------------------------

mkdir "$tmp/bin"
cat >"$tmp/bin/docker" <<EOF
#!/usr/bin/env bash
if [[ " \$* " == *" pg_dump "* ]]; then
    echo "pg_dump: error: could not write to output file: No space left on device" >&2
    exit 1
fi
exec $(command -v docker) "\$@"
EOF
chmod 755 "$tmp/bin/docker"
if PATH=$tmp/bin:$PATH install_from "$candidate" >"$tmp/failed.out" 2>&1; then
    fail "the upgrade went on without a backup"
fi
grep -q "No space left on device" "$tmp/failed.out" || fail "the upgrade did not stop at the backup"
old "after a failed backup"
diff "$tmp/programs" <(programs) || fail "a failed backup changed the programs"
[[ -z $(ls "$root/backups") ]] || fail "a failed backup left a folder behind"
expect "a failed backup stops the upgrade; programs, store and server are untouched"

# --- the upgrade -----------------------------------------------------------------------------------------------

install_from "$candidate" >"$tmp/upgrade.out" 2>&1 || fail "the upgrade failed"
new_version=$("$root/lina-core" --version)
[[ $new_version != "$old_version" ]] || fail "the upgrade left $old_version"
backup=$(sed -n 's/^Backup: *//p' "$tmp/upgrade.out" | tail -n 1)
restore=$(sed -n 's/^Restore it: *//p' "$tmp/upgrade.out" | tail -n 1)
[[ ${backup##*/} =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ && -s $backup/db.dump && $restore == "bash "* ]] || fail "the output names no dated backup or no restore command: '$backup', '$restore'"
heard || fail "the upgraded server lost what was said"
expect "$new_version runs, and the output names the backup $backup"

# --- the way back ----------------------------------------------------------------------------------------------

person set --name After
[[ $(person show) == *After* ]] || fail "the write to the upgraded store is not there"
bash -c "$restore" >"$tmp/restore.out" 2>&1 || fail "the printed restore command failed: $restore"
old "after the restore"
[[ $(person show) == *Before* ]] || fail "the restored store is not the one of the backup: $(person show)"
diff "$tmp/programs" <(programs | grep -v ' lina-agent-runtime$') || fail "the restore did not bring the programs back"
expect "the printed command brings $old_version back with its data"

# --- once more -------------------------------------------------------------------------------------------------

install_from "$candidate" >"$tmp/again.out" 2>&1 || fail "the second upgrade failed"
[[ $("$root/lina-core" --version) == "$new_version" ]] || fail "the second upgrade did not install $new_version"
heard || fail "the second upgrade lost what was said"
[[ -s $backup/db.dump && $(find "$root/backups" -name db.dump | wc -l) == 2 ]] || fail "the second upgrade did not keep both backups"
expect "a second upgrade works and keeps the first backup"
echo "check_upgrade: passed from $old_version to $new_version"
