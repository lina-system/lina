"""Merge-queue runs of CI (scripts/ci/classify_changes.py, .github/workflows/ci.yml merge_group).

A queue entry runs the Python suite whatever the diff says. The macos lane follows the
diff, like helper and the other path-bound lanes. docs/delivery.md, step 7.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_CLASSIFIER = _REPO / "scripts" / "ci" / "classify_changes.py"


def _run(event: str, paths: list[str]) -> dict[str, bool]:
    env = {k: v for k, v in os.environ.items() if k not in ("GITHUB_OUTPUT", "GITHUB_EVENT_PATH")}
    env["EVENT_NAME"] = event
    out = subprocess.run([sys.executable, str(_CLASSIFIER)], input="\n".join(paths) + "\n",
                         capture_output=True, text=True, env=env, cwd=_REPO, check=True, timeout=120)
    return {k: v == "true" for k, v in (line.split("=", 1) for line in out.stdout.splitlines() if "=" in line)}


@pytest.mark.parametrize("paths", [["README.md"], ["docs/ci.md"], ["gateway/run.py"]])
def test_queue_entry_runs_the_python_suite(paths):
    lanes = _run("merge_group", paths)
    assert lanes["python"] and lanes["python_prod"]
    assert not lanes["macos"]


def test_queue_entry_keeps_path_bound_lanes_from_the_diff():
    docs = _run("merge_group", ["README.md"])
    assert not docs["helper"] and not docs["uv_lock"] and not docs["macos"]
    changed = _run("merge_group", ["helper/macos/Makefile"])
    assert changed["helper"] and changed["macos"]


def test_pull_request_of_the_same_diff_stays_narrow():
    lanes = _run("pull_request_replay", ["README.md"])
    assert not lanes["python"] and not lanes["macos"]


def test_empty_queue_diff_fails_open():
    assert all(_run("merge_group", []).values())
