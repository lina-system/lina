"""Merge-queue runs of CI (scripts/ci/classify_changes.py, .github/workflows/ci.yml merge_group).

A queue entry follows its diff, like a pull request.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest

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
    lanes = _lanes(_output(["services/helper/Makefile"]))
    assert lanes["helper"] and lanes["macos"]
    assert not lanes["ci_scripts"] and not lanes["app"]


def test_empty_queue_diff_fails_open():
    lanes = _lanes(_output([]))
    assert not lanes.pop("dev_red_fix")
    assert all(lanes.values())


@pytest.mark.parametrize("path", [
    "crates/lina-core/src/bin/lina-node/probe.rs",
    "crates/lina-core/src/goals/check.rs",
    "crates/lina-core/src/serve/oauth.rs",
    "crates/lina-core/src/wire/worker.rs",
    "crates/lina-core/tests/engine_local/precheck.rs",
    "crates/lina-core/src/locale.rs",
    "crates/lina-core/src/platform/linux.rs",
    "rust-toolchain.toml",
    "Cargo.lock",
    "agent-runtime/crates/natives/src/rawproc.rs",
    "agent-runtime/packages/coding-agent/src/subprocess/worker-runtime.ts",
    "agent-runtime/packages/coding-agent/package.json",
    "agent-runtime/lina/build.ts",
])
def test_one_platform_risk_selects_both_rust_jobs(path):
    lanes = _lanes(_output([path]))
    assert lanes["macos"] and lanes["arm64"]


def test_ordinary_changes_leave_both_platform_jobs_off():
    lanes = _lanes(_output(["docs/core/pages.md", "agent-runtime/lina/entry.ts", "app/native/app/src/macos.rs"]))
    assert not lanes["macos"] and not lanes["arm64"]
