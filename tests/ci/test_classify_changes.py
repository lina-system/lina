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
from ruamel.yaml import YAML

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

LANES = ("scan", "helper", "macos", "ci_scripts", "core", "app", "contract")


def _lanes(*on: str) -> dict[str, bool]:
    """The lanes named, plus ``core``: the Rust tests on Linux run for every path outside app/."""
    assert set(on) <= set(LANES)
    return {lane: lane in on or lane == "core" for lane in LANES}


EVERY = _lanes(*LANES)
# A .github/ file: its checks and the CI script tests run. macos is main()'s to decide.
GITHUB = ("scan", "helper", "macos", "ci_scripts", "app", "contract")

CASES = {
    "docs-only → nothing": (["README.md", "docs/guide.md"], _lanes()),
    "python source → scan": (["scripts/tool.py"], _lanes("scan")),
    "rust core → nothing": (["crates/lina-core/src/lib.rs", "crates/lina-core/tests/engine_wire.rs"], _lanes()),
    # What builds the engine and the core: the contract job runs again, whatever else does not.
    "workspace files → contract": (["Cargo.lock", "Cargo.toml", "rust-toolchain.toml"], _lanes("contract")),
    "wire module → core + contract": (["crates/lina-core/src/wire/pump.rs"], _lanes("contract")),
    "core manifest → core + contract": (["crates/lina-core/Cargo.toml"], _lanes("contract")),
    "wire module file → core + contract": (["crates/lina-core/src/wire.rs"], _lanes("contract")),
    "contract test → core + contract": (["crates/lina-core/tests/engine_contract.rs"], _lanes("contract")),
    "mock model → core + contract": (["crates/lina-mock-magpie/src/lib.rs"], _lanes("contract")),
    "store migration → nothing": (["services/store/migrations/0001_memory_messages.sql"], _lanes()),
    ".pth file → scan": (["evil.pth"], _lanes("scan")),
    "setup.cfg → scan": (["setup.cfg"], _lanes("scan")),
    "LINA Helper source → helper": (["helper/macos/app/Sources/HelperApp/main.swift"], _lanes("helper")),
    "CI script → scan + ci_scripts": (["scripts/ci/classify_changes.py"], _lanes("scan", "ci_scripts")),
    "CI test → scan + ci_scripts": (["tests/ci/test_macos_lane.py"], _lanes("scan", "ci_scripts")),
    "review gate → scan + ci_scripts": (["scripts/ci/codex_review_gate.py"], _lanes("scan", "ci_scripts")),
    "workflow → github lanes": ([".github/workflows/ci.yml"], _lanes(*GITHUB)),
    "composite action → github lanes": ([".github/actions/retry/action.yml"], _lanes(*GITHUB)),
    "other .github data → github lanes": ([".github/blob-size-allowlist.txt"], _lanes(*GITHUB)),
    # The app is its own: no core lane, whatever a path under it is called.
    "app → app alone": (["app/src/app.tsx", "app/native/app/src/macos.rs"], _lanes("app") | {"core": False}),
    "API schema → app too": (["docs/api/work-client.yaml"], _lanes("app")),
    # The engine is its own (engine.yml): only the contract job here, whatever a path under it is called.
    "engine → contract alone": (["engine/crates/natives/src/desktop/macos/mod.rs", "engine/python/x.py",
                                 "engine/Cargo.lock"], _lanes("contract") | {"core": False}),
    # Fail open: empty / blank diffs run everything.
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


@pytest.mark.parametrize("paths,ci_scripts", [
    (["crates/lina-core/src/lib.rs", "Cargo.lock", "rust-toolchain.toml"], "false"),
    (["services/store/migrations/0004_work.sql", "services/store/compose.yaml"], "false"),
    ([".github/workflows/ci.yml"], "true"),
    (["tests/ci/test_classify_changes.py"], "true"),
], ids=["rust-only", "store-only", "workflow", "ci-test"])
def test_main_starts_the_ci_script_tests_for_their_own_files(monkeypatch, capsys, paths, ci_scripts):
    assert f"ci_scripts={ci_scripts}" in _main_output(monkeypatch, capsys, paths)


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


@pytest.mark.parametrize("paths,core,contract", [
    (["engine/lina/entry.ts"], "false", "true"),
    (["crates/lina-core/src/wire/session.rs"], "true", "true"),
    (["crates/lina-core/src/store.rs"], "true", "false"),
    (["app/src/app.tsx"], "false", "false"),
    ([], "true", "true"),
], ids=["engine-only", "wire", "other-core-file", "app-only", "empty-diff"])
def test_main_runs_the_engine_contract_where_either_side_can_break_it(
        monkeypatch, capsys, paths, core, contract):
    out = _main_output(monkeypatch, capsys, paths)
    assert f"core={core}" in out
    assert f"contract={contract}" in out


def test_an_app_change_starts_no_core_suite(monkeypatch, capsys):
    """A path under app/ is the app's alone, whatever its name: no Rust on Linux or macOS."""
    out = _main_output(monkeypatch, capsys, ["app/native/app/src/macos.rs", "app/scripts/keychain.py"])
    assert "core=false" in out
    assert "macos=false" in out


def test_every_lane_reaches_the_composite_action():
    """The action is the one surface every consumer reads, so it must carry all of them."""
    yaml = YAML(typ="safe")
    action = yaml.load(
        (_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    assert set(action["outputs"]) == set(LANES) == set(classify(["README.md"]))


def _write_event(tmp_path, number: int | None = 88442) -> Path:
    payload = {"pull_request": {"number": number}} if number is not None else {}
    path = tmp_path / "event.json"
    path.write_text(json.dumps(payload), encoding="utf-8")
    return path


def test_pull_request_changed_files_skips_non_pr_events(monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "push")
    monkeypatch.setenv("REPO", "lina-system/lina-next")
    assert pull_request_changed_files() == []


def test_pull_request_changed_files_skips_without_pr_number(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "lina-system/lina-next")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path, number=None)))
    assert pull_request_changed_files() == []


def test_pull_request_changed_files_parses_gh_output(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "lina-system/lina-next")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path)))

    def fake_run(*args, **kwargs):
        return subprocess.CompletedProcess(args[0], 0, stdout="crates/lina-core/src/lib.rs\nREADME.md\n", stderr="")

    monkeypatch.setattr(_mod.subprocess, "run", fake_run)
    assert pull_request_changed_files() == ["crates/lina-core/src/lib.rs", "README.md"]


def test_pull_request_changed_files_returns_empty_when_gh_fails(tmp_path, monkeypatch):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "lina-system/lina-next")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(_write_event(tmp_path)))

    def fake_run(*args, **kwargs):
        return subprocess.CompletedProcess(args[0], 1, stdout="", stderr="gh: Not Found")

    monkeypatch.setattr(_mod.subprocess, "run", fake_run)
    assert pull_request_changed_files() == []


def test_main_recovers_pr_files_instead_of_fail_open(monkeypatch, capsys):
    """A fork compare 404 must not turn every lane on for a narrow change."""
    monkeypatch.setattr(
        _mod,
        "pull_request_changed_files",
        lambda: ["crates/lina-core/src/lib.rs", "README.md"],
    )
    monkeypatch.setattr(sys, "stdin", io.StringIO("\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert "core=true" in out
    assert "helper=false" in out
    assert "ci_scripts=false" in out


def test_main_still_fail_opens_when_recovery_is_empty(monkeypatch, capsys):
    monkeypatch.setattr(_mod, "pull_request_changed_files", list)
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert all(f"{lane}=true" in out for lane in LANES)


def test_a_capped_compare_list_classifies_the_pull_request_files(monkeypatch, capsys):
    """The compare API stops at 300 files: a core path past the cap must still start the core."""
    engine = [f"engine/packages/f{i}.ts" for i in range(300)]
    monkeypatch.setattr(_mod, "pull_request_changed_files", lambda: [*engine, "crates/lina-core/src/lib.rs"])
    assert "core=true" in _main_output(monkeypatch, capsys, engine)


def test_a_capped_list_fails_open_when_the_files_endpoint_is_capped_too(monkeypatch, capsys):
    engine = [f"engine/packages/f{i}.ts" for i in range(3000)]
    monkeypatch.setattr(_mod, "pull_request_changed_files", lambda: engine)
    out = _main_output(monkeypatch, capsys, engine[:300])
    assert all(f"{lane}=true" in out for lane in LANES)


def test_pull_request_labels_prefers_the_live_labels_over_the_replayed_event(tmp_path, monkeypatch):
    """A rerun replays the push's payload; a label added since must still count."""
    event = tmp_path / "event.json"
    event.write_text(json.dumps({"pull_request": {"number": 7, "labels": []}}), encoding="utf-8")
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setenv("REPO", "lina-system/lina-next")
    monkeypatch.setenv("GITHUB_EVENT_PATH", str(event))

    live = subprocess.CompletedProcess([], 0, stdout="dev-red-fix\n", stderr="")
    monkeypatch.setattr(_mod.subprocess, "run", lambda *a, **k: live)
    assert pull_request_labels() == ["dev-red-fix"]

    failed = subprocess.CompletedProcess([], 1, stdout="", stderr="gh: Not Found")
    monkeypatch.setattr(_mod.subprocess, "run", lambda *a, **k: failed)
    event.write_text(json.dumps({"pull_request": {"number": 7, "labels": [{"name": "dev-red-fix"}]}}), encoding="utf-8")
    assert pull_request_labels() == ["dev-red-fix"]
