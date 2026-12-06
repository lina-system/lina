"""Tests for scripts/ci/classify_changes.py.

Check some common patterns of file modifications and the CI lanes they should run.
We should always fail open. We may run a lane we didn't need, never skip one a
change could have broken.
"""

from __future__ import annotations

import importlib.util
import io
import json
import subprocess
import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[2]
_PATH = _REPO / "scripts" / "ci" / "classify_changes.py"
_spec = importlib.util.spec_from_file_location("classify_changes", _PATH)
if _spec is None or _spec.loader is None:
    raise ImportError("Failed to load classify_changes.py")
_mod = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_mod)
classify = _mod.classify
pull_request_changed_files = _mod.pull_request_changed_files
pull_request_labels = _mod.pull_request_labels
main = _mod.main

LANES = ("python", "scan", "deps", "uv_lock", "helper", "macos", "macos_python", "ci_scripts", "core", "app",
         "parity")


def _lanes(*on: str) -> dict[str, bool]:
    """The lanes named, plus ``core``: the Rust tests on Linux run for every path outside app/."""
    assert set(on) <= set(LANES)
    return {lane: lane in on or lane == "core" for lane in LANES}


EVERY = _lanes(*LANES)
# A .github/ file: its checks and the CI script tests run; the Python suite follows the path.
# macos_python is main()'s to decide.
GITHUB = ("scan", "deps", "uv_lock", "helper", "macos", "ci_scripts", "app")

CASES = {
    "root JS tests → python": (["tests-js/product-builders.test.mjs"], _lanes("python")),
    "docs-only → nothing": (["README.md", "docs/guide.md"], _lanes()),
    "python source → python": (["run_agent.py"], _lanes("python", "scan")),
    "dep manifest → python + deps": (["pyproject.toml"], _lanes("python", "scan", "deps", "uv_lock")),
    "uv.lock → python": (["uv.lock"], _lanes("python", "uv_lock")),
    "ts package → nothing": (["apps/desktop/src/app.tsx"], _lanes()),
    "ui-tui → nothing": (["ui-tui/src/entry.ts"], _lanes()),
    "root lockfile → not python": (["package-lock.json"], _lanes()),
    "website config → nothing": (["website/docusaurus.config.ts"], _lanes()),
    # Cross-language contract file under apps/: the pytest that pins it against
    # the Python side must run even when nothing else in the PR is Python.
    "desktop card-tool names → python": (["apps/desktop/src/lib/tool-render-class.ts"], _lanes("python")),
    # The published CIMD document is asserted about by the Python suite.
    "cimd document → python": (["website/static/oauth/client-metadata.json"], _lanes("python")),
    # A new docs page must reach llms.txt, and the generator that puts it there
    # has its own tests. Skipping Python on either is how the index drifted to
    # 53% coverage while every PR stayed green.
    "docs page → python": (["website/docs/user-guide/bot-mode.md"], _lanes("python")),
    "docs generator → python": (["website/scripts/generate-llms-txt.py"], _lanes("python", "scan")),
    # SKILL.md reads like docs, but the skill-doc tests read skills/.
    "skill md → python": (["skills/github/SKILL.md"], _lanes("python")),
    "dockerfile → nothing": (["Dockerfile"], _lanes()),
    # Only the flake reads these. No Python test opens them.
    "nix module → nothing": (["nix/homeManagerModules.nix"], _lanes()),
    "flake.lock → nothing": (["flake.lock"], _lanes()),
    "nix + python → python": (["nix/checks.nix", "agent/x.py"], _lanes("python", "scan")),
    # The Rust core and its config are cargo's alone.
    "rust core → nothing": (["crates/lina-core/src/lib.rs", "Cargo.lock", "rust-toolchain.toml"], _lanes()),
    "crate data file → nothing": (["crates/lina-core/fixtures/frame.json"], _lanes()),
    "rust outside crates → nothing": (["tools/native/src/lib.rs", "tools/native/Cargo.toml", "deny.toml"], _lanes()),
    "rust + python → python": (["crates/lina-core/src/lib.rs", "agent/x.py"], _lanes("python", "scan")),
    # The store is the Rust core's: its tests check the migrations.
    "store migration → nothing": (["services/store/migrations/0001_memory_messages.sql"], _lanes()),
    "store + python → python": (
        ["services/store/migrations/0001_memory_messages.sql", "agent/x.py"], _lanes("python", "scan")),
    # Unknown top-level file keeps Python on rather than risk a silent skip.
    "unknown toplevel → python": (["Makefile"], _lanes("python")),
    "mixed docs+python → python": (["README.md", "agent/x.py"], _lanes("python", "scan")),
    "tests-only → python": (["tests/agent/test_foo.py"], _lanes("python", "scan")),
    "conftest → python": (["tests/conftest.py"], _lanes("python", "scan")),
    ".pth file → scan": (["evil.pth"], _lanes("python", "scan")),
    "setup.py → scan": (["setup.py"], _lanes("python", "scan")),
    "mcp catalog manifest → python only": (["optional-mcps/foo/manifest.yaml"], _lanes("python")),
    "LINA Helper source → helper": (
        ["helper/macos/app/Sources/HelperApp/main.swift"], _lanes("python", "helper")),
    "LINA Helper Linux checks → not helper": (
        ["tests/helper/test_macos_portable_checks.py"], _lanes("python", "scan")),
    "CI script → python + ci_scripts": (["scripts/ci/classify_changes.py"], _lanes("python", "scan", "ci_scripts")),
    "CI test → python + ci_scripts": (["tests/ci/test_macos_lane.py"], _lanes("python", "scan", "ci_scripts")),
    "review gate → ci_scripts": (["hermes_cli/codex_review_gate.py"], _lanes("python", "scan", "ci_scripts")),
    "other workflow → not python": ([".github/workflows/lcm-x.yml"], _lanes(*GITHUB)),
    "other .github data → not python": ([".github/lcm-x-known-failures.txt"], _lanes(*GITHUB)),
    "ci.yml → python": ([".github/workflows/ci.yml"], _lanes("python", *GITHUB)),
    "composite action → python": ([".github/actions/retry/action.yml"], _lanes("python", *GITHUB)),
    # Fail open: empty / blank diffs run everything.
    # The app is its own: no core lane, whatever a path under it is called.
    "app → app alone": (["app/src/app.tsx", "app/native/app/src/macos.rs"], _lanes("app") | {"core": False}),
    "API schema → app too": (["docs/api/work-client.yaml"], _lanes("app")),
    "empty diff → all": ([], EVERY),
    "blank lines → all": (["", "  "], EVERY),
}


@pytest.mark.parametrize("files,expected", CASES.values(), ids=CASES.keys())
def test_classify(files, expected):
    assert classify(files) == expected


def _main_output(monkeypatch, capsys, paths: list[str]) -> list[str]:
    """main() on a pull request diff with no labels: the lines it prints."""
    monkeypatch.setattr(_mod, "pull_request_labels", list)
    monkeypatch.setattr(sys, "stdin", io.StringIO("".join(f"{p}\n" for p in paths)))
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    assert main() == 0
    return capsys.readouterr().out.splitlines()


@pytest.mark.parametrize("paths,python,macos_python,ci_scripts", [
    (["crates/lina-core/src/lib.rs", "Cargo.lock", "rust-toolchain.toml"], "false", "false", "false"),
    (["services/store/migrations/0004_work.sql", "services/store/compose.yaml"], "false", "false", "false"),
    ([".github/workflows/lcm-x.yml"], "false", "false", "true"),
    ([".github/workflows/ci.yml"], "true", "true", "true"),
], ids=["rust-only", "store-only", "other-workflow", "ci-yml"])
def test_main_starts_each_suite_for_its_own_files(monkeypatch, capsys, paths, python, macos_python, ci_scripts):
    out = _main_output(monkeypatch, capsys, paths)
    assert f"python={python}" in out
    assert f"macos_python={macos_python}" in out
    assert f"ci_scripts={ci_scripts}" in out


@pytest.mark.parametrize("paths,parity", [
    (["crates/lina-store-reader/src/main.rs"], "true"),
    (["tui_gateway/server.py"], "true"),
    (["cron/jobs.py"], "false"),
    (["crates/lina-core/src/lib.rs", "services/store/migrations/0004_work.sql", "docs/api/runner.yaml"], "false"),
    ([".github/workflows/ci.yml", "scripts/run_tests.sh", "pyproject.toml"], "false"),
], ids=["its-crate", "selects-its-tests", "selects-none-of-its-tests", "core-store-runner", "full-suite-paths"])
def test_main_starts_the_parity_tests_for_their_crates_and_for_a_diff_that_selects_them(
        monkeypatch, capsys, paths, parity):
    assert f"parity={parity}" in _main_output(monkeypatch, capsys, paths)


def test_a_compiler_bump_alone_still_runs_rust_on_macos(monkeypatch, capsys):
    """rust-toolchain.toml is the only place a compiler bump touches (#1552)."""
    assert "macos=true" in _main_output(monkeypatch, capsys, ["rust-toolchain.toml"])


@pytest.mark.parametrize("paths,core,app", [
    (["app/src/screens/talk.tsx", "app/native/app/src/macos.rs", "app/package-lock.json"], "false", "true"),
    (["crates/lina-core/src/lib.rs"], "true", "false"),
    (["README.md"], "true", "false"),
    (["docs/api/work-client.yaml"], "true", "true"),
    (["docs/api/cli-entry-record.schema.json"], "true", "false"),
    (["crates/lina-core/src/lib.rs", "app/src/api/work.generated.ts"], "true", "true"),
    ([], "true", "true"),
], ids=["app-only", "core-only", "docs-only", "api-schema", "other-api-file", "both", "empty-diff"])
def test_main_splits_the_app_from_the_core(monkeypatch, capsys, paths, core, app):
    out = _main_output(monkeypatch, capsys, paths)
    assert f"core={core}" in out
    assert f"app={app}" in out


def test_an_app_change_starts_no_core_suite(monkeypatch, capsys):
    """A path under app/ is the app's alone, whatever its name: no Python suite, no Rust on macOS."""
    out = _main_output(monkeypatch, capsys, ["app/native/app/src/macos.rs", "app/scripts/keychain.py"])
    assert "python=false" in out
    assert "macos=false" in out
    assert "macos_python=false" in out


def test_every_lane_reaches_the_composite_action():
    """The action is the one surface every consumer reads, so it must carry all of them."""
    yaml = pytest.importorskip("hermes_yaml")
    lanes = set(classify(["run_agent.py"]))
    action = yaml.safe_load(
        (_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    assert set(action["outputs"]) == lanes | {"head_diff"}


def _write_event(tmp_path, number: int | None = 88442) -> Path:
    payload = {"pull_request": {"number": number}} if number is not None else {}
    path = tmp_path / "event.json"
    path.write_text(json.dumps(payload), encoding="utf-8")
    return path


def test_pull_request_changed_files_skips_non_pr_events(monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "push")
    monkeypatch.setenv("REPO", "NousResearch/hermes-agent")
    assert pull_request_changed_files() == []


def test_pull_request_changed_files_skips_without_pr_number(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "NousResearch/hermes-agent")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path, number=None)))
    assert pull_request_changed_files() == []


def test_pull_request_changed_files_parses_gh_output(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "NousResearch/hermes-agent")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path)))

    def fake_run(*args, **kwargs):
        return subprocess.CompletedProcess(
            args[0],
            0,
            stdout="scripts/install.sh\ntests/scripts/install/test_install_sh_node_deps_workspaces.py\n",
            stderr="",
        )

    monkeypatch.setattr(_mod.subprocess, "run", fake_run)
    assert pull_request_changed_files() == [
        "scripts/install.sh",
        "tests/scripts/install/test_install_sh_node_deps_workspaces.py",
    ]


def test_pull_request_changed_files_returns_empty_when_gh_fails(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "NousResearch/hermes-agent")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path)))

    def fake_run(*args, **kwargs):
        return subprocess.CompletedProcess(args[0], 1, stdout="", stderr="gh: Not Found")

    monkeypatch.setattr(_mod.subprocess, "run", fake_run)
    assert pull_request_changed_files() == []


def test_main_recovers_pr_files_instead_of_fail_open(monkeypatch, capsys):
    """A fork compare 404 must not turn every lane on for a CLI-only install."""
    monkeypatch.setattr(
        _mod,
        "pull_request_changed_files",
        lambda: ["scripts/install.sh", "tests/scripts/install/test_install_sh_node_deps_workspaces.py"],
    )
    monkeypatch.setattr(sys, "stdin", io.StringIO("\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert "python=true" in out
    assert "helper=false" in out
    assert "ci_scripts=false" in out


def test_main_still_fail_opens_when_recovery_is_empty(monkeypatch, capsys):
    monkeypatch.setattr(_mod, "pull_request_changed_files", list)
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert all(f"{lane}=true" in out for lane in LANES)


def test_pull_request_labels_prefers_the_live_labels_over_the_replayed_event(tmp_path, monkeypatch):
    """A rerun replays the push's payload; a label added since must still count."""
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"pull_request": {"number": 7, "labels": []}}), encoding="utf-8")
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "NousResearch/hermes-agent")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))

    live = subprocess.CompletedProcess([], 0, stdout="dev-red-fix\n", stderr="")
    monkeypatch.setattr(_mod.subprocess, "run", lambda *a, **k: live)
    assert pull_request_labels() == ["dev-red-fix"]

    failed = subprocess.CompletedProcess([], 1, stdout="", stderr="gh: Not Found")
    monkeypatch.setattr(_mod.subprocess, "run", lambda *a, **k: failed)
    event.write_text(json.dumps({"pull_request": {"number": 7, "labels": [{"name": "dev-red-fix"}]}}), encoding="utf-8")
    assert pull_request_labels() == ["dev-red-fix"]
