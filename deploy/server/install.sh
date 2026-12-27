#!/usr/bin/env bash
# Installs a LINA server on this Linux machine from one release archive and ends with a first answered message.
# A second run on an installed server changes nothing and says so. A run from a newer release upgrades the server, with
# a backup of its store right before.
#
#   curl -fsSL <url of this script> | bash -s -- [options]
#
# Two ways in, one script. Run alone (piped, or a copy with no lina-core beside it), it fetches the archive, checks
# it and unpacks it into ~/lina-server, then runs the copy there with the inputs it was given. Run from ~/lina-server, it
# sets the server up: a list of steps, each of which probes the real state and acts only when it is not there yet.
set -euo pipefail

usage() {
    cat <<'EOF'
usage: install.sh [--from <folder>] [--gateway <url>] [--model <provider>/<id>] [--name <your name>]

Installs a LINA server into ~/lina-server and sends a first message. On a server of an older release it takes a
backup into ~/lina-server/backups, then upgrades; if the backup fails, nothing is upgraded.

  --from <folder>   use the lina-server archive and SHA256SUMS in this folder instead of the newest release
  --gateway <url>   the Magpie gateway's /v1 address
  --model <name>    the model LINA uses, as <provider>/<id>
  --name <name>     your name

The gateway key comes from the environment variable MAGPIE_API_KEY, or a hidden prompt on the terminal.
Anything not given is asked on the terminal. A run on an installed server needs no input.
EOF
}

repo=lina-system/lina
root=$HOME/lina-server
user=$(id -un)
unit_dir=$HOME/.config/systemd/user
store_volume=lina-server-pgdata

die() {
    echo "install: $*" >&2
    exit 1
}

from='' gateway='' model='' name=''
MAGPIE_API_KEY=${MAGPIE_API_KEY:-}
while (($#)); do
    case $1 in
    -h | --help)
        usage
        exit 0
        ;;
    --from | --gateway | --model | --name)
        (($# > 1)) || die "$1 needs a value"
        printf -v "${1#--}" '%s' "$2"
        shift 2
        ;;
    *)
        usage >&2
        exit 2
        ;;
    esac
done

# Present from the moment an upgrade stops a running server until a release starts it again, so that the run after a
# killed one knows that it was not the person who stopped it. Holds the version of the release that was running.
was_running=$root/backups/.was-running

work='' stage='' stopped=0 halted=0 setting_up=0
cleanup() {
    local status=$?
    # An upgrade that ends before the new release is in place gives the old one back as it was: running.
    if ((stopped)) && systemctl --user start lina-server; then
        rm -f "$was_running"
    fi
    [[ -z $stage ]] || rm -rf "$stage"
    [[ -z $work ]] || rm -rf "$work"
    if ((status && setting_up)) && [[ $step == set-up ]]; then
        echo "install: the upgrade stopped after the backup. Run this command again to go on, or go back:" >&2
        way_back >&2
    fi
}
trap cleanup EXIT

# The release in place was running and fits the store, so a run after a killed one can start it.
note_running() {
    mkdir -p "$root/backups"
    core --version | awk '{print $2}' >"$was_running"
}

# Also a server that is starting, or that systemd starts again and again.
running() {
    local state
    state=$(systemctl --user is-active lina-server || true)
    [[ $state != inactive && $state != failed ]]
}

# --- stops that hold before any work -------------------------------------------------------------------------

arch=
preflight() {
    [[ $(uname -s) == Linux ]] || die "this installs on Linux only"
    case $(uname -m) in
    x86_64) arch=x86_64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) die "this installs on x86_64 and arm64 only, not $(uname -m)" ;;
    esac

    local missing=() list
    docker info >/dev/null 2>&1 || missing+=("docker (installed, running, and usable by $user)")
    docker compose version >/dev/null 2>&1 || missing+=("docker compose")
    command -v git >/dev/null || missing+=(git)
    command -v curl >/dev/null || missing+=(curl)
    systemctl --user show-environment >/dev/null 2>&1 || missing+=("a systemd user session")
    if ((${#missing[@]})); then
        printf -v list '%s, ' "${missing[@]}"
        die "missing: ${list%, }"
    fi

    # An unpack of this command's archive ends with an install.sh beside lina-core; the manual steps' archives have none.
    if [[ ! -e $root/env ]]; then
        if [[ -e $root/lina-core && ! -e $root/install.sh ]]; then
            die "$root holds an install this command did not make: nothing was changed"
        fi
        if docker volume inspect "$store_volume" >/dev/null 2>&1; then
            die "the store volume $store_volume exists but $root/env does not: it is an install this command did not make, nothing was changed"
        fi
    fi
}

# One run at a time, restore.sh included: a second one could back up or put back parts of two releases. The kernel drops
# the lock when the run ends, however it ends; the install.sh or restore.sh that a run starts inherits it.
lock=$HOME/.lina-server.lock
take_lock() {
    [[ /proc/self/fd/9 -ef $lock ]] || exec 9>"$lock"
    flock -n 9 || die "another install, upgrade or restore of $root is running: this run changed nothing"
}

# --- inputs ------------------------------------------------------------------------------------------------------

have_terminal() {
    { : </dev/tty; } 2>/dev/null
}

# inputs NAME...: the variables named must be filled; ask for the empty ones, or stop naming all of them at once
inputs() {
    local var label prompt reply missing=() list
    for var in "$@"; do
        [[ -n ${!var} ]] && continue
        case $var in
        gateway) label="--gateway <url>" ;;
        model) label="--model <provider>/<id>" ;;
        name) label="--name <your name>" ;;
        MAGPIE_API_KEY) label="MAGPIE_API_KEY (an environment variable)" ;;
        esac
        missing+=("$label")
    done
    ((${#missing[@]})) || return 0
    if ! have_terminal; then
        printf -v list '%s, ' "${missing[@]}"
        die "no terminal to ask on. Missing: ${list%, }. Give them and run again"
    fi
    for var in "$@"; do
        [[ -n ${!var} ]] && continue
        case $var in
        gateway) prompt="Magpie gateway address (its /v1 URL): " ;;
        model) prompt="Model (<provider>/<id>): " ;;
        name) prompt="Your name: " ;;
        MAGPIE_API_KEY) prompt="Magpie gateway key (hidden): " ;;
        esac
        printf '%s' "$prompt" >/dev/tty
        if [[ $var == MAGPIE_API_KEY ]]; then
            read -rs reply </dev/tty
            echo >/dev/tty
        else
            read -r reply </dev/tty
        fi
        printf -v "$var" '%s' "$reply"
        [[ -n ${!var} ]] || die "$var is empty"
    done
}

# env lines are read raw by systemd, docker compose and this script, so a value may not hold anything one of them
# reads differently
plain() {
    [[ $2 =~ ^[A-Za-z0-9._~:/@%+=,-]+$ ]] || die "$1 may hold only letters, digits and . _ ~ : / @ % + = , - (it is stored as a raw line in $root/env)"
}

# The first run needs all four before it changes anything; a run on an installed server needs none.
first_run_inputs() {
    inputs gateway MAGPIE_API_KEY model name
    plain "the gateway address" "$gateway"
    plain "the gateway key" "$MAGPIE_API_KEY"
    plain "the folder $root" "$root"
}

secret() {
    od -An -tx1 -N24 /dev/urandom | tr -d ' \n'
}

# --- upgrade: back up, then put the new release in the old one's place --------------------------------------------

# Semantic Versioning order. sort -V reads ~ as lower than nothing, so 0.1.0-alpha.2 comes before 0.1.0.
in_order() {
    printf '%s\n' "$@" | tr - '~' | sort -V -C
}

# What an upgrade or a way back has begun and not finished, as "<step> <folder of the backup> <folder of the last release
# that worked>". The two differ when a release goes in over one whose set-up never finished:
#   swap      the programs are being replaced, so $root may hold parts of two releases
#   set-up    the new release is whole in $root, and its set-up has not finished
#   restore   restore.sh is putting the store and the programs back
unfinished=$root/backups/.unfinished
step='' folder='' worked='' backup='' restore=''
read_unfinished() {
    [[ -e $unfinished ]] || return 0
    read -r step folder worked <"$unfinished"
    name_backup
    [[ $step != restore ]] || die "going back to an earlier release did not finish. Run it again: bash $restore"
}

mark() {
    step=$1
    echo "$step $folder $worked" >"$unfinished.new"
    mv "$unfinished.new" "$unfinished"
}

name_backup() {
    backup=$(echo "$folder"/????-??-??)
    restore=$folder/restore.sh
}

# The backups of upgrades more than 30 days ago. A way back writes into their folders, so the age is that of the names file,
# which only the backup wrote. One that was cut short before it has the folder's.
old_backups() {
    find "$root/backups" -mindepth 1 -maxdepth 2 -mtime +30 \( -path "$root/backups/*-from-*/names" -o \
        -path "$root/backups/*-from-*" ! -path "$root/backups/*/*" \) | sed 's#/names$##' | sort -u
}

way_back() {
    echo "Backup:        $(echo "$worked"/????-??-??)"
    echo "Restore it:    bash $worked/restore.sh"
    if [[ $folder != "$worked" ]]; then
        echo "That is the last release whose set-up finished. The one after it, with what was written since: bash $restore"
    fi
    if [[ -n $(old_backups) ]]; then
        echo "Backups of upgrades more than 30 days ago are removed as soon as this upgrade has finished."
    fi
}

copy_release() {
    local name
    printf '%s\n' "${names[@]}" >"$folder/names" || return 1
    mkdir "$folder/release" || return 1
    for name in "${names[@]}"; do
        [[ ! -e $root/$name ]] || cp -a "$root/$name" "$folder/release/" || return 1
    done
}

# The files themselves, whatever `storage backup` reported: a dump that reads to its end and holds a store, and for each
# repository it takes that has commits a bundle that gives the same ones. Those are inbox, brain and the areas the store
# names. The server is stopped, so nothing moves meanwhile.
check_backup() {
    local container=$1 day repo name areas refs held
    day=$(echo "$folder"/????-??-??)
    if [[ ! -s $day/db.dump ]]; then
        echo "backup: the copy of the database is missing or empty" >&2
        return 1
    fi
    if ! docker exec -i "$container" pg_restore -f /dev/null <"$day/db.dump"; then
        echo "backup: the copy of the database could not be read to its end" >&2
        return 1
    fi
    if ! docker exec -i "$container" pg_restore --list <"$day/db.dump" | grep "TABLE DATA public schema_migrations " >/dev/null; then
        echo "backup: no LINA store was found in the copy of the database" >&2
        return 1
    fi
    if ! areas=$(docker exec "$container" psql -U lina -d lina -Atc "SELECT area FROM goals.area_repos UNION SELECT area FROM goals.goals WHERE area IS NOT NULL"); then
        echo "backup: the store does not say which repositories the backup must hold" >&2
        return 1
    fi
    areas=$(printf '%s\n' inbox brain "$areas" | sed '/^$/d' | sort -u) || return 1
    mapfile -t held <<<"$areas" || return 1
    for name in "${held[@]}"; do
        repo=$root/repos/$name.git
        [[ -d $repo ]] || continue
        refs=$(git --git-dir "$repo" for-each-ref) || return 1
        [[ -n $refs ]] || continue
        if [[ ! -s $day/$name.bundle ]]; then
            echo "backup: the copy of the repository $name is missing or empty" >&2
            return 1
        fi
        if ! git clone --quiet --mirror "$day/$name.bundle" "$folder/check" || [[ $(git --git-dir "$folder/check" for-each-ref) != "$refs" ]]; then
            echo "backup: the commits of the repository $name could not be read back from its copy" >&2
            return 1
        fi
        rm -rf "$folder/check" || return 1
    done
    for repo in "$root"/repos/*.git; do
        name=$(basename "$repo" .git)
        [[ ! -d $repo ]] || grep -Fxq -e "$name" <<<"$(printf '%s\n' "${held[@]}")" ||
            echo "backup: $repo is not in the backup, because no area of the store has that name. The upgrade leaves it as it is"
    done
}

# Migrations only go forward, so this backup is the way back. The installed release's own lina-core takes it, because
# it knows the tables this store has. Each upgrade has its own folder: `storage backup` replaces a folder of the same
# day, which would lose the first of two upgrades' backups.
back_up() {
    local installed=$1 container=$2 engine_state=$root/engine/state
    folder=$root/backups/$(date -u +%Y-%m-%dT%H%M%SZ)-from-$installed
    mkdir -p "$root/backups"
    mkdir -m 700 "$folder"
    # Do not store the upgrade backup's result under `main` (which is for manual backups); an older release ignores the variable.
    if ! (load_env && LINA_BACKUP_BY_CORE=1 core storage backup "$folder" --forge "file://$root/repos/{repo}.git" --store-container "$container" && check_backup "$container" && copy_release); then
        rm -rf "$folder"
        die "the backup failed, so nothing was upgraded: lina-server $installed and its store are as they were"
    fi
    name_backup
    [[ $step == set-up ]] || worked=$folder
    {
        echo "#!/usr/bin/env bash"
        echo "# Goes back to lina-server $installed: its store as it was in this backup, its programs, its engine's folder and its service."
        printf '%s=%q\n' root "$root" folder "$folder" worked "$worked" backup "$backup" container "$container" installed "$installed" \
            engine_state "$engine_state" lock "$lock" unfinished "$unfinished" was_running "$was_running" unit "$unit_dir/lina-server.service"
        declare -f load_env
        cat <<'EOF'
# What was written to the store after the backup is lost, but what was forgotten, excluded, left out or revoked since never comes
# back. If this cannot be made sure, the store in place stays and nothing has changed. With the argument "programs" this puts
# back the programs alone, as install.sh does after an upgrade that was cut short while it replaced them.
set -euo pipefail
[[ /proc/self/fd/9 -ef $lock ]] || exec 9>"$lock"
flock -n 9 || { echo "restore: an install, upgrade or restore of $root is running: nothing was changed" >&2; exit 1; }
programs() {
    local name
    # The names of every release since are in the backups: a program that only a newer one has must go.
    for name in $(sort -u "$root"/backups/*/names); do
        rm -rf "${root:?}/$name"
        [[ ! -e $folder/release/$name ]] || cp -a "$folder/release/$name" "$root/"
    done
}
if [[ ${1:-} == programs ]]; then
    programs
    exit
fi

sql() {
    docker exec "$container" psql -U lina -d "$1" -v ON_ERROR_STOP=1 -qAtc "$2"
}
rename() {
    sql postgres "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '$1'" >/dev/null
    sql postgres "ALTER DATABASE $1 RENAME TO $2"
}
drop() {
    docker exec "$container" dropdb -U lina --if-exists --force "$1"
}
# Whether this lina-core keeps the list of what was withdrawn and can apply it to a store that was put back.
lists() {
    [[ $("$1" 2>&1 || true) == *"lina-core storage reapply "* ]]
}
# Whether that release can do so with the store $2. One whose migrations never ran has no such list.
can_apply() {
    lists "$1" && [[ -n $(sql "$2" "SELECT to_regclass('public.installation')") ]]
}
# What was forgotten or excluded, and the chat rooms left out. An older store reads a room it does not know, so one left out since counts also when that store never had it.
forgotten() {
    local rooms=channels.rooms accounts=channels.accounts excluded
    if [[ -z $(sql "$1" "SELECT to_regclass('$rooms')") ]]; then
        rooms=memory.channel_rooms accounts=memory.channel_accounts
    fi
    # The name of an excluded detail is the person's words, so only its digest is compared.
    excluded=$(sql "$1" "SELECT to_regclass('memory.exclusions')") || return 1
    [[ -z $excluded ]] || excluded="UNION ALL SELECT 'exclusion', holder, md5(scope), concat_ws(' ', excluded_at, released_at) FROM memory.exclusions"
    sql "$1" "SELECT 'room', own.channel, own.key, r.key FROM $rooms AS r JOIN $accounts AS own USING (account_id) WHERE r.left_out
        UNION ALL SELECT 'forgotten', kind, target_key, forgotten_at::text FROM memory.forgotten $excluded" | LC_ALL=C sort
}
# The access a store gives. A used approval gives none, and a messenger without a reader is not read.
in_force() {
    local passkeys
    passkeys=$(sql "$1" "SELECT to_regclass('permissions.passkeys')") || return 1
    # An older store has none.
    [[ -z $passkeys ]] || passkeys="UNION ALL SELECT 'passkey', encode(credential_id, 'hex'), '', '' FROM permissions.passkeys WHERE removed_at IS NULL"
    sql "$1" "SELECT 'device', pairing_id::text, encode(token_sha256, 'hex'), '' FROM permissions.pairings
            WHERE removed_at IS NULL AND token_sha256 IS NOT NULL
        UNION ALL SELECT 'node', node_id::text, encode(token_sha256, 'hex'), '' FROM public.nodes
            WHERE removed_at IS NULL AND token_sha256 IS NOT NULL
        UNION ALL SELECT 'Desk', grant_id::text, granted_at::text, '' FROM permissions.desk_grants WHERE revoked_at IS NULL
        UNION ALL SELECT 'tool server', registration_id::text, registered_at::text, '' FROM permissions.mcp_registrations
            WHERE revoked_at IS NULL
        UNION ALL SELECT 'approval', conversation_id::text, md5(content_version), granted_at::text FROM permissions.call_grants AS g
            WHERE used_at IS NULL AND to_jsonb(g)->>'revoked_at' IS NULL
        UNION ALL SELECT 'write', todo_id::text, granted_at::text, '' FROM permissions.write_grants
            WHERE granted_at IS NOT NULL AND run_id IS NULL
        UNION ALL SELECT 'agent tool server', agent_id, unnest(mcp_servers), '' FROM world.agents
        UNION ALL SELECT 'paid call', call_id::text, '', '' FROM goals.spend_cards AS c WHERE kind = 'call' AND approved
            AND NOT EXISTS (SELECT FROM goals.paid_calls AS p WHERE p.call_id = c.call_id)
        UNION ALL SELECT 'reading', c.key, md5(jsonb_build_array(r->'item', coalesce(r->>'field', 'credential'), r->'account')::text), ''
            FROM (SELECT settings FROM public.settings ORDER BY rev DESC LIMIT 1) AS s,
                jsonb_each(s.settings->'channels') AS c, LATERAL (SELECT s.settings->'channel_readers'->c.key) AS reader(r)
            WHERE c.value = 'true' AND jsonb_typeof(r) = 'object'
        $passkeys" | LC_ALL=C sort
}
# How far agents may spend and start work by themselves, each with its amount last. Without a row the defaults of lina-core hold.
# The limits are in the settings once a revision ever had them, and an older store has them on an approved card.
limits() {
    sql "$1" "WITH cards AS (
            SELECT DISTINCT ON (service) * FROM goals.spend_cards
            WHERE approved AND kind IN ('standing', 'caps') ORDER BY service, answered_at DESC, todo_id DESC
        ), saved AS (SELECT (SELECT settings->'spending' FROM public.settings ORDER BY rev DESC LIMIT 1) AS spending,
            EXISTS (SELECT FROM public.settings WHERE settings ? 'spending') AS ever
        ), caps AS (SELECT CASE WHEN ever THEN (spending->>'day')::bigint ELSE day_cap END AS day_cap,
            CASE WHEN ever THEN (spending->>'month')::bigint ELSE month_cap END AS month_cap,
            CASE WHEN ever THEN (spending->>'margin_percent')::bigint ELSE margin END AS margin
            FROM saved LEFT JOIN cards ON service IS NULL AND kind = 'caps'),
        modes AS (SELECT (SELECT settings->'intake'->'accept_mode' FROM public.settings ORDER BY rev DESC LIMIT 1) AS mode)
        SELECT 'spending allowance', service, amount FROM cards WHERE service IS NOT NULL
        UNION ALL SELECT 'spending limit', 'day', coalesce(day_cap, 120000000) FROM caps
        UNION ALL SELECT 'spending limit', 'month', coalesce(month_cap, 600000000) FROM caps
        UNION ALL SELECT 'spending limit', 'margin', coalesce(margin, 50) FROM caps
        UNION ALL SELECT 'accept mode', 'agent', array_position('{off,observe,auto}', coalesce(mode->>'agent', 'auto')) FROM modes
        UNION ALL SELECT 'accept mode', 'outside', array_position('{off,observe,auto}', coalesce(mode->>'outside', 'observe')) FROM modes"
}
# What the store set aside has withdrawn or lowered and the store put back has not. Fails when one of them cannot be read.
withdrawn() {
    local was_forgotten now_forgotten was_in_force now_in_force was_limits now_limits
    was_forgotten=$(forgotten lina) && now_forgotten=$(forgotten lina_aside) || return 1
    was_in_force=$(in_force lina) && now_in_force=$(in_force lina_aside) || return 1
    was_limits=$(limits lina) && now_limits=$(limits lina_aside) || return 1
    LC_ALL=C comm -13 <(echo "$was_forgotten") <(echo "$now_forgotten") || return 1
    LC_ALL=C comm -23 <(echo "$was_in_force") <(echo "$now_in_force") || return 1
    awk '{ amount = $0; sub(/.*[|]/, "", amount); name = substr($0, 1, length($0) - length(amount)) }
        NR == FNR { now[name] = amount; next }
        amount + 0 > now[name] + 0' <(echo "$now_limits") <(echo "$was_limits")
}
# Closes the connections that were approved but not saved yet at the backup, as storage reapply does. An older store has none.
close_unsaved() {
    local installs
    installs=$(sql lina "SELECT to_regclass('permissions.mcp_installs')") || return 1
    [[ -z $installs ]] || sql lina "UPDATE permissions.mcp_installs SET pending = false WHERE pending"
}
# Brings the list beside a backup up to the store in place. Before its migrations that store fits the older release only.
bring_up_to_date() {
    local excluded
    ! "$root/lina-core" storage withdrawals "$1" >/dev/null 2>&1 || return 0
    "$folder/release/lina-core" storage withdrawals "$1" || return 1
    # An older release can pass over what was excluded, so its list counts only if it has them or the store has none.
    excluded=$(sql lina "SELECT to_regclass('memory.exclusions')") || return 1
    [[ -n $excluded ]] || return 0
    excluded=$(sql lina "SELECT count(*) FROM memory.exclusions") || return 1
    [[ $excluded == 0 ]] || grep -q '^  "format": 2,$' "$1/withdrawals.json"
}
# The Brain repository is not put back, so it still has to drop what it had to before, and nothing that the backup lists.
owed_by_brain() {
    local columns="kind, page_id, page_path, include_history, line_digest, agent_id"
    sql lina_aside "COPY (SELECT $columns FROM memory.pending_repo_purges ORDER BY purge_id) TO STDOUT" |
        docker exec -i "$container" psql -U lina -d lina -v ON_ERROR_STOP=1 -q -c "DELETE FROM memory.pending_repo_purges" \
            -c "COPY memory.pending_repo_purges ($columns) FROM STDIN"
}

# Where this script is, for a run after one that was cut short:
#   begun     nothing but the service was touched
#   list      the store in place is lina, or set aside as lina_aside, and all it withdrew is in the list
#   compare   the same, but it keeps no list, so the store put back is compared with it
#   ready     the store put back can be opened
note() {
    phase=$1
    echo "$phase $was $before" >"$folder/.going-back.new"
    mv "$folder/.going-back.new" "$folder/.going-back"
}
# After a run that was cut short, or a first install that never came to its service, systemd has no unit to stop and says so
# with an error. Only that state is passed over: a stop that fails, or a server that still runs after it, ends this run.
stop_server() {
    local state
    state=$(systemctl --user show -p LoadState -p ActiveState lina-server)
    [[ $state == *LoadState=not-found* && $state == *ActiveState=inactive* ]] || systemctl --user stop lina-server
    state=$(systemctl --user show -p ActiveState --value lina-server)
    [[ $state == inactive || $state == failed ]] || { echo "restore: lina-server is still ${state:-in an unknown state} after it was told to stop" >&2; exit 1; }
}
# The store in place has its name again.
refuse() {
    trap - EXIT
    echo "restore: $1. The backup was not opened, and the store and programs in place are as they were" >&2
    [[ ! -e $folder/unit ]] || mv "$folder/unit" "$unit"
    systemctl --user daemon-reload
    if [[ $was == inactive || $was == failed ]]; then
        echo "restore: lina-server is stopped, as it was before. To start it with them, run the install command of docs/operations/install.md again" >&2
    else
        systemctl --user start lina-server
    fi
    if [[ -n $before ]]; then
        echo "$before" >"$unfinished.new"
        mv "$unfinished.new" "$unfinished"
    else
        rm -f "$unfinished"
    fi
    rm -f "$folder/.going-back"
    exit 1
}

databases=$(sql postgres "SELECT datname FROM pg_database") ||
    { echo "restore: the store does not answer, so this run changed nothing. Run it again once it does. After a run that was cut short, lina-server is stopped until then" >&2; exit 1; }
load_env
begun='' other='' before=''
[[ ! -e $unfinished ]] || read -r begun other _ <"$unfinished"
stopped() {
    echo "restore: did not finish, and lina-server is stopped until it has. Run it again: bash $folder/restore.sh" >&2
}
[[ $begun != restore || $other != "$folder" ]] || trap stopped EXIT
docker exec -i "$container" pg_restore --list <"$backup/db.dump" >/dev/null
if [[ $begun != restore ]]; then
    [[ -z $begun ]] || before=$(<"$unfinished")
    if [[ -e $folder/.incomplete ]]; then
        echo "restore: another backup was put back since, and what had been forgotten until then could not be written beside this one, so it cannot be opened: nothing was changed" >&2
        exit 1
    fi
    was=$(systemctl --user is-active lina-server || true)
    [[ -n $was ]] || { echo "restore: there is no systemd user session here: nothing was changed. Log in on the machine itself or over ssh, and run it again" >&2; exit 1; }
    note begun
    echo "restore $folder $folder" >"$unfinished.new"
    mv "$unfinished.new" "$unfinished"
elif [[ $other != "$folder" ]]; then
    echo "restore: going back with another backup did not finish: nothing was changed. Run it again first: bash $other/restore.sh" >&2
    exit 1
else
    read -r phase was before <"$folder/.going-back"
fi
trap stopped EXIT
stop_server
# Without its unit nothing starts the server on a store that is not ready, not even a restart of the machine.
[[ ! -e $unit ]] || mv "$unit" "$folder/unit"
systemctl --user daemon-reload

if [[ $phase != ready ]]; then
    if ! grep -qx lina_aside <<<"$databases"; then
        now=compare
        if can_apply "$folder/release/lina-core" lina && { lists "$root/lina-core" || [[ ! -x $root/lina-core ]]; }; then
            now=list
            bring_up_to_date "$folder" || refuse "the list of what was forgotten or excluded since the backup could not be brought up to date"
        fi
        # The store in place goes, and with it all that the lists of the other backups lack.
        : >"$folder/.outdated"
        for one in "$root"/backups/*/; do
            one=${one%/}
            [[ $one != "$folder" && -x $one/release/lina-core ]] && lists "$one/release/lina-core" || continue
            bring_up_to_date "$one" || echo "$one" >>"$folder/.outdated"
        done
        note "$now"
        rename lina lina_aside
    fi
    drop lina
    why=
    if ! docker exec -i "$container" pg_restore -U lina --create --dbname postgres <"$backup/db.dump"; then
        why="the store of the backup could not be put back"
    elif can_apply "$folder/release/lina-core" lina; then
        if ! "$folder/release/lina-core" storage reapply "$folder"; then
            # A release whose set-up never finished can have a store of before its migrations, which it cannot apply the list to.
            [[ $folder != "$worked" ]] ||
                why="lina-server $installed could not apply the list of what was forgotten or excluded since the backup"
            phase=compare
        fi
    else
        phase=compare
    fi
    if [[ -z $why && $phase == compare ]]; then
        since=$(withdrawn) || why="the store of the backup and the store in place could not be compared"
        [[ -z $since ]] || why="something was forgotten, excluded, left out, revoked, switched off, lowered or used up since the backup, or the store in place never had it, and lina-server $installed cannot repeat that (found: $(cut -d'|' -f1 <<<"$since" | sort -u | paste -sd, | sed 's/,/, /g'))"
        close_unsaved || why="connections approved before the backup could not be closed"
    fi
    if [[ -z $why ]] && ! owed_by_brain; then
        why="what the Brain still has to remove could not be kept"
    fi
    if [[ -n $why ]]; then
        drop lina
        rename lina_aside lina
        refuse "$why"
    fi
    note ready
fi
while read -r one; do
    touch "$one/.incomplete"
done <"$folder/.outdated"
programs
# A release with lina-engine keeps the engine's state under that name; a later one's engine renamed it as it started.
if [[ -e $folder/release/lina-engine && -d $engine_state/lina-agent-runtime && ! -e $engine_state/lina-engine ]]; then
    mv "$engine_state/lina-agent-runtime" "$engine_state/lina-engine"
fi
drop lina_aside
install -m 644 "$root/lina-server.service" "$unit"
systemctl --user daemon-reload
systemctl --user start lina-server
rm -f "$was_running" "$folder/unit"
if [[ $folder != "$worked" && -e $worked/restore.sh ]]; then
    # The set-up of this release never finished, so the way back stays the last release that worked.
    echo "set-up $worked $worked" >"$unfinished.new"
    mv "$unfinished.new" "$unfinished"
else
    rm "$unfinished"
fi
rm "$folder/.going-back" "$folder/.outdated"
trap - EXIT
echo "restored: lina-server $installed with the store of $backup"
echo "Settings are those of that backup: what you changed since is not in this store. Look again at routines, goals, World, each agent's self refiner, habits you ended, capture sources, rules for outside messages, notices, nodes with --os-only and the passkey check: one you switched off, stopped or restricted is as it was"
EOF
    } >"$restore"
    echo "backup: taken before the upgrade from $installed, in $backup"
    way_back
    mark swap
    # All of it is on the disk before the first program is replaced.
    sync -f "$folder"
}

# A file is replaced in one rename, so lina-core and install.sh are never missing.
replace() {
    [[ ! -d $root/$1 ]] || rm -rf "${root:?}/$1"
    mv "$stage/$1" "$root/"
}

upgrade() {
    local installed=$1 version=$2 container='' state part names
    # What a release puts into $root: the names of this one and of those upgraded before. Releases up to 0.1.0-alpha.2
    # name the engine lina-engine.
    mapfile -t names < <({
        echo lina-engine
        find "$stage" -mindepth 1 -maxdepth 1 -printf '%f\n'
        find "$root/backups" -mindepth 2 -maxdepth 2 -name names -exec cat {} + 2>/dev/null
    } | sort -u)
    # A first run cut short before the store has nothing to back up.
    if [[ -e $root/env ]] && docker volume inspect "$store_volume" >/dev/null 2>&1; then
        # The core makes inbox as it first starts, and `storage backup` needs it. Without it, and with no engine folder from
        # a first message, the first install was cut short: that release's own copy of this script goes on from the step it
        # stopped at. A server that was in use and lost its repositories is not one; its backup fails.
        if [[ ! -d $root/repos/inbox.git && ! -e $root/engine ]]; then
            echo "install: the first install of lina-server $installed was cut short, so it is finished before the upgrade"
            "$root/install.sh" --gateway "$gateway" --model "$model" --name "$name" ||
                die "the first install of lina-server $installed could not be finished, so nothing was upgraded"
        fi
        store_healthy || die "the store of lina-server $installed is not running, so it cannot be backed up: nothing was changed"
        container=$(docker inspect -f '{{.Name}}' "$(compose ps -q db)")
    fi
    if running; then
        mkdir -p "$root/backups"
        echo "$installed" >"$was_running"
        stopped=1
        systemctl --user stop lina-server
    fi
    if [[ -n $container ]]; then
        back_up "$installed" "${container#/}"
    else
        echo "backup: none, this install has no store yet"
    fi
    # From here the new release starts the server.
    stopped=0
    rm -f "$root/lina-engine"
    for part in "$stage"/*; do
        [[ ${part##*/} == lina-core ]] || replace "${part##*/}"
    done
    # Last, because its version names the installed release: a run cut short before this upgrades again.
    replace lina-core
    [[ -z $container ]] || mark set-up
    echo "unpack: lina-server $version in place of $installed"
}

# --- bootstrap: fetch, check, unpack, hand over -----------------------------------------------------------------

# fetch <what> <url> [curl options]: a server that does not answer or a transfer that stands still ends the run. A slow
# download that still moves goes on, however long it takes.
fetch() {
    local what=$1 url=$2
    shift 2
    curl -fsSL --connect-timeout 20 --speed-limit 1 --speed-time 60 "$@" "$url" ||
        die "could not download $what, so nothing was installed. Try again. Or download lina-server-<version>-linux-$arch.tar.gz and SHA256SUMS from https://github.com/$repo/releases on any machine and run this command with --from <their folder>"
}

bootstrap() {
    local file version releases tag installed='' found part checksum_line

    read_unfinished
    case $step in
    swap)
        bash "$restore" programs || die "the programs of the backup could not be put back"
        echo "unpack: the last upgrade was cut short while it replaced the programs, so those of its backup are back"
        way_back
        if [[ $folder == "$worked" ]]; then
            rm "$unfinished"
            step=
        else
            folder=$worked
            name_backup
            mark set-up
        fi
        ;;
    set-up)
        echo "backup: the last upgrade has not finished since this one"
        way_back
        ;;
    esac
    # The release that was running is whole in $root again, so a run that ends from here on can start it. After a kill
    # between the new programs and their migrations $root holds another one, which does not fit the store yet.
    if [[ -e $was_running && $(<"$was_running") == "$("$root/lina-core" --version | awk '{print $2}')" ]]; then
        stopped=1
    fi

    if [[ -n $from ]]; then
        shopt -s nullglob
        found=("$from"/lina-server-*-linux-"$arch".tar.gz)
        shopt -u nullglob
        ((${#found[@]} == 1)) || die "$from must hold exactly one lina-server-<version>-linux-$arch.tar.gz, it holds ${#found[@]}"
        file=${found[0]##*/}
        version=${file#lina-server-}
        version=${version%-linux-"$arch".tar.gz}
    else
        # Read the whole response before looking for the first tag. Bash would drop NULs and turn [\0] into [].
        releases=$(fetch "the list of releases" "https://api.github.com/repos/$repo/releases?per_page=1" --max-time 30 |
            tr '\000' '?')
        [[ ${releases//[$' \t\r\n']/} != '[]' ]] || die "no release is published yet for $repo"
        tag=$(awk -F'"' '/^ *"tag_name":/ { print $4; exit }' <<<"$releases")
        [[ -n $tag ]] || die "could not read the newest release of $repo"
        version=${tag#v}
        file=lina-server-$version-linux-$arch.tar.gz
    fi

    if [[ -e $root/lina-core ]]; then
        installed=$("$root/lina-core" --version | awk '{print $2}')
        if [[ $installed == "$version" ]]; then
            echo "unpack: lina-server $version is already in $root"
            return 0
        fi
        [[ -e $root/install.sh ]] ||
            die "$root holds lina-server $installed, an install this command did not make: upgrading it is described in docs/operations/install.md, nothing was changed"
        in_order "$installed" "$version" ||
            die "$root holds lina-server $installed and this archive is the older $version: nothing was changed"
    fi

    work=$(mktemp -d)
    if [[ -n $from ]]; then
        from=$(cd "$from" && pwd)
        cp "$from/$file" "$from/SHA256SUMS" "$work/"
    else
        echo "download: $file from release $tag"
        for part in "$file" SHA256SUMS; do
            fetch "$part" "https://github.com/$repo/releases/download/$tag/$part" -o "$work/$part"
        done
    fi

    checksum_line=$(awk -v f="$file" '$2 == f || $2 == "*" f' "$work/SHA256SUMS")
    [[ -n $checksum_line ]] || die "SHA256SUMS has no line for $file"
    (cd "$work" && sha256sum -c --status <<<"$checksum_line") || die "the checksum of $file does not match SHA256SUMS: nothing was changed"
    echo "checksum: $file matches SHA256SUMS"

    if [[ -n $from ]]; then
        echo "attestation: not checked, the archive came from --from and not from a release"
    elif command -v gh >/dev/null; then
        gh attestation verify "$work/$file" --repo "$repo" >/dev/null || die "the build attestation of $file does not verify: nothing was changed"
        echo "attestation: $file verifies against $repo"
    else
        echo "attestation: not checked, gh is not installed (gh attestation verify $file --repo $repo)"
    fi

    # Unpack beside the target and rename, so a run cut short leaves nothing in $root.
    stage=$(mktemp -d "$HOME/.lina-server-unpack.XXXXXX")
    tar -xzf "$work/$file" -C "$stage" --strip-components=1
    if [[ -n $installed ]]; then
        upgrade "$installed" "$version"
        return 0
    fi
    [[ ! -d $root ]] || rmdir "$root" 2>/dev/null || die "$root exists, is not empty and holds no install: nothing was changed"
    mv "$stage" "$root"
    stage=
    echo "unpack: lina-server $version into $root"
}

# --- set-up: the steps --------------------------------------------------------------------------------------------

changed=()
acted() {
    changed+=("$1")
    echo "$1: $2"
}
there() {
    echo "$1: already there"
}

core() {
    "$root/lina-core" "$@"
}

compose() {
    docker compose --env-file "$root/env" -f "$root/store/compose.yaml" "$@"
}

step_settings() {
    if [[ -e $root/env ]]; then
        there settings
        return 0
    fi
    first_run_inputs
    local store_password app_password
    store_password=$(secret)
    app_password=$(secret)
    # Mode 600 from the first byte; the rename means a cut run never leaves a half-written env.
    (
        umask 077
        cat >"$root/env.new" <<EOF
LINA_HOME=$root
LINA_LISTEN=127.0.0.1:8642
LINA_APP_TOKEN=$(secret)
LINA_STORE_PASSWORD=$store_password
LINA_APP_PASSWORD=$app_password
LINA_STORE_DSN=postgres://lina_app:$app_password@127.0.0.1:54320/lina
LINA_STORE_OWNER_DSN=postgres://lina:$store_password@127.0.0.1:54320/lina
MAGPIE_BASE_URL=$gateway
MAGPIE_API_KEY=$MAGPIE_API_KEY
LINA_SERVE_FLAGS=
EOF
    )
    mv "$root/env.new" "$root/env"
    acted settings "wrote $root/env"
}

# Raw lines, as systemd reads them: LINA_SERVE_FLAGS holds spaces, which a shell would run as a command.
load_env() {
    local key value
    while IFS='=' read -r key value; do
        if [[ $key =~ ^[A-Z_]+$ ]]; then
            export "$key=$value"
        fi
    done <"$root/env"
}

store_healthy() {
    local id
    id=$(compose ps -q db 2>/dev/null) || return 1
    [[ -n $id && $(docker inspect -f '{{.State.Status}} {{.State.Health.Status}}' "$id") == "running healthy" ]]
}

step_store() {
    if store_healthy; then
        there store
        return 0
    fi
    compose up -d --wait --wait-timeout 180 --quiet-pull || {
        compose logs --tail 30 db >&2 || true
        die "the store did not become healthy"
    }
    acted store "started ($store_volume)"
}

step_tables() {
    local out
    # After an upgrade that was cut short, a restart of the machine starts the new release on a store without its migrations.
    if [[ $step == set-up ]] && running; then
        systemctl --user stop lina-server
        halted=1
    fi
    out=$(core migrate) || die "lina-core migrate failed"
    ((!halted)) || note_running
    if [[ -n $out ]]; then
        acted tables "applied $(grep -c '^Applied store migration' <<<"$out" || true) migrations"
    else
        there tables
    fi
}

machine_zone() {
    local zone
    zone=$(timedatectl show -p Timezone --value 2>/dev/null || true)
    if [[ -z $zone || $zone == n/a ]]; then
        zone=$(readlink /etc/localtime 2>/dev/null || true)
        zone=${zone#*/zoneinfo/}
    fi
    [[ -n $zone ]] || die "cannot read this machine's time zone"
    echo "$zone"
}

# The agent and the person are two commits, so a run cut short between them leaves the agent alone: probe each.
step_agent() {
    local agents person did=() list
    agents=$(core agent list)
    person=$(core person show)
    if ! awk -F'\t' '$1 == "lina" { found = 1 } END { exit !found }' <<<"$agents"; then
        inputs model
        core agent set lina --model "$model" --display-name LINA --timezone "$(machine_zone)"
        did+=("set up LINA as $model")
    fi
    if [[ -z ${person%%$'\t'*} ]]; then
        inputs name
        core person set --lina-agent lina --name "$name"
        did+=("made LINA the agent of $name")
    fi
    if ((${#did[@]})); then
        printf -v list '%s, ' "${did[@]}"
        acted agent "${list%, }"
    else
        there agent
    fi
}

journal_tail() {
    journalctl --user -u lina-server -n 30 --no-pager >&2 || true
}

# Bounded: the unit restarts a core that stops at once, so a server that never listens is a failed unit or a timeout.
wait_listening() {
    local i
    for ((i = 0; i < 60; i++)); do
        curl -s -o /dev/null --max-time 2 "http://$LINA_LISTEN/" && return 0
        if systemctl --user is-failed --quiet lina-server; then
            break
        fi
        sleep 1
    done
    journal_tail
    die "lina-server does not listen on $LINA_LISTEN"
}

step_service() {
    local unit=$unit_dir/lina-server.service fresh=0 did=() list
    if ! cmp -s "$root/lina-server.service" "$unit"; then
        mkdir -p "$unit_dir"
        install -m 644 "$root/lina-server.service" "$unit"
        fresh=1
        did+=("installed the unit")
    fi
    # A run that was cut short can have installed the unit without systemd reading it. A running server stops before that,
    # so that wherever this one is cut short, the next run starts the server with the new unit.
    if ((fresh)) || [[ $(systemctl --user show -p NeedDaemonReload --value lina-server) == yes ]]; then
        if running; then
            note_running
            systemctl --user stop lina-server
            halted=1
        fi
        systemctl --user daemon-reload
    fi
    # From here on the programs, the store and the unit fit together, so a run after a killed one can start this release.
    [[ ! -e $was_running ]] || note_running
    if ! systemctl --user is-enabled --quiet lina-server; then
        systemctl --user enable --quiet lina-server
        did+=("enabled it")
    fi
    if ! systemctl --user is-active --quiet lina-server; then
        systemctl --user start lina-server
        ((halted)) && did+=("restarted it") || did+=("started it")
    fi
    rm -f "$was_running"
    if [[ ! -e /var/lib/systemd/linger/$user ]]; then
        if loginctl enable-linger "$user" 2>/dev/null; then
            did+=("turned on linger")
        else
            linger_hint=1
        fi
    fi
    wait_listening
    if ((${#did[@]})); then
        printf -v list '%s, ' "${did[@]}"
        acted service "${list%, }"
    else
        there service
    fi
}

talk() {
    curl -sS "$@" -K - "http://$LINA_LISTEN/api/lina/agents/lina/talk" <<EOF
header = "X-Lina-Token: $LINA_APP_TOKEN"
EOF
}

step_answer() {
    # A token in a curl config on stdin, not on its command line, so it never shows in ps.
    local history stream=$work/talk.out answers
    # A first message that failed is in the history with no answer after it, and the next run sends it again.
    history=$(talk --max-time 10)
    if [[ $history == *'"role":"assistant"'* ]]; then
        there "first answer"
        return 0
    fi
    talk --max-time 300 -N -H 'content-type: application/json' -H 'X-Lina-Client: terminal' -d '{"parts":[{"type":"text","text":"Hello"}]}' >"$stream" || die "the first message did not go through"
    answers=$(awk '/^event: assistant.completed/ { want = 1; next } want && /^data: / { print substr($0, 7); want = 0 }' "$stream" |
        sed -n 's/.*"content":"\(\([^"\\]\|\\.\)*\)".*/\1/p' | sed 's/\\n/\n/g; s/\\"/"/g; s/\\\\/\\/g')
    if [[ -z $answers ]]; then
        cat "$stream" >&2
        journal_tail
        die "the first message ended without an answer"
    fi
    echo "first answer: LINA says:"
    echo "    ${answers//$'\n'/$'\n'    }"
    changed+=("first answer")
}

# `storage backup` keeps dumps 30 days, so that what was forgotten leaves them too; it sees only its own folder. This is
# the last step because, until an upgrade finishes, an older backup may hold the last release that worked.
step_old_backups() {
    local old
    [[ -d $root/backups ]] || return 0
    old=$(old_backups | grep -vxF -e "$folder" -e "$worked" || true)
    [[ -n $old ]] || return 0
    xargs -d '\n' rm -rf <<<"$old"
    acted "old backups" "removed those of upgrades more than 30 days ago"
}

linger_hint=0
setup() {
    setting_up=1
    read_unfinished
    [[ $step != swap ]] || die "an upgrade was cut short while it replaced the programs: run the install command of docs/operations/install.md again, not this copy"
    work=$(mktemp -d)
    step_settings
    load_env
    step_store
    step_tables
    step_agent
    step_service
    step_answer
    step_old_backups

    echo
    if ((${#changed[@]})); then
        local list
        printf -v list '%s, ' "${changed[@]}"
        echo "Changed: ${list%, }."
    else
        echo "Nothing changed: LINA server was already installed."
    fi
    echo "The app:       http://$LINA_LISTEN/app/"
    echo "The app token: $root/env (LINA_APP_TOKEN)"
    echo "Join a node:   LINA_STORE_DSN=\$(sed -n 's/^LINA_STORE_DSN=//p' $root/env) $root/lina-core node invite <name> --keeper lina --core http://<this machine>:${LINA_LISTEN##*:}"
    echo "               then on the node: lina-node join <url> <code> (docs/core/nodes.md)"
    if ((linger_hint)); then
        echo
        echo "LINA stops when you log out until you run, with administrator rights: loginctl enable-linger $user"
    fi
    # The app changes nothing but talk until the owner's device is named, and this command never asks for it.
    if [[ ${LINA_SERVE_FLAGS:-} != *--owner-* ]]; then
        echo "Register your device: set LINA_SERVE_FLAGS=--owner-login <Tailscale login> --owner-devices <device> in $root/env, then systemctl --user restart lina-server"
    fi
    if [[ $step == set-up ]]; then
        rm "$unfinished"
        step=
        echo
        way_back
    fi
}

# --- main ---------------------------------------------------------------------------------------------------------

here=
src=${BASH_SOURCE[0]:-}
if [[ -f $src ]]; then
    here=$(dirname "$src")
fi

preflight
take_lock
if [[ -n $here && -x $here/lina-core && -d $root && $here -ef $root ]]; then
    setup
else
    # Ask now, before anything is unpacked; the copy in $root gets the answers.
    [[ -e $root/env ]] || first_run_inputs
    bootstrap
    export MAGPIE_API_KEY
    "$root/install.sh" --gateway "$gateway" --model "$model" --name "$name"
fi
