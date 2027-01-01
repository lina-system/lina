"""Replay the classifier through CI's job conditions for each retained package."""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_APP_CHECK = {"app", "app_shard"}
_APP_JOBS = _APP_CHECK | {"app-glasses"}
_BROWSER_JOBS = {"browser", "browser-service"}
_ALL = _APP_JOBS | _BROWSER_JOBS | {"helper-macos", "ci-scripts"}


def _lanes(paths: list[str], event: str) -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if k not in ("GITHUB_OUTPUT", "GITHUB_EVENT_PATH")}
    env["EVENT_NAME"] = event
    out = subprocess.run([sys.executable, str(_REPO / "scripts/ci/classify_changes.py")],
                         input="".join(f"{p}\n" for p in paths), capture_output=True, text=True,
                         env=env, cwd=_REPO, check=True, timeout=120)
    return dict(line.split("=", 1) for line in out.stdout.splitlines())


def _started(paths: list[str], event: str, detect: str = "success") -> set[str]:
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    outputs = {}
    if detect == "success":
        steps = {"classify": {"outputs": _lanes(paths, event)}}
        outputs = {name: gha.render(expr, {"steps": steps}) for name, expr in jobs["detect"]["outputs"].items()}
    ctx = {"github": {"event_name": event, "ref": "refs/heads/main"},
           "needs": {"detect": {"result": detect, "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    return {name for name in _ALL if gha.condition(jobs[name].get("if"), ctx)}


@pytest.mark.parametrize("path,expected", [
    ("README.md", set()),
    ("apps/web/src/app.tsx", _APP_CHECK),
    ("apps/glasses/src/lens.sim.ts", _APP_JOBS),
    ("apps/lina-telegram/src/main.rs", {"ci-scripts"}),
    ("crates/lina-talk/src/lib.rs", {"ci-scripts"}),
    ("crates/Cargo.lock", {"ci-scripts"}),
    ("contracts/module-graph.json", {"ci-scripts"}),
    ("contracts/openapi/goals.yaml", _APP_JOBS),
    ("contracts/masking/inputs.json", {"helper-macos"}),
    ("tests/ci/test_classify_changes.py", {"ci-scripts"}),
    ("tests/design-eval/correction/judge.mjs", {"ci-scripts"}),
    ("services/browser/src/main.ts", _BROWSER_JOBS),
    ("tests/browser/src/tasks/tabs.ts", _BROWSER_JOBS),
    (".github/workflows/ci.yml", _ALL),
])
def test_jobs_follow_their_package_inputs(path, expected):
    assert _started([path], "pull_request") == expected


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch", "pull_request"])
def test_app_aggregate_requires_unit_and_browser_parts(event):
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    assert "app_shard" in jobs["app"]["needs"]
    parts = gha.render(jobs["app_shard"]["strategy"]["matrix"]["part"], {"github": {"event_name": event}})
    assert parts == ["unit", "browser-1", "browser-2"]


@pytest.mark.parametrize("flag,job", [("browser", "browser"), ("browser_service", "browser-service")])
def test_browser_jobs_follow_their_own_output(flag, job):
    jobs = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
    assert jobs["detect"]["outputs"][flag] == "${{ steps.classify.outputs." + flag + " }}"
    ctx = {"github": {"event_name": "pull_request"},
           "needs": {"detect": {"result": "success", "outputs": {flag: "true"}}},
           "__status__": {"cancelled": False, "always": True}}
    assert {name for name in _BROWSER_JOBS if gha.condition(jobs[name]["if"], ctx)} == {job}


def test_platform_specific_app_code_runs_full_suites_before_merge():
    paths = ["apps/web/src/app.tsx", "apps/native/app/src/macos.rs"]
    assert _started(paths, "pull_request") == _ALL


@pytest.mark.parametrize("path", [
    "apps/client/src/words.ts", "apps/web/src/data/synthetic-source.ts", "apps/web/src/fixtures/synthetic.ts",
    "apps/client/src/model/todos.ts", "apps/web/src/screens/talk.tsx", "apps/scripts/version.ts",
    "Cargo.toml", "contracts/models/efforts.json", "docs/design/tokens.json",
])
def test_shared_lens_inputs_run_the_simulator(path: str) -> None:
    assert _started([path], "pull_request") == _APP_JOBS


def test_a_failed_detect_starts_every_retained_lane():
    assert _started(["README.md"], "pull_request", detect="failure") == _ALL


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch"])
def test_full_runs_start_every_retained_lane(event):
    assert _started(["README.md"], event) == _ALL
