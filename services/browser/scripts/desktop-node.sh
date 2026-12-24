#!/usr/bin/env bash
# Runs a command in the hardened browser host container with the fixture apps installed (Docker needed).
#   desktop-node.sh check                      type-check services/browser
#   desktop-node.sh run <node args...>         e.g. run scripts/desktop-direct.ts /opt/desktop-apps/bin
# Run from the repository root. The container has no host X11 socket, no /dev/uinput, no secret.
set -eu
mode="$1"; shift
cd "${SLOT_COPY:-$PWD}"
root="$PWD"
if [ "$mode" = check ]; then
  docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$root:$root" -w "$root/services/browser" lina-slot-build \
    bash -c 'npm ci --no-audit --no-fund >/dev/null && npx tsc --noEmit -p . && echo "tsc ok"'
  exit
fi
SEC="${SECCOMP:-$HOME/work/tmp/seccomp-playwright-1.64.1.json}"
[ -s "$SEC" ] || curl -fsSL -o "$SEC" https://raw.githubusercontent.com/microsoft/playwright/v1.64.1/utils/docker/seccomp_profile.json
docker build -q -t lina-browser-host:1079 services/browser >/dev/null
docker build -q -t lina-browser-host:desktop-apps -f services/browser/test/desktop-apps/Dockerfile --build-arg HOST=lina-browser-host:1079 services/browser >/dev/null
NAME="lina-desktop-$$"
trap 'docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
docker run -d --init --name "$NAME" --user 1000:1000 -e HOME=/tmp --cap-drop=ALL --cap-add=SYS_CHROOT --security-opt "seccomp=$SEC" \
  --read-only --tmpfs /tmp:rw,size=1g --memory 3g --pids-limit 1024 \
  -v "$root/services/browser/scripts:/app/scripts:ro" -v "$root/tests/browser:/tests/browser:ro" --entrypoint sleep lina-browser-host:desktop-apps 3600 >/dev/null
echo "seccomp profile: $SEC sha256 $(sha256sum "$SEC" | cut -c1-16)"
docker inspect -f 'user={{.Config.User}} capadd={{.HostConfig.CapAdd}} capdrop={{.HostConfig.CapDrop}} readonly={{.HostConfig.ReadonlyRootfs}} seccomp-opts={{len .HostConfig.SecurityOpt}} mem={{.HostConfig.Memory}} pids={{.HostConfig.PidsLimit}} tmpfs={{.HostConfig.Tmpfs}} privileged={{.HostConfig.Privileged}} devices={{.HostConfig.Devices}} binds={{.HostConfig.Binds}}' "$NAME"
echo "processes at container start:"; docker exec "$NAME" ps -eo pid,args | cut -c1-100
docker exec -w /app -e SEED="${SEED:-1}" -e REPEAT="${REPEAT:-1}" "$NAME" node "$@"
rc=$?
echo "processes at container end:"; docker exec "$NAME" ps -eo pid,args | cut -c1-100
exit $rc
