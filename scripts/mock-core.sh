#!/usr/bin/env bash
# Serves a real lina-core against the mock model (docs/core/mock.md): a throwaway store on a unix
# socket, lina-mock-magpie playing a script file, and `lina-core serve` on a loopback port. All of
# it, and the temporary folder that holds it, is gone when this script ends.
#
#   scripts/mock-core.sh [script.json] [-- command [args...]]
#
# Every turn runs on the engine, so the core needs one: LINA_ENGINE names the `lina-engine` binary, else the one built
# under engine/ is used (docs/core/engine.md says how to build it).
#
# Prints the core's address, its token and the agent's name. With a command, runs it with
# LINA_CORE_URL and LINA_APP_TOKEN set and exits with its status; without one, waits until
# interrupted or until the core ends.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
script=$root/crates/lina-mock-magpie/script.example.json
if [ $# -gt 0 ] && [ "$1" != "--" ]; then
    script=$1
    shift
fi
if [ $# -gt 0 ]; then
    if [ "$1" != "--" ]; then
        echo "usage: scripts/mock-core.sh [script.json] [-- command [args...]]" >&2
        exit 2
    fi
    shift
fi

engine=${LINA_ENGINE:-$root/engine/packages/coding-agent/dist/lina-engine}
if [ ! -x "$engine" ]; then
    echo "mock-core: no engine at $engine: build it under engine/ or name one with LINA_ENGINE" >&2
    exit 2
fi

cargo build --locked --manifest-path "$root/Cargo.toml" --bin lina-core --bin lina-mock-magpie
target=${CARGO_TARGET_DIR:-$root/target}/debug
bin=$(pg_config --bindir)

dir=
store=
mock_pid=
core_pid=
# shellcheck disable=SC2329 # the EXIT trap runs it
cleanup() {
    trap - EXIT INT TERM
    if [ -n "$core_pid" ]; then
        kill "$core_pid" 2>/dev/null || true
        wait "$core_pid" 2>/dev/null || true
    fi
    if [ -n "$mock_pid" ]; then
        kill "$mock_pid" 2>/dev/null || true
        wait "$mock_pid" 2>/dev/null || true
    fi
    if [ -n "$store" ]; then
        "$bin/pg_ctl" -D "$dir/data" -m immediate stop >/dev/null 2>&1 || true
    fi
    if [ -n "$dir" ]; then
        rm -rf "$dir"
    fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# macOS's mktemp ignores TMPDIR unless the template names it.
tmp=${TMPDIR:-/tmp}
dir=$(mktemp -d "${tmp%/}/mock-core.XXXXXX")

# Waits for the line "NAME: listening on ADDRESS" in LOG, written by PID, and prints ADDRESS.
listening() {
    local name=$1 pid=$2 log=$3 line
    while :; do
        # The log may not be there yet: the process that was just started makes it.
        line=$(grep -m1 "^$name: listening on " "$log" 2>/dev/null || true)
        if [ -n "$line" ]; then
            echo "${line#"$name: listening on "}"
            return
        fi
        if ! kill -0 "$pid" 2>/dev/null; then
            echo "mock-core: $name ended before it listened" >&2
            return 1
        fi
        sleep 0.1
    done
}

# No TCP port: the store listens on a socket in the temporary folder only.
"$bin/initdb" -U lina --auth=trust -E UTF8 --no-sync -D "$dir/data" >/dev/null
store=1
"$bin/pg_ctl" -w -D "$dir/data" -l "$dir/postgres.log" \
    -o "-c listen_addresses='' -c unix_socket_directories='$dir' -c fsync=off" start >/dev/null
"$bin/createdb" --host "$dir" --username lina lina
POSTGRES_USER=lina POSTGRES_DB=lina LINA_APP_PASSWORD=mock HONCHO_DB_PASSWORD=mock \
    PGHOST="$dir" PATH="$bin:$PATH" sh "$root/services/store/initdb/10-lina-store.sh" >/dev/null
owner="host=$dir user=lina dbname=lina"
LINA_STORE_OWNER_DSN=$owner "$target/lina-core" migrate >/dev/null
LINA_STORE_OWNER_DSN=$owner "$target/lina-core" agent set mock --model mock >/dev/null

"$target/lina-mock-magpie" "$script" >"$dir/mock.out" &
mock_pid=$!
magpie=$(listening lina-mock-magpie "$mock_pid" "$dir/mock.out")

secret() {
    od -An -tx1 -N16 /dev/urandom | tr -d ' \n'
}
token=$(secret)
mkdir "$dir/home"
# The core masks its key wherever it appears in an answer, so the key is random too: a word such as
# "mock" would be masked out of every reply that says it.
LINA_STORE_DSN="host=$dir user=lina_app dbname=lina" LINA_STORE_OWNER_DSN=$owner LINA_APP_TOKEN=$token \
    MAGPIE_API_KEY=$(secret) MAGPIE_BASE_URL=$magpie LINA_HOME="$dir/home" \
    "$target/lina-core" serve --listen 127.0.0.1:0 --web-seed off --engine "$engine" >"$dir/core.out" &
core_pid=$!
core="http://$(listening lina-core "$core_pid" "$dir/core.out")"

echo "core:  $core"
echo "token: $token"
echo "agent: mock"

status=0
if [ $# -gt 0 ]; then
    LINA_CORE_URL=$core LINA_APP_TOKEN=$token "$@" || status=$?
else
    wait "$core_pid" || status=$?
    core_pid=
fi
exit "$status"
