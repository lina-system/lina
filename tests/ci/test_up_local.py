"""scripts/dev/up-local.sh builds the programs side by side and runs the core on the config."""

import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/dev/up-local.sh"

CARGO = """#!/bin/sh
echo "$@" >> "$CALLS"
while [ $# -gt 0 ]; do
  case $1 in
    -p) package=$2; [ "$2" = psys-tools ] && package=psyche-worker; made="$made $package"; shift ;;
    --target-dir) target=$2; shift ;;
  esac
  shift
done
mkdir -p "$target/release"
for name in $made; do
  printf '#!/bin/sh\\ncd "$(dirname "$0")" && ls agents/product/product.yaml psyche-worker lina-telegram && echo "$@"\\n' > "$target/release/$name"
  chmod +x "$target/release/$name"
done
"""


def run(tmp_path: Path, *args: str) -> tuple[subprocess.CompletedProcess[str], str]:
    tools = tmp_path / "tools"
    tools.mkdir(exist_ok=True)
    cargo = tools / "cargo"
    cargo.write_text(CARGO)
    cargo.chmod(0o755)
    calls = tmp_path / "calls"
    env = {
        **os.environ,
        "PATH": f"{tools}:{os.environ['PATH']}",
        "HOME": str(tmp_path),
        "CALLS": str(calls),
        "CARGO_TARGET_DIR": str(tmp_path / "target"),
    }
    done = subprocess.run([SCRIPT, *args], env=env, capture_output=True, text=True, check=False)
    return done, calls.read_text() if calls.exists() else ""


def test_the_core_runs_beside_the_locked_worker(tmp_path: Path) -> None:
    config = tmp_path / "my lina.conf"
    config.write_text("")
    done, calls = run(tmp_path, str(config))
    assert done.returncode == 0, done.stderr
    assert done.stdout.splitlines()[-1] == f"up --config {config}"
    assert all("--locked" in call for call in calls.splitlines())
    # Again, over what is there already.
    assert run(tmp_path, str(config))[0].returncode == 0


def test_a_missing_config_is_named_before_anything_is_built(tmp_path: Path) -> None:
    done, calls = run(tmp_path)
    assert done.returncode == 2
    assert "one-mac.md" in done.stderr
    assert calls == ""
