#!/usr/bin/env bash
ms_list=/etc/apt/sources.list.d/microsoft-prod.list
if [[ -f "$ms_list" ]]; then
  [[ ! -e "$ms_list.disabled" && ! -L "$ms_list.disabled" ]] || exit 1
  sudo mv "$ms_list" "$ms_list.disabled"
  trap 'sudo mv "$ms_list.disabled" "$ms_list"' EXIT
fi

# install_browsers <playwright command> <browser>...
# apt moves to its next mirror only when a connection goes silent, so a mirror that trickles held the step until the job's
# own limit (lina#2896). Each part of a try has a limit; apt keeps finished packages, so the next try goes on from there.
install_browsers() {
  local cli=$1 limit=${BROWSER_INSTALL_SECONDS:-120} mirrors=/etc/apt/apt-mirrors.txt try code
  shift
  for try in 1 2 3; do
    # The limit runs as root: a user's signal does not reach apt under sudo.
    if sudo env "PATH=$PATH" timeout -k 10 "$limit" npx "$cli" install-deps "$@" &&
      timeout -k 10 "$limit" npx "$cli" install "$@"; then
      return 0
    else
      code=$?
    fi
    echo "::warning::Browser installation: try $try of 3 ended with exit $code (124 or 137: over $limit s)"
    # The limit can end dpkg halfway, and apt may hold its lock a moment longer.
    sudo timeout 30 sh -c 'until dpkg --configure -a; do sleep 1; done' || true
    # The runner's list names the mirror it asks first with priority 1.
    [[ ! -f "$mirrors" ]] || sudo sed -i '/priority:1$/d' "$mirrors"
    # apt installs nothing more while a package is half unpacked or lacks one it needs.
    sudo timeout -k 10 60 apt-get install -y --fix-broken --no-install-recommends || true
  done
  echo "::error::Browser installation failed: 3 tries, the last ended with exit $code (124 or 137: over $limit s)"
  return 1
}
