"""Merge-queue runs of CI (scripts/ci/classify_changes.py, .github/workflows/ci.yml merge_group).

A queue entry follows its diff, like a pull request, and runs the full suite when the Python
lane is on.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[2]
_CLASSIFIER = _REPO / "scripts" / "ci" / "classify_changes.py"


def _output(paths: list[str]) -> list[str]:
    env = {k: v for k, v in os.environ.items() if k not in ("GITHUB_OUTPUT", "GITHUB_EVENT_PATH")}
    env["EVENT_NAME"] = "merge_group"
    out = subprocess.run([sys.executable, str(_CLASSIFIER)], input="\n".join(paths) + "\n",
                         capture_output=True, text=True, env=env, cwd=_REPO, check=True, timeout=120)
    return out.stdout.splitlines()


def _lanes(lines: list[str]) -> dict[str, bool]:
    return {k: v == "true" for k, v in (line.split("=", 1) for line in lines if "=" in line)}


def test_a_docs_entry_skips_the_python_suite():
    lanes = _lanes(_output(["README.md"]))
    # The Rust tests on Linux run for every change outside app/; nothing else starts.
    assert [lane for lane, on in lanes.items() if on] == ["core"]


def test_a_python_entry_runs_the_full_suite():
    lines = _output(["gateway/run.py"])
    assert _lanes(lines)["python"]
    # An empty head_diff makes every shard run the full suite.
    assert lines[lines.index("head_diff<<HEAD_DIFF_END") + 1] == "HEAD_DIFF_END"


def test_a_queue_entry_starts_the_parity_tests_only_for_a_diff_that_selects_them():
    assert _lanes(_output(["tui_gateway/server.py"]))["parity"]
    assert not _lanes(_output(["cron/jobs.py"]))["parity"]


def test_queue_entry_keeps_path_bound_lanes_from_the_diff():
    lanes = _lanes(_output(["helper/macos/Makefile"]))
    assert lanes["helper"] and lanes["macos"] and lanes["macos_python"]
    assert not lanes["uv_lock"] and not lanes["ci_scripts"]


def test_empty_queue_diff_fails_open():
    assert all(_lanes(_output([])).values())
