"""Merge-queue runs of CI (scripts/ci/classify_changes.py, .github/workflows/ci.yml merge_group).

A queue entry follows its diff, like a pull request.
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


def test_a_plain_docs_entry_starts_no_code_lanes():
    lanes = _lanes(_output(["README.md", "docs/development/ci.md"]))
    assert [lane for lane, on in lanes.items() if on] == []


def test_an_engine_doc_entry_runs_core_and_contract():
    lanes = _lanes(_output(["docs/core/engine.md"]))
    assert sorted(lane for lane, on in lanes.items() if on) == ["contract", "core"]


def test_queue_entry_keeps_path_bound_lanes_from_the_diff():
    lanes = _lanes(_output(["helper/macos/Makefile"]))
    assert lanes["helper"] and lanes["macos"]
    assert not lanes["ci_scripts"] and not lanes["app"]


def test_empty_queue_diff_fails_open():
    lanes = _lanes(_output([]))
    assert not lanes.pop("dev_red_fix")
    assert all(lanes.values())
