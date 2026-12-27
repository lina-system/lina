#!/usr/bin/env bash
# Serves lina-core against lina-mock-magpie with a throwaway postgres store:
#   scripts/mock-core.sh [script.json] [-- command [args...]]
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
script=$root/tests/mock-gateway/script.example.json
[ $# -gt 0 ] && [ "$1" != "--" ] && { script=$1; shift; }
if [ $# -gt 0 ]; then
    [ "$1" = "--" ] || { echo "usage: scripts/mock-core.sh [script.json] [-- command [args...]]" >&2; exit 2; }
    shift
fi

engine=${LINA_AGENT_RUNTIME:-$root/agent-runtime/packages/coding-agent/dist/lina-agent-runtime}
[ -x "$engine" ] || { echo "mock-core: no engine at $engine: build it under agent-runtime/ or name one with LINA_AGENT_RUNTIME" >&2; exit 2; }

cargo build --locked --manifest-path "$root/Cargo.toml" --bin lina-core --bin lina-mock-magpie
target=${CARGO_TARGET_DIR:-$root/target}/debug
bin=$(pg_config --bindir)
version=$("$bin/postgres" --version | sed 's/[^0-9]*//')
grep -q -e "-pg${version%%.*}-" "$root/core/tests/support/postgres-image" || { echo "mock-core: the tests need the PostgreSQL of core/tests/support/postgres-image, and $bin has $version" >&2; exit 2; }

dir= store= mock_pid= core_pid=
stop_pid() { [ -n "${1:-}" ] && { kill "$1" 2>/dev/null || true; wait "$1" 2>/dev/null || true; } || true; }
# shellcheck disable=SC2329 # the EXIT trap runs it
cleanup() {
    trap - EXIT INT TERM
    stop_pid "$core_pid"
    stop_pid "$mock_pid"
    [ -n "$store" ] && "$bin/pg_ctl" -D "$dir/data" -m immediate stop >/dev/null 2>&1 || true
    [ -n "$dir" ] && rm -rf "$dir"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# macOS mktemp ignores TMPDIR unless the template names it.
tmp=${TMPDIR:-/tmp}
dir=$(mktemp -d "${tmp%/}/mock-core.XXXXXX")

listening() {
    local name=$1 pid=$2 log=$3 line
    while :; do
        line=$(grep -m1 "^$name: listening on " "$log" 2>/dev/null || true)
        [ -n "$line" ] && { echo "${line#"$name: listening on "}"; return; }
        kill -0 "$pid" 2>/dev/null || { echo "mock-core: $name ended before it listened" >&2; return 1; }
        sleep 0.1
    done
}

# The C locale: initdb refuses a LANG the machine does not have, and nothing here sorts text.
"$bin/initdb" -U lina --auth=trust --locale=C -E UTF8 --no-sync -D "$dir/data" >/dev/null
store=1
LC_ALL=C "$bin/pg_ctl" -w -D "$dir/data" -l "$dir/postgres.log" -o "-c listen_addresses='' -c unix_socket_directories='$dir' -c fsync=off" start >/dev/null
"$bin/createdb" --host "$dir" --username lina lina
POSTGRES_USER=lina POSTGRES_DB=lina LINA_APP_PASSWORD=mock \
    PGHOST="$dir" PATH="$bin:$PATH" sh "$root/storage/postgres/initdb/10-lina-store.sh" >/dev/null
owner="host=$dir user=lina dbname=lina"
LINA_STORE_OWNER_DSN=$owner "$target/lina-core" migrate >/dev/null
LINA_STORE_OWNER_DSN=$owner "$target/lina-core" agent set mock --model mock >/dev/null

"$target/lina-mock-magpie" "$script" >"$dir/mock.out" &
mock_pid=$!
magpie=$(listening lina-mock-magpie "$mock_pid" "$dir/mock.out")

secret() { od -An -tx1 -N16 /dev/urandom | tr -d ' \n'; }
token=$(secret)
mkdir "$dir/home"
# Random key so the core's secret masker does not redact ordinary words like "mock".
LINA_STORE_DSN="host=$dir user=lina_app dbname=lina" LINA_STORE_OWNER_DSN=$owner LINA_APP_TOKEN=$token \
    MAGPIE_API_KEY=$(secret) MAGPIE_BASE_URL=$magpie LINA_HOME="$dir/home" \
    "$target/lina-core" serve --listen 127.0.0.1:0 --engine "$engine" >"$dir/core.out" &
core_pid=$!
core="http://$(listening lina-core "$core_pid" "$dir/core.out")"

echo "core:  $core"
echo "token: $token"
echo "agent: mock"
echo "store: $dir"

status=0
if [ $# -gt 0 ]; then
    LINA_CORE_URL=$core LINA_APP_TOKEN=$token LINA_STORE=$dir "$@" || status=$?
else
    wait "$core_pid" || status=$?
    core_pid=
fi
exit "$status"
