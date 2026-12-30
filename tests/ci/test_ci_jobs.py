"""Check CI job selection and the app shard contract."""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.flaky_checks import GATES
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_CHECKS = {
    "ci_scripts": ("CI script tests", {"ci-scripts", "storage"}),
    "app": ("App (build, test and capture)", {"app_shard", "app"}),
    "glasses": ("App glasses lens (simulator)", {"app-glasses"}),
    "helper": ("LINA Helper (macOS)", {"helper-macos"}),
    "browser": ("Browser task suite", {"browser"}),
    "browser_service": ("Browser service", {"browser-service"}),
}
_ALL_LANES = {lane: "true" for lane in _CHECKS}
_FULL = {"detect", "lint"}.union(*(jobs for _, jobs in _CHECKS.values()))


def _started(detect: str = "success", *, event: str = "pull_request",
             lanes: dict[str, str] | None = None) -> set[str]:
    outputs = _ALL_LANES if lanes is None else lanes
    ctx = {"github": {"event_name": event, "ref": "refs/heads/main"},
           "needs": {"detect": {"result": detect, "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    return {key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_replacement_workspace_checks_block_ci_on_failure(tmp_path: Path) -> None:
    job = _JOBS["ci-scripts"]
    [step] = [s for s in job["steps"] if "cargo test" in s.get("run", "")]
    assert not job.get("continue-on-error")
    assert not step.get("continue-on-error") and not step.get("if")
    stubs = """
        python3() { :; }
        cargo() { echo "$*"; test "$*" != "$FAIL"; }
    """
    workspace = "--manifest-path crates/Cargo.toml --workspace --locked"
    expected = {
        f"test {workspace}",
        f"clippy {workspace} --all-targets -- -D warnings",
        "run --manifest-path crates/Cargo.toml --locked -p lina-core -- --self-check",
        "run --manifest-path crates/Cargo.toml --locked -p lina-node -- --self-check",
        "run --manifest-path crates/Cargo.toml --locked -p lina-telegram -- --self-check",
    }
    for fail in ("", *expected):
        run = subprocess.run(["bash", "-e", "-c", stubs + step["run"]], cwd=tmp_path,
                             env={"FAIL": fail}, text=True, capture_output=True, check=False)
        assert run.returncode == int(bool(fail)), fail
        if not fail:
            calls = run.stdout.splitlines()
            assert expected <= set(calls)
            assert all("--manifest-path crates/Cargo.toml" in call for call in calls)


def test_storage_tests_run_on_postgresql_18_and_block_ci() -> None:
    job = _JOBS["storage"]
    assert job["services"]["postgres"]["image"].startswith("postgres:18@sha256:")
    [step] = [s for s in job["steps"] if "postgres-tests --test postgres" in s.get("run", "")]
    for part in (job, step):
        assert not part.get("continue-on-error")
    assert not step.get("if")
    assert {"LINA_TEST_POSTGRES", "LINA_TEST_PROGRAMS"} <= job["env"].keys()


def test_required_app_check_requires_every_partition() -> None:
    gate = _JOBS["app"]
    assert gate["name"] in GATES
    assert set(gate["needs"]) == {"detect", "app_shard"}
    assert _JOBS["app_shard"]["strategy"]["fail-fast"] is False
    [step] = gate["steps"]
    for result in ("success", "failure", "cancelled", "skipped"):
        ctx = {
            "github": {"event_name": "pull_request"},
            "needs": {"detect": {"result": "success", "outputs": _ALL_LANES}, "app_shard": {"result": result}},
            "__status__": {"always": True, "cancelled": result == "cancelled"},
        }
        assert gha.condition(gate["if"], ctx) and gha.condition(step["if"], ctx)
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        check = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False)
        assert check.returncode == (0 if result == "success" else 1)


@pytest.mark.parametrize("failing", [False, True])
def test_the_app_parts_run_every_standalone_browser_spec_once(failing: bool, tmp_path: Path) -> None:
    job = _JOBS["app_shard"]
    parts = gha.render(job["strategy"]["matrix"]["part"], {})
    assert parts == ["unit", "browser-1", "browser-2"]
    [step] = [s for s in job["steps"] if "npx playwright test" in s.get("run", "")]
    pattern = step["env"]["CORE_SPECS"]
    assert pattern == r"(numbered-reply|oauth)\.spec\.ts"
    for spec in (_REPO / "apps/web/tests").rglob("*.spec.ts"):
        assert bool(re.search(pattern, spec.name)) == ("owner-core" in spec.read_text(encoding="utf-8")), spec.name
    stubs = 'npx() { printf "%s\\n" "$@"; return "$FAIL"; }\n'
    for index, part in enumerate(parts):
        ctx = {"matrix": {"part": part}}
        assert gha.condition(step.get("if"), ctx) == (part != "unit")
        if part == "unit":
            continue
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        result = subprocess.run(["bash", "-e", "-c", stubs + gha.render(step["run"], ctx)],
                                check=False, capture_output=True, text=True, timeout=30,
                                env={**os.environ, **env, "RUNNER_TEMP": str(tmp_path), "FAIL": str(int(failing))})
        assert result.returncode == int(failing), part
        assert result.stdout.splitlines() == [
            "playwright", "test", "-c", "web/playwright.config.ts", "--grep-invert", pattern, f"--shard={index}/2",
        ]


def test_the_app_checks_and_tests_run_in_one_part() -> None:
    job = _JOBS["app_shard"]
    parts = gha.render(job["strategy"]["matrix"]["part"], {})
    for command in ("npm run check:personal", "npm run generate", "npm test"):
        [step] = [s for s in job["steps"] if s.get("run", "").startswith(command)]
        assert [p for p in parts if gha.condition(step["if"], {"matrix": {"part": p}})] == ["unit"], command


@pytest.mark.parametrize("lane", _CHECKS)
def test_targeted_checks_follow_their_own_lanes(lane: str) -> None:
    name, jobs = _CHECKS[lane]
    assert {key for key, job in _JOBS.items() if job["name"] == name} == jobs - {"app_shard", "storage"}
    everything = _FULL | {"pr-ok"}
    assert _started() == everything
    off = {**_ALL_LANES, lane: "false"}
    assert _started(lanes=off) == everything - jobs


@pytest.mark.parametrize("event", ["pull_request", "push", "schedule", "workflow_dispatch"])
def test_a_failed_detect_skips_nothing(event: str):
    expected = _FULL.copy()
    if event == "pull_request":
        expected.add("pr-ok")
    if event == "workflow_dispatch":
        expected.add("quick-proof")
    assert _started("failure", event=event, lanes={}) == expected
    assert _started("failure", event=event, lanes={lane: "false" for lane in _CHECKS}) == expected


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch", "pull_request"])
def test_full_runs_include_browser_and_helper(event: str):
    extra = {"workflow_dispatch": {"quick-proof"}, "pull_request": {"pr-ok"}}
    assert _started(event=event, lanes={**_ALL_LANES, "full": "true"}) == _FULL | extra.get(event, set())
