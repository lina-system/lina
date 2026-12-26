"""A merge-queue entry skips only the jobs its pull request head already passed on the same tree
(scripts/ci/queue_tested.py, .github/workflows/ci.yml).
"""

from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.flaky_checks import GATES
from scripts.ci.queue_tested import passed_on_this_tree
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_CHECKS = {
    "ci_scripts": ("CI script tests", {"ci-scripts"}),
    "app": ("App (build, test and capture)", {"app_shard", "app"}),
    "glasses": ("App glasses lens (simulator)", {"app-glasses"}),
    "helper": ("LINA Helper (macOS)", {"helper-macos"}),
    "browser": ("Browser task suite", {"browser"}),
    "browser_service": ("Browser service", {"browser-service"}),
}
_ALL_LANES = {lane: "true" for lane in _CHECKS}
_FULL = {"detect", "lint"}.union(*(jobs for _, jobs in _CHECKS.values()))


def _api(*, parents=("dev", "head"), entry_tree="t-head", behind_by=0, runs=None, total=None):
    """The four answers ``passed_on_this_tree`` reads, for an entry of one up-to-date pull request."""
    runs = runs if runs is not None else [("Browser task suite", "success"), ("Browser service", "success")]
    answers = {
        "repos/o/r/git/commits/entry": {"parents": [{"sha": sha} for sha in parents], "tree": {"sha": entry_tree}},
        "repos/o/r/git/commits/head": {"parents": [], "tree": {"sha": "t-head"}},
        "repos/o/r/compare/dev...head": {"behind_by": behind_by},
    }
    listed = [{"name": name, "conclusion": conclusion, "app": {"slug": app}}
              for name, conclusion, *rest in runs for app in [rest[0] if rest else "github-actions"]]
    for page in range(1, len(listed) // 100 + 3):
        answers[f"repos/o/r/commits/head/check-runs?per_page=100&page={page}"] = {
            "total_count": len(listed) if total is None else total,
            "check_runs": listed[(page - 1) * 100:page * 100]}
    return answers.__getitem__


def _tested(**kwargs) -> list[str]:
    return passed_on_this_tree(_api(**kwargs), "o/r", "dev", "entry")


def test_an_entry_with_the_tree_of_a_green_head_lists_what_passed_there():
    assert _tested() == ["Browser service", "Browser task suite"]


@pytest.mark.parametrize("kwargs", [
    {"entry_tree": "t-merged"},               # the merge changed files: dev had commits the head lacks
    {"behind_by": 1},                         # same files, but the pull request run merged a dev the head lacks
    {"parents": ("dev", "head", "other")},
    {"parents": ("older-dev", "head")},       # an entry built on another entry, not on the dev head
    {"total": 3},                             # the list is shorter than its own count: the answer is partial
])
def test_any_other_entry_runs_everything(kwargs):
    assert _tested(**kwargs) == []


def test_a_check_counts_only_when_every_run_of_it_passed_and_actions_reported_it():
    runs = [("Browser service", "success"), ("Browser service", "failure"),
            ("Browser task suite", "skipped"), ("App (build, test and capture)", "success", "someone-else"),
            ("CI script tests", "success")]
    assert _tested(runs=runs) == ["CI script tests"]


def test_a_failure_on_a_later_page_of_check_runs_still_counts():
    runs = [("Lint", "success")] * 100 + [("Browser service", "success"), ("Lint", "failure")]
    assert _tested(runs=runs) == ["Browser service"]


def _started(tested: str, detect: str = "success", *, event: str = "merge_group",
             lanes: dict[str, str] | None = None) -> set[str]:
    outputs = {**(_ALL_LANES if lanes is None else lanes), "tested": tested}
    ctx = {"github": {"event_name": event, "ref": "refs/heads/main"},
           "needs": {"detect": {"result": detect, "outputs": outputs}},
           "__status__": {"cancelled": False, "always": True}}
    return {key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_required_app_check_requires_every_partition() -> None:
    gate = _JOBS["app"]
    assert gate["name"] in GATES
    assert set(gate["needs"]) == {"detect", "app_shard"}
    assert _JOBS["app_shard"]["strategy"]["fail-fast"] is False
    [step] = gate["steps"]
    for result in ("success", "failure", "cancelled", "skipped"):
        ctx = {
            "github": {"event_name": "merge_group"},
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
    assert job["strategy"]["matrix"]["part"] == ["unit", "browser-1", "browser-2"]
    [step] = [s for s in job["steps"] if "npx playwright test" in s.get("run", "")]
    pattern = step["env"]["CORE_SPECS"]
    assert pattern == r"(numbered-reply|oauth)\.spec\.ts"
    for spec in (_REPO / "apps/web/tests").rglob("*.spec.ts"):
        assert bool(re.search(pattern, spec.name)) == ("owner-core" in spec.read_text(encoding="utf-8")), spec.name
    stubs = 'npx() { printf "%s\\n" "$@"; return "$FAIL"; }\n'
    for index, part in enumerate(job["strategy"]["matrix"]["part"]):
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
    for command in ("npm run check:personal", "npm run generate", "npm test"):
        [step] = [s for s in job["steps"] if s.get("run", "").startswith(command)]
        assert [p for p in job["strategy"]["matrix"]["part"] if gha.condition(step["if"], {"matrix": {"part": p}})] == ["unit"], command


@pytest.mark.parametrize("event", ["pull_request", "merge_group"])
@pytest.mark.parametrize("lane", _CHECKS)
def test_targeted_checks_follow_their_own_lanes_and_reuse(event: str, lane: str) -> None:
    name, jobs = _CHECKS[lane]
    assert {key for key, job in _JOBS.items() if job["name"] == name} == jobs - {"app_shard"}
    everything = _FULL | {"pr-ok"}
    assert _started("[]", event=event) == everything
    off = {**_ALL_LANES, lane: "false"}
    assert _started("[]", event=event, lanes=off) == everything - jobs
    reused = jobs if event == "merge_group" else set()
    assert _started(json.dumps([name]), event=event) == everything - reused
    assert _started(json.dumps([name + " (other)"]), event=event) == everything


def test_the_queue_skips_exactly_the_jobs_named_as_passed():
    assert _started(json.dumps(_tested())) == (_FULL | {"pr-ok"}) - {"browser", "browser-service"}
    names = [job["name"] for job in _JOBS.values()]
    assert _started(json.dumps(names)) == {"lint", "detect", "pr-ok"}


@pytest.mark.parametrize("event", ["pull_request", "merge_group", "push", "schedule", "workflow_dispatch"])
def test_a_failed_detect_skips_nothing(event: str):
    expected = _FULL.copy()
    if event in ("pull_request", "merge_group"):
        expected.add("pr-ok")
    if event == "workflow_dispatch":
        expected.add("quick-proof")
    assert _started("", "failure", event=event, lanes={}) == expected
    names = json.dumps([name for name, _ in _CHECKS.values()])
    assert _started(names, "failure", event=event, lanes={lane: "false" for lane in _CHECKS}) == expected


@pytest.mark.parametrize("event", ["push", "schedule", "workflow_dispatch", "pull_request"])
def test_full_runs_include_browser_and_helper(event: str):
    extra = {"workflow_dispatch": {"quick-proof"}, "pull_request": {"pr-ok"}}
    assert _started("[]", event=event, lanes={**_ALL_LANES, "full": "true"}) == _FULL | extra.get(event, set())
