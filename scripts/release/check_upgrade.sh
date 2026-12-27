#!/usr/bin/env bash
# check_upgrade.sh <folder with the previous release> <folder with the candidate> <gateway url>
#
# Proves the upgrade and its way back. Runs as the user on a machine with no LINA on it, which check_install.sh sets up;
# each folder holds one lina-server archive for this machine and its SHA256SUMS. It
#   - cuts the previous release's first install short before its service, and asserts that the candidate's command finishes
#     it, upgrades it with a backup and can go back;
#   - installs the previous release with that release's own install.sh and says something to LINA;
#   - upgrades with a pg_dump that fails, and asserts that the run stops and the programs, the store's migrations and
#     the running server are the previous release's, untouched, also when a run killed before it had stopped the server;
#   - upgrades with a backup that reports success but is empty, cut short or lacks a repository, and asserts the same and
#     that the output says what is wrong, while a repository that belongs to no area is named and stops nothing;
#   - upgrades, and asserts that the backup is where the output says and that what was said is still there, and that a
#     second run of the command during the backup is refused, and that the new release answers a message;
#   - writes to the upgraded store, runs the restore command as printed, and asserts that the previous release answers
#     with what was said before the upgrade and without the later write, with its engine's state where it had it;
#   - kills an upgrade halfway through replacing the programs, and asserts that a restore during it is refused; runs the
#     command again, and asserts that the restore command each of the two runs printed gives back the whole previous
#     release with its data;
#   - kills an upgrade before and after its migrations, and asserts that a run which then stops early starts the server
#     again only when the programs in place are those that were running;
#   - upgrades with a migration that fails, and asserts that a second failing run, a later release's failing or killed upgrade,
#     also after going back to the release that never finished, and the run which then finishes all print that same backup and restore command, however old the backup is, that the
#     command gives back the previous release, and that the next upgrade which finishes removes the old backup;
#   - runs the command on the upgraded server, and asserts that it removes a backup of more than 30 days ago;
#   - removes a device, forgets a message, excludes a detail and leaves a chat room out after the upgrade, and asserts that no restore brings one back: a
#     previous release that cannot apply the list of them is refused, and the store in place stays; one that can comes back
#     without them, also after a list of another installation, a restore that failed and one that was cut short, during
#     which the server does not start and another backup is refused.
set -euo pipefail

if (($# != 3)); then
    echo "usage: check_upgrade.sh <folder with the previous release> <folder with the candidate> <gateway url>" >&2
    exit 2
fi
previous=$1 candidate=$2 gateway=$3
# Only check_install.sh can establish that no predecessor exists. A missing
# download here is a failed upgrade check, even for the first release.
shopt -s nullglob
previous_archives=("$previous"/lina-server-*.tar.gz)
shopt -u nullglob
if ((${#previous_archives[@]} != 1)) || [[ ! -f $previous/SHA256SUMS ]]; then
    echo "check_upgrade: expected one previous release archive and SHA256SUMS in $previous" >&2
    exit 1
fi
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

# say <text> <which release>: LINA must answer it, which takes the engine too and not the core alone
say() {
    talk -N -H 'content-type: application/json' -H 'X-Lina-Client: terminal' \
        -d "{\"parts\":[{\"type\":\"text\",\"text\":\"$1\"}]}" >"$tmp/said.out"
    grep -q '^event: assistant.completed' "$tmp/said.out" || fail "$2 does not answer a message"
}

db() {
    docker exec lina-server-db-1 psql -U lina -d lina -Atc "$1"
}

# settings <json>: a revision with these top-level settings over the newest ones.
settings() {
    db "INSERT INTO public.settings (rev, by, base, settings) SELECT coalesce(max(rev), 0) + 1, '{}', coalesce(max(rev), 0),
        coalesce((SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1), '{}') || '$1' FROM public.settings" >/dev/null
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

# printed <label> <output>: the value after the label's last line
printed() {
    sed -n "s/^$1: *//p" "$2" | tail -n 1
}

# go_back <restore command> <what>: runs it as printed; the whole previous release is back, with nothing of the newer one
go_back() {
    bash -c "$1" >"$tmp/restore.out" 2>&1 || fail "$2: the printed restore command failed: $1"
    old "$2"
    [[ $(person show) == *Before* ]] || fail "$2: the restored store is not the one of the backup: $(person show)"
    diff "$tmp/programs" <(programs) || fail "$2: the programs are not exactly the previous release's"
    diff "$tmp/marks" <(engine_marks) || fail "$2: the engine's state is not where the previous release has it"
}

# The files of this check in the engine's state, which an engine may rename as it starts.
engine_marks() {
    (cd "$root/engine/state" && find . -name check-upgrade | sort)
}

# age <folder of a backup>: as if the backup had been taken 31 days ago
age() {
    touch -d '31 days ago' "$1/names" "$1"
}

# rooms <text>: how many stored messages of a chat room say it
rooms() {
    local messages=channels.messages
    [[ -n $(db "SELECT to_regclass('$messages')") ]] || messages=memory.channel_messages
    db "SELECT count(*) FROM $messages WHERE text LIKE '%$1%'"
}

devices() {
    db "SELECT count(*) FROM permissions.pairings WHERE removed_at IS NULL AND name = 'check-upgrade'"
}

remove_device() {
    db "UPDATE permissions.pairings SET removed_at = now(), token_sha256 = NULL WHERE name = 'check-upgrade'" >/dev/null
}

passkeys() {
    db "SELECT count(*) FROM permissions.passkeys WHERE removed_at IS NULL AND name = 'check-upgrade'"
}

owner_core() {
    LINA_HOME=$root LINA_STORE_OWNER_DSN=$(setting LINA_STORE_OWNER_DSN) "$root/lina-core" "$@"
}

# refused <restore command> <reason> <what>: it opens nothing, says why, and the server goes on as it was
refused() {
    programs >"$tmp/before"
    if bash -c "$1" >"$tmp/refused.out" 2>&1; then
        fail "$3: the restore opened a store that can bring back what was forgotten"
    fi
    grep -qF "$2" "$tmp/refused.out" || fail "$3: the restore does not say why it was refused"
    diff "$tmp/before" <(programs) || fail "$3: a refused restore changed the programs"
    [[ $(systemctl --user is-active lina-server) == active ]] || fail "$3: a refused restore did not start the server again"
    systemctl --user is-enabled --quiet lina-server || fail "$3: after a refused restore the server no longer starts with the machine"
    [[ $(asides) == 0 && ! -e $root/backups/.unfinished ]] || fail "$3: a refused restore left something behind"
    heard || fail "$3: a refused restore lost what was said"
}

asides() {
    db "SELECT count(*) FROM pg_database WHERE datname = 'lina_aside'"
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

# --- a first install cut short, then a newer release -----------------------------------------------------------

mkdir "$tmp/cut"
cat >"$tmp/cut/install" <<EOF
#!/usr/bin/env bash
kill -KILL \$PPID
exit 1
EOF
chmod 755 "$tmp/cut/install"
if PATH=$tmp/cut:$PATH install_from "$previous" >"$tmp/cut.out" 2>&1; then
    fail "the first install was not cut short"
fi
[[ -e $root/env && ! -e $root/repos/inbox.git ]] || fail "the first install was not cut between its tables and its service"
# Nothing has upgraded these programs yet, so every way back below must give exactly them.
programs >"$tmp/programs"
install_from "$candidate" >"$tmp/cut-upgrade.out" 2>&1 || fail "a first install that was cut short does not upgrade"
bash -c "$(printed "Restore it" "$tmp/cut-upgrade.out")" >"$tmp/restore.out" 2>&1 || fail "the way back of a first install that was cut short failed"
diff "$tmp/programs" <(programs) || fail "after a first install that was cut short, the programs are not exactly the previous release's"
rm -r "$root/backups"
expect "a first install that was cut short is finished, upgraded and brought back"

# --- the previous release, with data ---------------------------------------------------------------------------

install_from "$previous" >"$tmp/previous.out" 2>&1 || fail "the previous release does not install"
say "$said" "the previous release"
cat >"$tmp/rooms.jsonl" <<'EOF'
{"channel": "talk", "account": "t-check", "room": "r-one", "room_name": "One", "id": "one", "sender": "t-one", "sender_name": "One", "ts": "2026-11-12T19:04:00+09:00", "text": "The heron waits by the mill."}
{"channel": "talk", "account": "t-check", "room": "r-two", "room_name": "Two", "id": "two", "sender": "t-two", "sender_name": "Two", "ts": "2026-11-12T19:05:00+09:00", "text": "The kettle sings at noon."}
EOF
owner_core keep channels "$tmp/rooms.jsonl" >/dev/null
db "INSERT INTO permissions.pairings (pairing_id, name, token_sha256, paired_at) VALUES (gen_random_uuid(), 'check-upgrade', sha256('check'), now())" >/dev/null
[[ $(rooms heron) == 1 && $(rooms kettle) == 1 && $(devices) == 1 ]] || fail "the previous release does not hold the two chat rooms and the device"
old_version=$("$root/lina-core" --version)
old_migrations=$(migrations)
old "the previous release"
for folder in "$root"/engine/state/*/; do
    touch "$folder/check-upgrade"
done
engine_marks >"$tmp/marks"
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
[[ -z $(db "SELECT to_regclass('public.storage_results')") || $(db "SELECT count(*) FROM public.storage_results") == 0 ]] || fail "a failed upgrade backup stored a result"
diff "$tmp/programs" <(programs) || fail "a failed backup changed the programs"
[[ -z $(ls "$root/backups") ]] || fail "a failed backup left a folder behind"
expect "a failed backup stops the upgrade; programs, store and server are untouched"

# `storage backup` reports success in each of these, and its files are not whole.
mkdir "$tmp/damaged"
cat >"$tmp/damaged/docker" <<EOF
#!/usr/bin/env bash
if [[ " \$* " == *" pg_dump "* ]]; then
    case \$DAMAGE in
    empty) exit 0 ;;
    cut) $(command -v docker) "\$@" | head -c -5000; exit 0 ;;
    esac
fi
exec $(command -v docker) "\$@"
EOF
cat >"$tmp/damaged/git" <<EOF
#!/usr/bin/env bash
if [[ " \$* " == *" bundle create "* ]]; then
    [[ \$DAMAGE != no-bundle ]] || exit 0
    [[ \$DAMAGE != no-area || " \$* " != *"/work.bundle "* ]] || exit 0
    $(command -v git) "\$@" || exit 1
    [[ \$DAMAGE != cut-bundle ]] || for file in "\$@"; do [[ \$file != *.bundle ]] || truncate -s -40 "\$file"; done
    exit 0
fi
exec $(command -v git) "\$@"
EOF
chmod 755 "$tmp/damaged/docker" "$tmp/damaged/git"
damaged() {
    if DAMAGE=$1 PATH=$tmp/damaged:$PATH install_from "$candidate" >"$tmp/damaged-$1.out" 2>&1; then
        fail "the upgrade went on with a backup whose files are not whole: $1"
    fi
    grep -qF "backup: $2" "$tmp/damaged-$1.out" || fail "the upgrade does not say what is wrong with the backup: $1"
    old "after a backup whose files are not whole: $1"
    [[ -z $(ls "$root/backups") ]] || fail "a backup whose files are not whole left a folder behind: $1"
}
# A repository without commits has no bundle, and a new server's inbox is one.
inbox=$root/repos/inbox.git
tree=$(echo "$said" | git --git-dir "$inbox" hash-object -w --stdin | sed 's/.*/100644 blob &\tcheck-upgrade.txt/' | git --git-dir "$inbox" mktree)
commit=$(git --git-dir "$inbox" -c user.name=check -c user.email=check@example.invalid commit-tree -m "check_upgrade" "$tree")
git --git-dir "$inbox" update-ref refs/heads/main "$commit"
# The backup takes the repository of an area. One that belongs to none is left out, which must not stop an upgrade.
git clone --quiet --bare "$inbox" "$root/repos/work.git"
git clone --quiet --bare "$inbox" "$root/repos/yard.git"
db "INSERT INTO goals.area_repos (area) VALUES ('work')" >/dev/null
damaged empty "the copy of the database is missing or empty"
damaged cut "the copy of the database could not be read to its end"
damaged no-bundle "the copy of the repository inbox is missing or empty"
damaged no-area "the copy of the repository work is missing or empty"
damaged cut-bundle "the commits of the repository inbox could not be read back from its copy"
diff "$tmp/programs" <(programs) || fail "a backup whose files are not whole changed the programs"
expect "a backup that reports success but is empty, cut short or lacks a repository stops the upgrade and says so"

mkdir "$tmp/early"
cat >"$tmp/early/mkdir" <<EOF
#!/usr/bin/env bash
if [[ \$* == *"$root/backups/"* ]]; then
    kill -KILL \$PPID
    exit 1
fi
exec $(command -v mkdir) "\$@"
EOF
chmod 755 "$tmp/early/mkdir"
# A run killed on a server that its owner had stopped must not make the next one start it.
systemctl --user stop lina-server
if PATH=$tmp/early:$PATH install_from "$candidate" >"$tmp/early-stopped.out" 2>&1; then
    fail "the upgrade of the stopped server was not killed before its backup"
fi
[[ ! -e $root/backups/.was-running ]] || fail "a killed upgrade would start a server that its owner had stopped"
systemctl --user start lina-server
if PATH=$tmp/early:$PATH install_from "$candidate" >"$tmp/early.out" 2>&1; then
    fail "the upgrade was not killed before its backup"
fi
[[ $(systemctl --user is-active lina-server) != active ]] || fail "the kill did not leave the server stopped"
# This time the backup fails because the repositories are gone. A server in use is no first install cut short, so the
# command must not make new ones and go on.
mv "$root/repos" "$tmp/repos"
if install_from "$candidate" >"$tmp/failed-again.out" 2>&1; then
    fail "the upgrade after the killed one went on without the repositories"
fi
old "after a killed run and a failed backup"
systemctl --user stop lina-server
# The server may have been stopped before it made new ones.
rm -rf "$root/repos"
mv "$tmp/repos" "$root/repos"
systemctl --user start lina-server
# A killed run again, and then the documented command, which first asks GitHub, with no network.
if PATH=$tmp/early:$PATH install_from "$candidate" >"$tmp/early.out" 2>&1; then
    fail "the second upgrade was not killed before its backup"
fi
mkdir "$tmp/offline"
cat >"$tmp/offline/curl" <<EOF
#!/usr/bin/env bash
if [[ "\$*" == *api.github.com* ]]; then
    echo "curl: (6) Could not resolve host: api.github.com" >&2
    exit 6
fi
exec $(command -v curl) "\$@"
EOF
chmod 755 "$tmp/offline/curl"
if PATH=$tmp/offline:$PATH bash -s <"$tmp/install.sh" >"$tmp/offline.out" 2>&1; then
    fail "the upgrade went on without the network"
fi
grep -q "Could not resolve host" "$tmp/offline.out" || fail "the run did not stop at the network"
old "after a killed run and a run without the network"
expect "a failed backup or no network after a killed run starts the server that the killed run had stopped"

# --- the upgrade -----------------------------------------------------------------------------------------------

# This upgrade's own dump starts the command a second time. File 9 is the lock, which a run from another terminal lacks.
mkdir "$tmp/twice"
cat >"$tmp/twice/docker" <<EOF
#!/usr/bin/env bash
if [[ " \$* " == *" pg_dump "* && ! -e $tmp/second.out ]]; then
    PATH=$PATH bash -s -- --from $candidate <$tmp/install.sh >$tmp/second.out 2>&1 9>&-
    echo "exit \$?" >>$tmp/second.out
fi
exec $(command -v docker) "\$@"
EOF
chmod 755 "$tmp/twice/docker"
PATH=$tmp/twice:$PATH install_from "$candidate" >"$tmp/upgrade.out" 2>&1 || fail "the upgrade failed"
[[ $(cat "$tmp/second.out") == *"another install, upgrade or restore"*"exit 1" ]] || fail "a second run during the upgrade was not refused"
grep -qF "backup: $root/repos/yard.git is not in the backup" "$tmp/upgrade.out" || fail "the upgrade does not name the repository that its backup leaves out"
[[ -s $(printed Backup "$tmp/upgrade.out")/work.bundle ]] || fail "the backup lacks the repository of an area"
new_version=$("$root/lina-core" --version)
[[ -z $(db "SELECT to_regclass('public.storage_results')") || $(db "SELECT count(*) FROM public.storage_results") == 0 ]] || fail "an upgrade backup stored a result"
[[ $new_version != "$old_version" ]] || fail "the upgrade left $old_version"
backup=$(printed Backup "$tmp/upgrade.out")
restore=$(printed "Restore it" "$tmp/upgrade.out")
[[ ${backup##*/} =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ && -s $backup/db.dump && $restore == "bash "* ]] || fail "the output names no dated backup or no restore command: '$backup', '$restore'"
heard || fail "the upgraded server lost what was said"
say "Where is the spare key?" "the upgraded server"
expect "$new_version answers, and the output names the backup $backup"

# --- the way back ----------------------------------------------------------------------------------------------

person set --name After
[[ $(person show) == *After* ]] || fail "the write to the upgraded store is not there"
go_back "$restore" "after the restore"
say "Where is the spare key?" "the server after the restore"
expect "the printed command brings $old_version back with its data"

# --- an upgrade killed while it replaces the programs ----------------------------------------------------------

mkdir "$tmp/kill"
cat >"$tmp/kill/mv" <<EOF
#!/usr/bin/env bash
if [[ \$1 == */lina-node ]]; then
    $restore >$tmp/second-restore.out 2>&1 9>&-
    echo "exit \$?" >>$tmp/second-restore.out
    kill -KILL \$PPID
    exit 1
fi
exec $(command -v mv) "\$@"
EOF
chmod 755 "$tmp/kill/mv"
if PATH=$tmp/kill:$PATH install_from "$candidate" >"$tmp/killed.out" 2>&1; then
    fail "the upgrade was not killed"
fi
[[ $(cat "$tmp/second-restore.out") == *"nothing was changed"*"exit 1" ]] || fail "a restore during the upgrade was not refused"
[[ $("$root/lina-core" --version) == "$old_version" && -e $root/lina-agent-runtime ]] || fail "the kill did not leave parts of both releases"
install_from "$candidate" >"$tmp/recovered.out" 2>&1 || fail "the run after the killed one failed"
[[ $("$root/lina-core" --version) == "$new_version" ]] || fail "the run after the killed one did not install $new_version"
heard || fail "the run after the killed one lost what was said"
killed_restore=$(printed "Restore it" "$tmp/killed.out")
recovered_restore=$(printed "Restore it" "$tmp/recovered.out")
[[ $killed_restore == "bash "* && $recovered_restore == "bash "* && $killed_restore != "$recovered_restore" ]] || fail "the two runs did not print a restore command each: '$killed_restore', '$recovered_restore'"
person set --name After
go_back "$recovered_restore" "after the restore the second run printed"
person set --name After
go_back "$killed_restore" "after the restore the killed run printed"
expect "both restore commands around a killed upgrade give back the whole $old_version with its data"

# --- an upgrade killed around its migrations --------------------------------------------------------------------

mkdir "$tmp/unmigrated"
cat >"$tmp/unmigrated/mv" <<EOF
#!/usr/bin/env bash
$(command -v mv) "\$@" || exit 1
if [[ \$2 == "$root/backups/.unfinished" && \$(cat "\$2") == set-up* ]]; then
    kill -KILL \$PPID
fi
EOF
chmod 755 "$tmp/unmigrated/mv"
if PATH=$tmp/unmigrated:$PATH install_from "$candidate" >"$tmp/unmigrated.out" 2>&1; then
    fail "the upgrade was not killed before its migrations"
fi
if PATH=$tmp/offline:$PATH bash -s <"$tmp/install.sh" >"$tmp/unmigrated-offline.out" 2>&1; then
    fail "the run after it went on without the network"
fi
# A run that starts the server again removes this file.
[[ $(migrations) == "$old_migrations" && -e $root/backups/.was-running ]] || fail "a run without the network started the new release on a store without its migrations"

mkdir "$tmp/unstarted"
cat >"$tmp/unstarted/systemctl" <<EOF
#!/usr/bin/env bash
if [[ \$* == "--user start lina-server" ]]; then
    kill -KILL \$PPID
    exit 1
fi
exec $(command -v systemctl) "\$@"
EOF
chmod 755 "$tmp/unstarted/systemctl"
if PATH=$tmp/unstarted:$PATH install_from "$candidate" >"$tmp/unstarted.out" 2>&1; then
    fail "the upgrade was not killed before it started the server"
fi
[[ $(migrations) != "$old_migrations" && $(systemctl --user is-active lina-server) != active ]] || fail "that kill did not leave a migrated store and a stopped server"
if PATH=$tmp/offline:$PATH bash -s <"$tmp/install.sh" >"$tmp/unstarted-offline.out" 2>&1; then
    fail "the run after that went on without the network"
fi
[[ $(systemctl --user is-active lina-server) == active ]] || fail "a run without the network did not start the migrated server that a killed run had stopped"
heard || fail "the migrated server that was started again lost what was said"

mkdir "$tmp/unfinished"
cat >"$tmp/unfinished/rm" <<EOF
#!/usr/bin/env bash
if [[ \$* == "$root/backups/.unfinished" ]]; then
    kill -KILL \$PPID
    exit 1
fi
exec $(command -v rm) "\$@"
EOF
chmod 755 "$tmp/unfinished/rm"
if PATH=$tmp/unfinished:$PATH install_from "$candidate" >"$tmp/unfinished.out" 2>&1; then
    fail "the upgrade was not killed right before its end"
fi
heard || fail "the upgrade killed right before its end does not answer"
# The same programs under a later version are a later release.
mkdir "$tmp/later"
archive=("$candidate"/lina-server-*.tar.gz)
cp "${archive[0]}" "$tmp/later/lina-server-99.0.0-linux-${archive[0]##*-linux-}"
(cd "$tmp/later" && sha256sum -- *.tar.gz >SHA256SUMS)
if PATH=$tmp/early:$PATH install_from "$tmp/later" >"$tmp/later-early.out" 2>&1; then
    fail "the later release's upgrade was not killed before its backup"
fi
[[ $(systemctl --user is-active lina-server) != active ]] || fail "that kill did not leave the server stopped"
if PATH=$tmp/bin:$PATH install_from "$tmp/later" >"$tmp/later-failed.out" 2>&1; then
    fail "the later release's upgrade went on without a backup"
fi
[[ $(systemctl --user is-active lina-server) == active ]] || fail "a failed backup after a killed run left a server whose upgrade had not finished stopped"
heard || fail "the server that was started again lost what was said"
install_from "$candidate" >"$tmp/unfinished-end.out" 2>&1 || fail "the run after the killed ones failed"
person set --name After
go_back "$(printed "Restore it" "$tmp/unfinished-end.out")" "after the upgrade that was killed around its migrations"
expect "the server is started again after a killed run only when its programs fit the store"

# --- a migration that fails -------------------------------------------------------------------------------------

# A store that has applied a later migration refuses the candidate's.
db "INSERT INTO public.schema_migrations (version, name) VALUES ('9999', 'check_upgrade')" >/dev/null
if install_from "$candidate" >"$tmp/migrate.out" 2>&1; then
    fail "the upgrade went on after a failed migration"
fi
grep -q "lina-core migrate failed" "$tmp/migrate.out" || fail "the upgrade did not stop at the migration"
way_back=$(printed Backup "$tmp/migrate.out")$'\n'$(printed "Restore it" "$tmp/migrate.out")
[[ -s $(printed Backup "$tmp/migrate.out")/db.dump ]] || fail "the failed run named no backup: $way_back"
again() {
    [[ $(printed Backup "$1")$'\n'$(printed "Restore it" "$1") == "$way_back" ]] || fail "$2 does not print the way back again"
}
if install_from "$candidate" >"$tmp/migrate-again.out" 2>&1; then
    fail "the second run went on after a failed migration"
fi
again "$tmp/migrate-again.out" "a second failing run"

# The backup of the last release that worked is 31 days old.
worked=$(dirname "$(printed Backup "$tmp/migrate.out")")
age "$worked"
# Approved, and not saved yet at the next backups: the first start after going back would save it.
db "CREATE TABLE permissions.mcp_installs (pending boolean); INSERT INTO permissions.mcp_installs VALUES (true)" >/dev/null
if install_from "$tmp/later" >"$tmp/later.out" 2>&1; then
    fail "the later release's upgrade went on after a failed migration"
fi
[[ -s $worked/restore.sh && -s $(printed Backup "$tmp/migrate.out")/db.dump ]] || fail "a later upgrade that did not finish removed the backup of the last release that worked"
again "$tmp/later.out" "a later release's failing upgrade"
grep -q "^Backups of upgrades more than 30 days ago are removed as soon as this upgrade has finished" "$tmp/later.out" || fail "the output does not say how long the old backup is kept"
if PATH=$tmp/kill:$PATH install_from "$tmp/later" >"$tmp/later-killed.out" 2>&1; then
    fail "the later release's upgrade was not killed"
fi
if install_from "$tmp/later" >"$tmp/later-again.out" 2>&1; then
    fail "the run after the killed later one went on after a failed migration"
fi
again "$tmp/later-again.out" "a run after a later release's upgrade that was killed"
newer=$(sed -n 's/^That is the last release .*: bash //p' "$tmp/later-again.out" | tail -n 1)
# Without the last release that worked there is no other way back to remember.
mv "$worked" "$tmp/worked"
bash "$newer" >"$tmp/restore.out" 2>&1 || fail "going back to the release that never finished failed without the older backup"
[[ ! -e $root/backups/.unfinished ]] || fail "going back names a backup that is gone as the way back"
[[ $(db "SELECT count(*) FROM permissions.mcp_installs WHERE pending") == 0 ]] || fail "going back left a connection open that was approved before the backup"
mv "$tmp/worked" "$worked"
age "$worked"
bash "$newer" >"$tmp/restore.out" 2>&1 || fail "the restore command of the release that never finished failed: '$newer'"
if install_from "$tmp/later" >"$tmp/later-restored.out" 2>&1; then
    fail "the run after that restore went on after a failed migration"
fi
again "$tmp/later-restored.out" "an upgrade after going back to a release that never finished"
db "DROP TABLE permissions.mcp_installs; DELETE FROM public.schema_migrations WHERE version = '9999'" >/dev/null
install_from "$candidate" >"$tmp/finished.out" 2>&1 || fail "the run after the failed migration was fixed failed"
again "$tmp/finished.out" "the run that finishes"
heard || fail "the finished upgrade lost what was said"
bash -c "$(printed "Restore it" "$tmp/finished.out")" >"$tmp/restore.out" 2>&1 || fail "the restore command of the run that finishes failed"
diff "$tmp/programs" <(programs) || fail "the run that finishes names a way back that is not the last release that worked"
heard || fail "the last release that worked does not answer with its data"
# This backup was taken with the later migration in the store.
db "DELETE FROM public.schema_migrations WHERE version = '9999'" >/dev/null
old "after the restore the finished run printed"
# The backup of the next upgrade holds a tool server and a reader, which are taken away after it.
db "UPDATE world.agents SET mcp_servers = '{check-upgrade}' WHERE agent_id = 'lina'" >/dev/null
settings '{"channels": {"check-upgrade": true}, "channel_readers": {"check-upgrade": {"item": "check-upgrade"}}}'
install_from "$candidate" >"$tmp/once-more.out" 2>&1 || fail "the upgrade after that restore failed"
[[ ! -e $worked ]] || fail "an upgrade that finished kept a backup of more than 30 days ago"
[[ ! -e $root/backups/.was-running ]] || fail "an upgrade that finished would start a server that is stopped later"
grep -q "^Backups of upgrades more than 30 days ago are removed as soon as this upgrade has finished" "$tmp/once-more.out" || fail "an upgrade that removes an older backup does not say so before"
# The person stops the server, and a run is killed right before it would start it.
systemctl --user stop lina-server
if PATH=$tmp/unstarted:$PATH install_from "$candidate" >"$tmp/stopped.out" 2>&1; then
    fail "the run on the stopped server was not killed"
fi
[[ ! -e $root/backups/.was-running ]] || fail "a killed run would start a server that its owner had stopped"
age "$(dirname "$(printed Backup "$tmp/killed.out")")"
install_from "$candidate" >"$tmp/last.out" 2>&1 || fail "a run on the upgraded server failed"
[[ -z $(printed Backup "$tmp/last.out") ]] || fail "a run after the upgrade finished still prints its way back"
[[ -s $backup/db.dump && $(find "$root/backups" -name db.dump | wc -l) == 8 ]] || fail "the backups left are not those of the last 30 days"
expect "runs after a failed migration print its backup and restore command until the upgrade finishes"

# --- what was forgotten after an upgrade ------------------------------------------------------------------------

old_restore=$(printed "Restore it" "$tmp/once-more.out")
# A previous release that keeps the list goes back without what was withdrawn, as the next part shows for the candidate.
if [[ $("$(dirname "${old_restore#bash }")/release/lina-core" 2>&1 || true) != *"lina-core storage reapply "* ]]; then
    remove_device
    refused "$old_restore" "cannot repeat that (found: device)" "after a device was removed"
    [[ $(devices) == 0 ]] || fail "a refused restore brought the device back"
    db "UPDATE permissions.pairings SET removed_at = NULL, token_sha256 = sha256('check') WHERE name = 'check-upgrade'" >/dev/null
    db "INSERT INTO memory.forgotten (kind, target_key, agent_id, person_ref, order_message_id) SELECT 'msg', uid, 'lina', 'person:owner', message_id FROM talk.messages ORDER BY message_id LIMIT 1" >/dev/null
    [[ $(db "SELECT count(*) FROM memory.forgotten") == 1 ]] || fail "no message is recorded as forgotten"
    refused "$old_restore" "cannot repeat that (found: forgotten)" "after a message was forgotten"
    db "DELETE FROM memory.forgotten" >/dev/null
    db "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'check-upgrade')" >/dev/null
    refused "$old_restore" "cannot repeat that (found: exclusion)" "after a detail was excluded"
    db "DELETE FROM memory.exclusions" >/dev/null
    owner_core keep channels leave-out talk t-check r-one >/dev/null
    [[ $(rooms heron) == 0 ]] || fail "the room is still there after it was left out"
    refused "$old_restore" "cannot repeat that (found: room)" "after a room was left out"
    [[ $(rooms heron) == 0 ]] || fail "a refused restore brought the room back"
    # The previous release would read a room it does not know, so its store must not open without the choice either.
    db "UPDATE channels.rooms SET left_out = false WHERE key = 'r-one'" >/dev/null
    sed -n 1p "$tmp/rooms.jsonl" | sed 's/r-one/r-new/' >"$tmp/new-room.jsonl"
    owner_core keep channels "$tmp/new-room.jsonl" >/dev/null
    owner_core keep channels leave-out talk t-check r-new >/dev/null
    refused "$old_restore" "cannot repeat that (found: room)" "after a room it never had was left out"
    db "UPDATE channels.rooms SET left_out = false WHERE key = 'r-new'" >/dev/null
    db "UPDATE world.agents SET mcp_servers = '{}' WHERE agent_id = 'lina'" >/dev/null
    refused "$old_restore" "cannot repeat that (found: agent tool server)" "after a tool server was taken off an agent"
    db "UPDATE world.agents SET mcp_servers = '{check-upgrade}' WHERE agent_id = 'lina'" >/dev/null
    settings '{"channels": {"check-upgrade": false}}'
    refused "$old_restore" "cannot repeat that (found: reading)" "after a messenger was switched off"
    settings '{"channels": {"check-upgrade": true}, "intake": {"accept_mode": {"agent": "observe"}}}'
    refused "$old_restore" "cannot repeat that (found: accept mode)" "after agents could no longer start work by themselves"
    settings '{"intake": {}}'
    settings '{"spending": {"day": 1, "month": 600000000, "margin_percent": 50}}'
    refused "$old_restore" "cannot repeat that (found: spending limit)" "after a spending limit was lowered"
    owner_core keep channels leave-out talk t-check r-one >/dev/null
    expect "a way back to $old_version, which cannot repeat what was withdrawn since, is refused"
else
    owner_core keep channels leave-out talk t-check r-one >/dev/null
fi

db "INSERT INTO permissions.passkeys (credential_id, public_key, name, registered_by) VALUES ('\\x01', decode(repeat('00', 65), 'hex'), 'check-upgrade', '{}')" >/dev/null
[[ $(passkeys) == 1 ]] || fail "the store does not hold the passkey"
install_from "$tmp/later" >"$tmp/list.out" 2>&1 || fail "the upgrade from a release that keeps the list failed"
list_restore=$(printed "Restore it" "$tmp/list.out")
list=$(dirname "$(printed Backup "$tmp/list.out")")/withdrawals.json
person set --name After
owner_core keep channels leave-out talk t-check r-two >/dev/null
db "INSERT INTO memory.exclusions (holder, scope) VALUES ('owner', 'check-upgrade')" >/dev/null
remove_device
db "UPDATE permissions.passkeys SET removed_at = now() WHERE name = 'check-upgrade'" >/dev/null
# Without a Brain repository a removal from it stays open, which must neither stop the way back nor be lost.
db "INSERT INTO memory.pending_repo_purges (kind, agent_id) VALUES ('sync', 'lina')" >/dev/null
[[ $(rooms kettle) == 0 && -s $list ]] || fail "the second room is still there, or no list lies beside the backup"
cp "$list" "$tmp/list.json"
installation=$(db "SELECT installation_id FROM public.installation")
sed -i "s/$installation/00000000-0000-4000-8000-000000000000/" "$list"
refused "$list_restore" "another installation" "with the list of another installation"
cp "$tmp/list.json" "$list"
mkdir "$tmp/unrestored"
cat >"$tmp/unrestored/docker" <<EOF
#!/usr/bin/env bash
if [[ " \$* " == *" pg_restore "*" --create "* ]]; then
    [[ \$RESTORE != failed ]] || exit 1
    $(command -v docker) "\$@"
    kill -KILL \$PPID
    exit 1
fi
exec $(command -v docker) "\$@"
EOF
chmod 755 "$tmp/unrestored/docker"
RESTORE=failed PATH=$tmp/unrestored:$PATH refused "$list_restore" "could not be put back" "with a store that cannot be put back"
if RESTORE=cut PATH=$tmp/unrestored:$PATH bash -c "$list_restore" >"$tmp/restore.out" 2>&1; then
    fail "the restore was not cut short"
fi
[[ $(rooms kettle) == 1 && $(devices) == 1 && $(passkeys) == 1 ]] || fail "the restore was not cut short before it applied the list"
if systemctl --user start lina-server 2>"$tmp/start.out"; then
    fail "the server starts on a store that holds what was forgotten"
fi
if bash -c "$old_restore" >"$tmp/refused.out" 2>&1; then
    fail "a restore went on although one with another backup had not finished"
fi
grep -qF "$list_restore" "$tmp/refused.out" || fail "that restore does not name the one to finish first"
bash -c "$list_restore" >"$tmp/restore.out" 2>&1 || fail "the way back to a release that applies the list failed"
[[ $(person show) == *Before* && $(rooms kettle) == 0 && $(rooms heron) == 0 && $(devices) == 0 && $(passkeys) == 0 ]] || fail "the restored store is not the one of the backup without what was withdrawn since: $(person show), $(rooms kettle), $(rooms heron), $(devices), $(passkeys)"
[[ $(db "SELECT count(*) FROM memory.exclusions WHERE scope = 'check-upgrade' AND released_at IS NULL") == 1 ]] || fail "the restored store does not know what was excluded since"
grep -q "^Settings are those of that backup" "$tmp/restore.out" || fail "the restore does not name the settings to look at again"
heard || fail "the restored store lost what was said"
[[ $("$root/lina-core" --version) == "$new_version" && $(systemctl --user is-active lina-server) == active && $(asides) == 0 ]] || fail "the way back did not end with the server of $new_version"
systemctl --user is-enabled --quiet lina-server || fail "after a restore the server no longer starts with the machine"
[[ $(db "SELECT count(*) FROM memory.pending_repo_purges") == 1 ]] || fail "the restored store does not know what the Brain still has to remove"
expect "a way back to a release that applies the list keeps what was withdrawn out"
echo "check_upgrade: passed from $old_version to $new_version"
