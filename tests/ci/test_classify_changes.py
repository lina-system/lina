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

LANES = ("helper", "macos", "arm64", "ci_scripts", "core", "app", "contract", "engine", "engine_rs", "library", "browser", "talk", "glasses")


def _lanes(*on: str) -> dict[str, bool]:
    """The lanes named, plus ``core`` and ``contract``: the Rust tests on Linux and the turns on the real engine
    run for every path outside apps/."""
    assert set(on) <= set(LANES)
    return {lane: lane in on or lane in ("core", "contract") for lane in LANES}


def _only(*on: str) -> dict[str, bool]:
    assert set(on) <= set(LANES)
    return {lane: lane in on for lane in LANES}


EVERY = _lanes(*LANES)
# The targeted checks have their own inputs even on CI edits.
GITHUB = ("helper", "macos", "arm64", "ci_scripts", "app", "engine", "engine_rs", "library", "talk")

CASES = {
    "plain docs → no lane": (["README.md", "docs/guide.md", "AGENTS.md", ".agents/skills/delivery/SKILL.md", "changelog.d/1.md"], _only()),
    "module readmes → no lane": ([
        "apps/README.md", "agent-runtime/README.md", "services/helper/macos/README.md",
        "toolbox/README.md", "storage/README.md", "cognition-engine/README.md", "core/README.md",
    ], _only()),
    "embedded kits readme → library + core + contract": (["toolbox/kits/README.md"], _lanes("library")),
    "engine wire doc → core + contract": (["docs/core/engine.md"], _lanes()),
    "embedded base prompt → core + contract": (["agents/prompts/base/how-lina-works.md"], _lanes()),
    "embedded core doc → core + contract": (["core/src/goals/session.md"], _lanes()),
    "rust core → core + contract": (["core/src/lib.rs"], _lanes()),
    "core tests → check engine coverage": (["core/src/lib.rs", "core/tests/engine_wire.rs"], _lanes("ci_scripts")),
    "core targets → check engine coverage": (["core/Cargo.toml"], _lanes("ci_scripts")),
    "storage manifest → check engine coverage": (["storage/Cargo.toml"], _lanes("ci_scripts")),
    "cognition manifest → check engine coverage": (["cognition-engine/Cargo.toml"], _lanes("ci_scripts")),
    "node manifest → check engine coverage": (["services/node/Cargo.toml"], _lanes("ci_scripts")),
    "telegram manifest → check engine coverage": (["services/telegram/Cargo.toml"], _lanes("ci_scripts")),
    "workspace lock and toolchain": (["Cargo.lock", "rust-toolchain.toml"], _lanes()),
    "lens build version": (["Cargo.toml"], _lanes("glasses")),
    "lens source": (["apps/glasses/src/lens.ts"], _only("app", "talk", "glasses")),
    "lens config": (["apps/glasses/vitest.glasses.config.ts"], _only("app", "talk", "glasses")),
    "browser setup": (["scripts/ci/browser-apt.sh"], _lanes("ci_scripts", "browser", "glasses")),
    "mock model → engine + talk": (["tests/mock-gateway/src/lib.rs"], _lanes("engine", "talk")),
    # The real-core browser test follows the app and the core's talk routes, and nothing else of the core.
    "talk routes → talk": (["core/src/adapters/serve/talk.rs", "core/src/talk/history.rs", "scripts/mock-core.sh"],
                           _lanes("talk")),
    "store migration → nothing": (["storage/postgres/migrations/0001_memory_messages.sql"], _lanes()),
    "storage crate → core + contract": (["storage/src/store.rs"], _lanes()),
    "LINA Helper source → helper": (["services/helper/macos/app/Sources/HelperApp/main.swift"], _lanes("helper")),
    "shared masking inputs → core + helper": (["contracts/masking/inputs.json"], _lanes("helper")),
    "CI script → ci_scripts": (["scripts/ci/classify_changes.py"], _lanes("ci_scripts")),
    "CI runner script → ci_scripts + core + contract": (["scripts/ci/cargo_test_parallel.py"], _lanes("ci_scripts")),
    "CI lint check → ci_scripts alone": (["scripts/ci/check_arch_doc_links.py"], _only("ci_scripts")),
    "library check → ci_scripts + library": (["scripts/ci/check_library_tests.py"],
                                             _lanes("ci_scripts", "library")),
    "rust fmt check → ci_scripts + core + contract": (["scripts/ci/check_rust_fmt.py"], _lanes("ci_scripts")),
    "skill script → ci_scripts + library": (["toolbox/skills/dedash/scripts/find.mjs"], _lanes("ci_scripts", "library")),
    "skill reach script → ci_scripts": (["scripts/dev/skill_reach.py"], _lanes("ci_scripts")),
    "skill reach cases → ci_scripts": (["scripts/dev/skill_reach_cases.json"], _lanes("ci_scripts")),
    "server installer → ci_scripts": (["deploy/server/install.sh"], _lanes("ci_scripts")),
    "CI test → ci_scripts alone": (["tests/ci/test_macos_lane.py"], _only("ci_scripts")),
    "review gate → ci_scripts alone": (["scripts/ci/codex_review_gate.py"], _only("ci_scripts")),
    "ci workflow → github lanes": ([".github/workflows/ci.yml"], _lanes(*GITHUB)),
    "composite action → github lanes": ([".github/actions/retry/action.yml"], _lanes(*GITHUB)),
    "other workflow → ci_scripts alone": ([".github/workflows/codex-review-gate.yml"], _only("ci_scripts")),
    "other .github data → ci_scripts alone": ([".github/blob-size-allowlist.txt"], _only("ci_scripts")),
    # The app is its own: no core lane, whatever a path under it is called.
    "app → app alone": (["apps/web/src/app.tsx", "apps/native/app/src/macos.rs"],
                        _lanes("app", "talk") | {"core": False, "contract": False}),
    "API schema → app too": (["contracts/openapi/goals.yaml"], _lanes("app", "talk", "glasses")),
    # The engine lane runs engine builds/checks/tests alongside the contract jobs, without core.
    "engine → engine + contract": (["agent-runtime/crates/natives/src/desktop/macos/mod.rs", "agent-runtime/python/x.py",
                                    "agent-runtime/Cargo.lock"], _lanes("engine", "engine_rs") | {"core": False}),
    "engine TS only → engine without engine_rs": (["agent-runtime/lina/entry.ts"], _lanes("engine") | {"core": False}),
    "engine Rust config → engine + engine_rs": (["agent-runtime/rustfmt.toml", "agent-runtime/scripts/run-rs-task.ts"],
                                                _lanes("engine", "engine_rs") | {"core": False}),
    # The browser task suite is its own Node package: no Rust or engine contract run.
    "browser suite → browser alone": (["tests/browser/src/tasks/tabs.ts", "tests/browser/package-lock.json"],
                                      _only("browser")),
    "design evaluation → library alone": (["tests/design-eval/correction/judge.mjs", "tests/design-eval/README.md"],
                                          _only("library")),
    # Fail open: empty / blank diffs run everything.
    "empty diff → all": ([], EVERY),
    "blank lines → all": (["", "  "], EVERY),
}


@pytest.mark.parametrize("files,expected", CASES.values(), ids=CASES.keys())
def test_classify(files, expected):
    assert classify(files) == expected


def _main_output(monkeypatch, capsys, paths: list[str], event="pull_request") -> list[str]:
    """Lines printed by main() for a diff with no labels."""
    monkeypatch.setattr(_mod, "pull_request_labels", list)
    monkeypatch.setattr(sys, "stdin", io.StringIO("".join(f"{p}\n" for p in paths)))
    monkeypatch.setenv("EVENT_NAME", event)
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    assert main() == 0
    return capsys.readouterr().out.splitlines()


@pytest.mark.parametrize("paths,ci_scripts", [
    (["core/src/lib.rs"], "false"),
    (["core/src/lib.rs", "Cargo.lock", "rust-toolchain.toml"], "true"),
    (["storage/postgres/migrations/0004_work.sql", "storage/postgres/compose.yaml"], "true"),
    ([".github/workflows/ci.yml"], "true"),
    (["tests/ci/test_classify_changes.py"], "true"),
], ids=["rust-only", "toolchain", "store-only", "workflow", "ci-test"])
def test_main_starts_the_ci_script_tests_for_their_own_files(monkeypatch, capsys, paths, ci_scripts):
    assert f"ci_scripts={ci_scripts}" in _main_output(monkeypatch, capsys, paths)


@pytest.mark.parametrize("path", [
    "storage/postgres/migrations/0004_work.sql", ".github/ci-stages.yml", ".github/workflows/ci.yml",
    "storage/postgres/renames.tsv", "core/src/adapters/wire/landlock.rs",
    "rust-toolchain.toml", ".config/nextest.toml", "scripts/ci/cargo_test_parallel.py",
    "scripts/ci/check_old_names.py", "scripts/ci/codex_review_gate.py", "scripts/ci/revert_run.py",
    "scripts/ci/queue_tested.py", "scripts/ci/flaky_checks.py", "scripts/ci/test_image.py",
    "services/helper/macos/app/Sources/HelperCore/excluded-apps.txt",
    ".github/actions/detect-changes/action.yml", "scripts/ci/classify_changes.py", "core/src/darwin_path.rs",
    "services/helper/macos/Makefile", "storage/src/linux_path.rs", "scripts/release/pack_server.sh",
    ".github/workflows/release.yml", ".github/release-milestones.json",
    "scripts/release/about.toml", "LICENSES/release-notices.txt", "apps/native/app/macos/bundle.sh",
    "apps/native/app/ios/Info.plist", "agent-runtime/packages/coding-agent/scripts/windows-branding.ts",
    "agent-runtime/scripts/macos-entitlements.plist", "agent-runtime/packages/utils/src/linux.ts",
    "apps/native/app/src/Helper.swift",
])
def test_sensitive_pr_runs_every_area(monkeypatch, capsys, path):
    out = _main_output(monkeypatch, capsys, ["README.md", path])
    assert set(out) == {f"{lane}=true" for lane in LANES} | {"full=true", "dev_red_fix=false"}


@pytest.mark.parametrize("path", [
    "services/helper/macos/AGENTS.md", "services/helper/macos/README.md",
    "storage/postgres/migrations/AGENTS.md", "storage/postgres/migrations/README.md",
    ".github/actions/test-image/README.md", "scripts/ci/AGENTS.md", "deploy/server/README.md",
    "services/helper/macos/docs/capture.md", "scripts/release/notes.txt",
])
def test_guides_in_sensitive_folders_do_not_expand_a_pr(monkeypatch, capsys, path):
    out = _main_output(monkeypatch, capsys, [path])
    assert {"full=false", "macos=false", "arm64=false"} <= set(out)


def test_standalone_lint_check_runs_only_ci_scripts_on_a_pr(monkeypatch, capsys):
    out = _main_output(monkeypatch, capsys, ["scripts/ci/check_anti_slop.py"])
    assert set(out) == {f"{lane}={str(lane == 'ci_scripts').lower()}" for lane in LANES} | {
        "full=false", "dev_red_fix=false",
    }


def test_sensitive_code_still_runs_every_area_beside_a_guide_and_a_check(monkeypatch, capsys):
    out = _main_output(monkeypatch, capsys, [
        "scripts/ci/check_anti_slop.py", "services/helper/macos/AGENTS.md", "services/helper/macos/Makefile",
    ])
    assert {"full=true", "arm64=true", "macos=true", "app=true", "core=true"} <= set(out)


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("path,areas", [
    ("services/node/src/main.rs", _lanes()),
    ("core/src/goals/session.md", _lanes()),
    ("core/src/goals.rs", _lanes()),
    ("core/tests/goals_suite.rs", _lanes("ci_scripts")),
    ("Cargo.lock", _lanes()),
    ("agent-runtime/Cargo.lock", _only("contract", "engine", "engine_rs")),
])
def test_platform_risk_alone_adds_platform_jobs_only_in_the_queue(monkeypatch, capsys, event, path, areas):
    out = _main_output(monkeypatch, capsys, [path], event)
    if event == "merge_group":
        areas = areas | {"macos": True, "arm64": True}
    assert set(out) == {f"{lane}={str(on).lower()}" for lane, on in areas.items()} | {
        "full=false", "dev_red_fix=false",
    }


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch"])
def test_full_events_ignore_a_narrow_diff(monkeypatch, capsys, event):
    out = _main_output(monkeypatch, capsys, ["README.md"], event)
    assert set(out) == {f"{lane}=true" for lane in LANES} | {"full=true", "dev_red_fix=false"}


def test_ordinary_pr_and_queue_entry_remain_selective(monkeypatch, capsys):
    assert "full=false" in _main_output(monkeypatch, capsys, ["core/src/lib.rs"])
    out = _main_output(monkeypatch, capsys, ["services/helper/macos/Makefile"], "merge_group")
    assert {"full=false", "macos=true", "helper=true", "app=false"} <= set(out)


def test_a_compiler_bump_alone_still_runs_rust_on_macos(monkeypatch, capsys):
    """rust-toolchain.toml is the only place a compiler bump touches (#1552)."""
    assert "macos=true" in _main_output(monkeypatch, capsys, ["rust-toolchain.toml"])


@pytest.mark.parametrize("path", [".config/nextest.toml", "scripts/ci/cargo_test_parallel.py"])
def test_what_writes_and_reads_the_macos_archive_runs_rust_on_macos(monkeypatch, capsys, path):
    assert "macos=true" in _main_output(monkeypatch, capsys, [path])


@pytest.mark.parametrize("paths,core,app", [
    (["apps/web/src/screens/talk.tsx", "apps/native/app/src/macos.rs", "apps/package-lock.json"], "true", "true"),
    (["apps/web/src/screens/talk.tsx", "apps/package-lock.json"], "false", "true"),
    (["core/src/lib.rs"], "true", "false"),
    (["README.md"], "false", "false"),
    (["docs/core/engine.md"], "true", "false"),
    (["contracts/openapi/goals.yaml"], "true", "true"),
    (["contracts/openapi/other.json"], "true", "false"),
    (["core/tests/support/postgres-image"], "true", "true"),
    (["storage/postgres/compose.yaml"], "true", "false"),
    (["storage/postgres/migrations/0004_work.sql"], "true", "true"),
    (["core/src/lib.rs", "apps/client/src/api/goals.generated.ts"], "true", "true"),
    ([], "true", "true"),
], ids=["platform-app", "app-only", "core-only", "docs-only", "engine-doc", "api-schema", "other-api-file", "tests-postgres-image", "installed-postgres-image", "migration", "both", "empty-diff"])
def test_main_splits_the_app_from_the_core(monkeypatch, capsys, paths, core, app):
    out = _main_output(monkeypatch, capsys, paths)
    assert f"core={core}" in out
    assert f"app={app}" in out


@pytest.mark.parametrize("paths,core,contract", [
    (["agent-runtime/lina/entry.ts"], "false", "true"),
    (["core/src/adapters/wire/session.rs"], "true", "true"),
    (["core/src/store.rs"], "true", "true"),
    (["apps/web/src/app.tsx"], "false", "false"),
    ([], "true", "true"),
], ids=["engine-only", "wire", "other-core-file", "app-only", "empty-diff"])
def test_main_runs_the_engine_contract_for_the_engine_and_for_every_core_change(
        monkeypatch, capsys, paths, core, contract):
    out = _main_output(monkeypatch, capsys, paths)
    assert f"core={core}" in out
    assert f"contract={contract}" in out


def test_a_browser_suite_path_named_for_macos_starts_no_macos_run(monkeypatch, capsys):
    """tests/browser is its own Node package, whatever a file under it is called."""
    out = _main_output(monkeypatch, capsys, ["tests/browser/src/desktop/macos.ts"])
    assert "macos=false" in out
    assert "browser=true" in out


@pytest.mark.parametrize("event,expected", [("pull_request", "true"), ("merge_group", "false")])
def test_platform_app_changes_expand_only_on_prs(monkeypatch, capsys, event, expected):
    out = _main_output(monkeypatch, capsys, ["apps/native/app/src/macos.rs", "apps/scripts/keychain.py"], event)
    assert f"core={expected}" in out
    assert f"macos={expected}" in out
    assert f"full={expected}" in out


def test_every_lane_reaches_the_composite_action():
    """The action is the one surface every consumer reads, so it must carry all of them."""
    yaml = YAML(typ="safe")
    action = yaml.load(
        (_REPO / ".github/actions/detect-changes/action.yml").read_text(encoding="utf-8-sig"))
    assert set(action["outputs"]) == set(LANES) | {"dev_red_fix", "full"}
    assert action["outputs"]["full"]["value"] == "${{ steps.classify.outputs.full }}"
    assert set(LANES) == set(classify(["README.md"]))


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
        return subprocess.CompletedProcess(args[0], 0, stdout="core/src/lib.rs\nREADME.md\n", stderr="")

    monkeypatch.setattr(_mod.subprocess, "run", fake_run)
    assert pull_request_changed_files() == ["core/src/lib.rs", "README.md"]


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
        lambda: ["core/src/lib.rs", "README.md"],
    )
    monkeypatch.setattr(sys, "stdin", io.StringIO("\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert "core=true" in out
    assert "helper=false" in out
    assert "ci_scripts=false" in out


def test_main_still_fail_opens_when_recovery_is_empty(monkeypatch, capsys):
    monkeypatch.setenv("EVENT_NAME", "pull_request")
    monkeypatch.setattr(_mod, "pull_request_labels", list)
    monkeypatch.setattr(_mod, "pull_request_changed_files", list)
    monkeypatch.setattr(sys, "stdin", io.StringIO(""))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)

    assert main() == 0
    out = capsys.readouterr().out.splitlines()
    assert all(f"{lane}=true" in out for lane in LANES)
    assert "full=true" in out


def test_a_capped_compare_list_classifies_the_pull_request_files(monkeypatch, capsys):
    """The compare API stops at 300 files: a core path past the cap must still start the core."""
    engine = [f"agent-runtime/packages/f{i}.ts" for i in range(300)]
    monkeypatch.setattr(_mod, "pull_request_changed_files", lambda: [*engine, "core/src/lib.rs"])
    assert "core=true" in _main_output(monkeypatch, capsys, engine)


def test_a_capped_list_fails_open_when_the_files_endpoint_is_capped_too(monkeypatch, capsys):
    engine = [f"agent-runtime/packages/f{i}.ts" for i in range(3000)]
    monkeypatch.setattr(_mod, "pull_request_changed_files", lambda: engine)
    out = _main_output(monkeypatch, capsys, engine[:300])
    assert all(f"{lane}=true" in out for lane in LANES)
    assert "full=true" in out


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("label,expected", [
    ("dev-red-fix", "true"), ("main-red-fix", "true"),
    ("dev-red-approved", "false"), ("main-red-approved", "false"),
])
def test_only_fix_labels_force_the_red_fix_lanes(monkeypatch, capsys, event, label, expected):
    monkeypatch.setenv("EVENT_NAME", event)
    monkeypatch.setattr(_mod, "pull_request_labels", lambda: [label])
    monkeypatch.setattr(sys, "stdin", io.StringIO("README.md\n"))
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    assert main() == 0
    output = capsys.readouterr().out.splitlines()
    assert f"dev_red_fix={expected}" in output
    assert f"macos={expected}" in output
    assert f"arm64={expected}" in output
    if event == "pull_request":
        assert f"full={expected}" in output
        assert all(f"{lane}={expected}" in output for lane in LANES)
    else:
        assert "full=false" in output
        assert "core=false" in output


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
