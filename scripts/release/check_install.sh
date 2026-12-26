#!/usr/bin/env bash
# check_install.sh <folder with the archives and SHA256SUMS> <lina-mock-magpie binary> [previous release folder]
#
# Proves the one command on a clean machine: starts a throwaway systemd container with its own Docker, makes a plain
# user, starts the mock gateway, runs install.sh as that user from the archive for this machine's architecture, and
# asserts that
#   - the first run asks nothing, prints the mock's answer and ends with how to register the owner's device, the
#     unit is active, /app/ answers 200 with HTML, the core has made the Desk's inbox repository and no backup is taken;
#   - a second run exits 0 and says nothing changed, and the env file, the store container, the unit's start time
#     and the number of turns are the same;
#   - a serve flag the person put in the env file reaches the core and is still there after another run;
#   - on the same machine with that install removed, the previous release upgrades to this one with a backup first, and
#     the printed restore command goes back to it (check_upgrade.sh).
# The previous release's folder holds its archive for this machine and its SHA256SUMS, as published.
# Without that folder, look up the predecessor with gh and jq on the build host.
# Only a confirmed first release runs the clean install checks alone.
# LINA_CHECK_NAME names the container, volume and image (default lina-install-check).
set -euo pipefail

if (($# != 2 && $# != 3)); then
    echo "usage: check_install.sh <folder with the archives and SHA256SUMS> <lina-mock-magpie binary> [previous release folder]" >&2
    exit 2
fi
archives=$(cd "$1" && pwd)
mock=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

case $(uname -m) in
x86_64) arch=x86_64 ;;
aarch64 | arm64) arch=arm64 ;;
*) echo "check_install: no archive for $(uname -m)" >&2; exit 2 ;;
esac
shopt -s nullglob
found=("$archives"/lina-server-*-linux-"$arch".tar.gz)
shopt -u nullglob
((${#found[@]} == 1)) || { echo "check_install: $archives must hold one lina-server-*-linux-$arch.tar.gz" >&2; exit 2; }
[[ -f $archives/SHA256SUMS ]] || { echo "check_install: $archives has no SHA256SUMS" >&2; exit 2; }

name=${LINA_CHECK_NAME:-lina-install-check}
answer="Hello from the install check's mock gateway."
key=$(od -An -tx1 -N16 /dev/urandom | tr -d ' \n')
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if (($# == 3)); then
    previous=$(cd "$3" && pwd)
else
    version=${found[0]##*/lina-server-}
    version=${version%-linux-"$arch".tar.gz}
    tag=$(bash "$here/previous_release.sh" --github "v$version")
    previous=
    if [[ -n $tag ]]; then
        previous="$tmp/previous"
        gh release download "$tag" --repo "$GITHUB_REPOSITORY" --dir "$previous" \
            --pattern "lina-server-${tag#v}-linux-$arch.tar.gz" --pattern SHA256SUMS
    fi
fi
ready=0

# The user's own systemd session: the container has no login, so name its runtime folder.
uid=
as_user() {
    docker exec -u lina -e XDG_RUNTIME_DIR="/run/user/$uid" -e MAGPIE_API_KEY="$key" "$name" "$@"
}

diagnose() {
    echo "--- installer output, first run" >&2
    cat "$tmp/first.out" >&2 2>/dev/null || true
    echo "--- installer output, second run" >&2
    cat "$tmp/second.out" >&2 2>/dev/null || true
    echo "--- installer output, third run" >&2
    cat "$tmp/third.out" >&2 2>/dev/null || true
    ((ready)) || { docker logs --tail 50 "$name" >&2 || true; return 0; }
    echo "--- systemctl --user status lina-server" >&2
    as_user systemctl --user status lina-server --no-pager >&2 || true
    echo "--- journalctl --user -u lina-server" >&2
    as_user journalctl --user -u lina-server -n 80 --no-pager >&2 || true
    echo "--- docker compose logs" >&2
    as_user docker compose --env-file /home/lina/lina-server/env -f /home/lina/lina-server/store/compose.yaml logs --tail 80 >&2 || true
}

cleanup() {
    local status=$?
    trap - EXIT
    ((status == 0)) || diagnose
    docker rm -f "$name" >/dev/null 2>&1 || true
    docker volume rm "$name-docker" >/dev/null 2>&1 || true
    docker rmi "$name" >/dev/null 2>&1 || true
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT

fail() {
    echo "check_install: FAILED: $*" >&2
    exit 1
}

expect() {
    echo "ok: $1"
}

# --- the clean machine ---------------------------------------------------------------------------------------

docker build -q -t "$name" - <"$here/clean-machine.Dockerfile" >/dev/null
docker volume create "$name-docker" >/dev/null
docker run -d --name "$name" --privileged --tmpfs /run --tmpfs /run/lock --tmpfs /tmp \
    -v "$name-docker":/var/lib/docker "$name" >/dev/null
ready=1
uid=$(docker exec "$name" id -u lina)

for _ in $(seq 120); do
    docker exec "$name" docker info >/dev/null 2>&1 &&
        as_user systemctl --user show-environment >/dev/null 2>&1 && break
    sleep 1
done
as_user docker info >/dev/null 2>&1 || fail "the clean machine did not come up (docker or the user's systemd session)"
as_user systemctl --user show-environment >/dev/null 2>&1 || fail "the clean machine has no systemd user session"

# --- inputs from the build, as a person would have them -------------------------------------------------------

docker exec "$name" mkdir -p /check
mkdir "$tmp/check"
cp "$archives/SHA256SUMS" "${found[0]}" "$mock" "$here/check_install.mock.json" "$tmp/check/"
tar -xzf "${found[0]}" -C "$tmp/check" --strip-components=1 --wildcards '*/install.sh'
cp "$here/check_upgrade.sh" "$tmp/check/"
docker cp "$tmp/check/." "$name:/check"
docker exec "$name" chmod -R a+rX /check
docker exec "$name" chmod a+x /check/"$(basename "$mock")"

docker exec -d -u lina "$name" bash -c "exec /check/$(basename "$mock") /check/check_install.mock.json >/tmp/mock.out 2>&1"
for _ in $(seq 30); do
    gateway=$(docker exec "$name" sed -n 's/^lina-mock-magpie: listening on //p' /tmp/mock.out)
    [[ -n $gateway ]] && break
    sleep 1
done
[[ -n ${gateway:-} ]] || fail "the mock gateway did not start"

# --- the checks ------------------------------------------------------------------------------------------------

# install.sh arrives on stdin, as it does when piped from the README command.
install() {
    docker exec -i -u lina -e XDG_RUNTIME_DIR="/run/user/$uid" -e MAGPIE_API_KEY="$key" "$name" bash -s -- --from /check --gateway "$gateway" --model mock/mock --name Tester <"$tmp/check/install.sh"
}

core=http://127.0.0.1:8642
turns() {
    # shellcheck disable=SC2016 # the user's shell expands the token
    as_user bash -c 'token=$(sed -n "s/^LINA_APP_TOKEN=//p" ~/lina-server/env) && curl -s -H "X-Lina-Token: $token" '"$core"'/api/lina/agents/lina/talk | grep -o "\"role\":\"user\"" | wc -l'
}
state() {
    {
        as_user sha256sum /home/lina/lina-server/env
        as_user docker compose --env-file /home/lina/lina-server/env -f /home/lina/lina-server/store/compose.yaml ps -q db
        as_user systemctl --user show lina-server -p ActiveEnterTimestampMonotonic
        turns
    } 2>&1
}

install >"$tmp/first.out" 2>&1 || fail "the first run exited with $?"
cat "$tmp/first.out"
grep -qF "$answer" "$tmp/first.out" || fail "the first run does not print the mock's answer"
expect "first run exits 0 and prints the mock's answer"
[[ $(tail -n 1 "$tmp/first.out") == "Register your device: set LINA_SERVE_FLAGS=--owner-login "* ]] || fail "the first run does not end with how to register the owner's device"
expect "first run ends with how to register the owner's device"
[[ $(as_user systemctl --user is-active lina-server) == active ]] || fail "the unit is not active"
expect "lina-server.service is active"
page=$(as_user curl -s -o /dev/null -w '%{http_code} %{content_type}' $core/app/)
[[ $page == "200 text/html"* ]] || fail "/app/ answered '$page'"
expect "/app/ answers $page"
as_user test -d /home/lina/lina-server/repos/inbox.git || fail "the core did not make the Desk's inbox repository"
expect "the core made the Desk's inbox repository"
as_user test ! -e /home/lina/lina-server/backups || fail "a clean install, with nothing to back up, took a backup"
expect "a clean install takes no backup"

before=$(state)
echo "state before the second run:"
echo "    ${before//$'\n'/$'\n'    }"
install >"$tmp/second.out" 2>&1 || fail "the second run exited with $?"
cat "$tmp/second.out"
grep -q '^Nothing changed' "$tmp/second.out" || fail "the second run does not say nothing changed"
expect "second run exits 0 and says nothing changed"
after=$(state)
[[ $before == "$after" ]] || fail "the second run changed state: $(diff <(echo "$before") <(echo "$after") || true)"
expect "env hash, store container, unit start time and turns are the same"

# The person's own serve flags live in the env file, which a run never rewrites.
serving() {
    # shellcheck disable=SC2016 # the user's shell expands the process id
    as_user bash -c 'tr "\0" " " </proc/$(systemctl --user show -p MainPID --value lina-server)/cmdline'
}
as_user sed -i 's/^LINA_SERVE_FLAGS=.*/LINA_SERVE_FLAGS=--goal-driver off/' /home/lina/lina-server/env
as_user systemctl --user restart lina-server
install >"$tmp/third.out" 2>&1 || fail "the run after a serve flag was set exited with $?"
cat "$tmp/third.out"
grep -q '^Nothing changed' "$tmp/third.out" || fail "the run after a serve flag was set does not say nothing changed"
[[ $(serving) == *"--goal-driver off"* ]] || fail "the core does not run with the flag from the env file: $(serving)"
expect "a serve flag in the env file reaches the core and survives another run"

# --- the upgrade from the previous release ----------------------------------------------------------------------

if [[ -z $previous ]]; then
    echo "check_install: skipping upgrade for v$version because GitHub lists no earlier published release"
    echo "check_install: passed for lina-server-*-linux-$arch"
    exit 0
fi
docker cp "$previous" "$name:/previous"
docker exec "$name" chmod -R a+rX /previous
as_user systemctl --user disable --now --quiet lina-server
as_user docker compose --env-file /home/lina/lina-server/env -f /home/lina/lina-server/store/compose.yaml down --volumes --timeout 30 >/dev/null 2>&1
as_user rm -r /home/lina/lina-server /home/lina/.config/systemd/user/lina-server.service
as_user bash /check/check_upgrade.sh /previous /check "$gateway" || fail "the upgrade from the previous release"
echo "check_install: passed for lina-server-*-linux-$arch"
