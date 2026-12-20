"""Shared platform selection for macOS and Linux arm64 Rust jobs."""

from __future__ import annotations

import io
import re
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

import importlib.util

_REPO = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("classify_changes", _REPO / "scripts" / "ci" / "classify_changes.py")
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)


@pytest.mark.parametrize("changed", [
    "services/helper/unlock/Makefile",
    "crates/lina-core/src/macos.rs",
    ".github/workflows/ci.yml",
    ".github/actions/pinned-ripgrep/action.yml",
    "rust-toolchain.toml",
    "crates/lina-core/src/darwin_path.rs",
    "crates/lina-core/src/launchd_agent.rs",
    "crates/lina-core/src/keychain_store.rs",
])
def test_a_macos_specific_change_runs_the_lane(changed):
    assert _mod.platform_lane([changed])


@pytest.mark.parametrize("changed", [
    "crates/lina-core/src/lib.rs",
    "README.md",
    "storage/postgres/migrations/0001_memory_messages.sql",
    # A workflow the macOS job is not part of cannot change its result.
    ".github/workflows/codex-review-gate.yml",
    ".github/blob-size-allowlist.txt",
    # The app is its own: its names do not start the Rust tests on macOS.
    "app/native/app/src/macos.rs",
])
def test_other_changes_skip_the_lane(changed):
    assert not _mod.platform_lane([changed])


# The node, goals and placement code passes on Linux and can still fail on macOS (#1843), so a pull request that touches
# it runs the lane before it merges, not only the trunk's push after.
@pytest.mark.parametrize("changed", [
    "crates/lina-core/src/goals/run/placement.rs",
    "crates/lina-core/src/goals.rs",
    "crates/lina-core/src/bin/lina-node/upkeep.rs",
    "crates/lina-core/src/serve/node.rs",
    "crates/lina-core/src/nodes/live.rs",
    "crates/lina-core/tests/node_suite/live.rs",
    "crates/lina-core/tests/goals_suite/goals.rs",
    "crates/lina-core/tests/lina_node/mod.rs",
])
def test_a_node_or_goals_change_runs_the_lane(changed):
    assert _mod.platform_lane([changed])


@pytest.mark.parametrize("changed", [
    "crates/lina-core/tests/talk/secrets_file.rs",
    "crates/lina-core/tests/talk/secrets.rs",
    "crates/lina-core/src/model/parts.rs",
    "crates/lina-core/src/tools/skill_view.rs",
    "crates/lina-core/src/memory/pages/history.rs",
    "crates/lina-core/src/serve/oauth.rs",
    "crates/lina-core/src/memory/reembed.rs",
    "crates/lina-core/tests/engine_local/reembed.rs",
])
def test_a_single_path_from_a_missed_queue_entry_runs_macos(changed):
    assert _mod.platform_lane([changed])


@pytest.mark.parametrize("changed", [
    "crates/lina-core/tests/talk/compact.rs",
    "crates/lina-core/src/memory/pages/page.rs",
    "scripts/ci/codex_review_gate.py",
])
def test_other_talk_memory_and_review_changes_still_skip_macos(changed):
    assert not _mod.platform_lane([changed])


def test_the_red_fix_label_and_fail_open_run_the_lane():
    assert _mod.platform_lane(["README.md"], red_fix=True)
    assert _mod.platform_lane([])


@pytest.mark.parametrize("label", ["dev-red-fix", "main-red-fix"])
def test_main_emits_the_lane_from_the_label(monkeypatch, capsys, label):
    monkeypatch.setattr(sys, "stdin", io.StringIO("README.md\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.setattr(_mod, "pull_request_labels", list)
    assert _mod.main() == 0
    assert {"macos=false", "arm64=false"} <= set(capsys.readouterr().out.splitlines())

    monkeypatch.setattr(sys, "stdin", io.StringIO("README.md\n"))
    monkeypatch.setattr(_mod, "pull_request_labels", lambda: [label])
    assert _mod.main() == 0
    assert {"macos=true", "arm64=true"} <= set(capsys.readouterr().out.splitlines())


@pytest.mark.parametrize("lane", ["macos", "arm64"])
def test_ci_gates_the_platform_job_on_an_output_detect_declares(lane):
    """An undeclared ``needs.detect.outputs.<lane>`` reads as "" and skips the job on every PR."""
    yaml = YAML(typ="safe")
    ci = yaml.load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))
    action = yaml.load((_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    job = ci["jobs"][f"rust-{lane}"]
    assert "detect" in job["needs"]
    assert set(re.findall(r"needs\.detect\.outputs\.(\w+)", job["if"])) == {lane, "tested", "dev_red_fix"}
    assert {lane, "tested", "dev_red_fix"} <= set(ci["jobs"]["detect"]["outputs"])
    assert {lane, "dev_red_fix"} <= set(action["outputs"])
