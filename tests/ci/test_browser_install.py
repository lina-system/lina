"""A browser installation that stalls is ended and tried again, and three stalls are a named failure (lina#2896).

Runs the install steps of ci.yml with stand-ins for ``sudo`` and ``npx``; nothing on the host is changed.
"""
from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

ROOT = Path(__file__).resolve().parents[2]
JOBS = YAML(typ="base").load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
STEPS = {
    f"{name}: {step['name']}": step["run"]
    for name, job in JOBS.items()
    for step in job.get("steps", [])
    if isinstance(step, dict) and "browser-apt.sh" in step.get("run", "") and "playwright" in step["run"]
}
SUDO = """#!/bin/bash
[[ "$1" != env ]] || exec "$@"
"""
NPX = """#!/bin/bash
echo "$*" >> "$CALLS"
[[ "$2" != "$STALLING" || "$(grep -c " $2 " "$CALLS")" -gt "$STALLS" ]] || exec sleep 60
"""


def _install(run: str, stalling: str, stalls: int, tmp_path: Path) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    tools = tmp_path / "bin"
    tools.mkdir()
    for name, text in {"sudo": SUDO, "npx": NPX, "npm": "#!/bin/bash\n"}.items():
        (tools / name).write_text(text, encoding="utf-8")
        (tools / name).chmod(0o755)
    calls = tmp_path / "calls"
    env = {**os.environ, "PATH": f"{tools}:{os.environ['PATH']}", "GITHUB_WORKSPACE": str(ROOT), "CALLS": str(calls),
           "STALLING": stalling, "STALLS": str(stalls), "BROWSER_INSTALL_SECONDS": "2"}
    done = subprocess.run(["bash", "-e", "-c", run], env=env, capture_output=True, text=True, timeout=30, check=False)
    return done, calls.read_text(encoding="utf-8").splitlines()


@pytest.mark.parametrize("stalling", ["install-deps", "install"])
@pytest.mark.parametrize("step", STEPS)
def test_a_stall_is_ended_and_tried_again(step, stalling, tmp_path):
    done, calls = _install(STEPS[step], stalling, 1, tmp_path)
    assert done.returncode == 0, done.stdout + done.stderr
    assert "::error::" not in done.stdout
    deps, browsers = calls[0], calls[0].replace("install-deps", "install")
    assert calls == ([deps, deps, browsers] if stalling == "install-deps" else [deps, browsers, deps, browsers])


@pytest.mark.parametrize("step", STEPS)
def test_three_stalls_fail_with_the_reason(step, tmp_path):
    done, calls = _install(STEPS[step], "install", 99, tmp_path)
    assert done.returncode != 0
    assert "::error::Browser installation failed" in done.stdout
    assert len(calls) == 6
