"""Shared payload launcher rendering; all paths are supplied by the assembler."""
from __future__ import annotations

from pathlib import Path


def posix_launcher(name: str, entry: str, *, python: str, repo: str, site: str, target: str) -> str:
    import shlex

    def shell_path(value: str) -> str:
        return shlex.quote(value) if Path(value).is_absolute() else '"$root"/' + shlex.quote(value)

    module, func = entry.split(":", 1)
    code = (
        f"import os, site, sys; sys.argv[0]={name!r}; "
        "site.addsitedir(os.environ['HERMES_SITE']); "
        f"from {module} import {func}; sys.exit({func}())"
    )
    return f'''#!/usr/bin/env bash
set -eu
self="$0"
while [ -L "$self" ]; do
    target="$(readlink "$self")"
    case "$target" in
        /*) self="$target" ;;
        *) self="$(dirname "$self")/$target" ;;
    esac
done
root="$(cd "$(dirname "$self")/.." && pwd)"
PYTHON={shell_path(python)}
REPO={shell_path(repo)}
SITE={shell_path(site)}
[ -x "$PYTHON" ] || {{ printf '%s\\n' 'Bundled interpreter missing; reinstall Hermes.' >&2; exit 2; }}
unset PYTHONPATH PYTHONHOME
export PYTHONPATH="$REPO:$SITE"
# PYTHONPATH cannot process .pth files (only site.addsitedir() can), and
# the venv's .pth files are load-bearing. The -c bootstrap below runs
# addsitedir() on it.
export HERMES_SITE="$SITE"
export PYTHONPYCACHEPREFIX="${{PYTHONPYCACHEPREFIX:-${{XDG_CACHE_HOME:-$HOME/.cache}}/hermes-pycache}}"
exec "$PYTHON" -P -c {shlex.quote(code)} "$@"
'''


def write_launchers(root: Path, entries: dict[str, str], *, python: str,
                    repo: str, site: str, target: str, bin_dir: str = "bin") -> dict[str, str]:
    """Mint only declared commands; the caller owns completion publication."""
    bindir = root / bin_dir
    bindir.mkdir(parents=True, exist_ok=True)
    for name, entry in entries.items():
        script = posix_launcher(name, entry, python=python, repo=repo, site=site, target=target)
        output = bindir / name
        output.write_text(script, encoding="utf-8")
        output.chmod(0o755)
    commands = {name: f"{bin_dir}/{name}" for name in entries}
    for command in commands.values():
        if not (root / command).is_file():
            raise FileNotFoundError(f"payload launcher missing: {command}")
    return commands
