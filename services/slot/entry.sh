#!/bin/sh
# Entry point of the slot image. A run under a user id the image does not know gets a passwd entry, a home it can
# write, and a cargo home there, since the image's cargo home belongs to root.
set -eu
if ! getent passwd "$(id -u)" >/dev/null; then
    case ${HOME:-/} in /) HOME=/tmp/home ;; esac
    echo "lina:x:$(id -u):$(id -g)::$HOME:/bin/bash" >>/etc/passwd
fi
case ${HOME:-/} in /) HOME=/tmp/home ;; esac
mkdir -p "$HOME"
export HOME
if [ -n "${CARGO_HOME:-}" ] && [ ! -w "$CARGO_HOME" ]; then export CARGO_HOME="$HOME/.cargo"; fi
exec "$@"
