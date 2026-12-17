"""A merge-queue entry skips only the jobs its pull request head already passed on the same tree
(scripts/ci/queue_tested.py, .github/workflows/ci.yml).
"""

from __future__ import annotations

import os
import subprocess
from itertools import product
from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.queue_tested import passed_on_this_tree
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_ALL_LANES = {
    "core": "true", "macos": "true", "helper": "true", "ci_scripts": "true",
    "app": "true", "contract": "true", "engine": "true", "library": "true", "browser": "true", "talk": "true", "dev_red_fix": "false",
}
_ENGINE_NATIVE_JOBS = {"engine-native-linux-x64", "engine-native-linux-arm64", "engine-native-darwin-arm64"}
_ENGINE_TEST_JOBS = {
    "engine-test-lina", "engine-test-workspace", "engine-test-native-packages",
    "engine-test-coding-agent-singleton", "engine-test-coding-agent-runtime", "engine-test-coding-agent-native",
}
_ENGINE_JOBS = {"engine-check"} | _ENGINE_NATIVE_JOBS | _ENGINE_TEST_JOBS
_PARTS = {"engine_talk", "engine_talk_b", "engine_only"}
_PLAN = "a" * 64


def _api(*, parents=("dev", "head"), entry_tree="t-head", behind_by=0, runs=None, total=None):
    """The four answers ``passed_on_this_tree`` reads, for an entry of one up-to-date pull request."""
    runs = runs if runs is not None else [("Rust tests (Linux)", "success"), ("Rust tests (macOS)", "success")]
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
    assert _tested() == ["Rust tests (Linux)", "Rust tests (macOS)"]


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
    runs = [("Rust tests (Linux)", "success"), ("Rust tests (Linux)", "failure"),
            ("Rust tests (macOS)", "skipped"), ("App (build, test and capture)", "success", "someone-else"),
            ("CI script tests", "success")]
    assert _tested(runs=runs) == ["CI script tests"]


def test_a_failure_on_a_later_page_of_check_runs_still_counts():
    runs = [("Lint", "success")] * 100 + [("Rust tests (macOS)", "success"), ("Rust tests (Linux)", "failure")]
    assert _tested(runs=runs) == ["Lint", "Rust tests (macOS)"]


def _started(tested: str, detect: str = "success", *, event: str = "merge_group",
             lanes: dict[str, str] | None = None, native_result: str = "success") -> set[str]:
    outputs = {**(_ALL_LANES if lanes is None else lanes), "tested": tested}
    ctx = {"github": {"event_name": event},
           "needs": {
               "detect": {"result": detect, "outputs": outputs},
               "engine-native-linux-x64": {"result": native_result},
           },
           "__status__": {"cancelled": False, "always": True}}
    return {key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_the_queue_skips_exactly_the_jobs_named_as_passed():
    everything = _started("[]")
    assert {"rust", "rust-macos", "app", "helper-macos", "ci-scripts", "engine_contract", "engine_contract_goal"} | _ENGINE_JOBS <= everything
    assert everything - _started(
        '["Rust tests (macOS)", "App (build, test and capture)", "Engine contract", "Engine contract (goal)", "Engine checks", "Engine tests (lina)"]'
    ) == {"rust-macos", "app", "engine_contract_goal", "goal_b", "goal_check", "engine-check", "engine-test-lina"} | _PARTS
    assert everything - _started('["Rust tests (Linux)"]') == {"rust", "rust_b", "rust_check"}


@pytest.mark.parametrize(("event", "detect", "lane", "tested", "skip"), [
    ("pull_request", "success", "true", "[]", False),
    ("merge_group", "success", "true", '["Engine contract (talk)"]', False),
    ("merge_group", "failure", "", "", False),
    ("merge_group", "failure", "false", '["Engine contract"]', False),
    ("pull_request", "success", "false", "[]", True),
    ("merge_group", "success", "true", '["Engine contract"]', True),
    ("push", "success", "true", "[]", True),
])
def test_engine_contract_verdict(event, detect, lane, tested, skip):
    [gate] = [job for job in _JOBS.values() if job["name"] == "Engine contract"]
    assert set(gate["needs"]) == {"detect"} | _PARTS
    started = _started(tested, detect, event=event, lanes={**_ALL_LANES, "contract": lane})
    assert started & _PARTS == (set() if skip else _PARTS)
    [step] = gate["steps"]
    for talk, second, extra in product(("success", "failure", "cancelled", "skipped"), repeat=3):
        ctx = {
            "github": {"event_name": event},
            "needs": {
                "detect": {"result": detect, "outputs": {"contract": lane, "tested": tested}},
                "engine_talk": {"result": talk, "outputs": {"plan": "first-" + _PLAN}},
                "engine_talk_b": {"result": second, "outputs": {"plan": "second-" + _PLAN}},
                "engine_only": {"result": extra, "outputs": {"extra": "success"}},
            },
            "__status__": {"always": True, "cancelled": "cancelled" in (talk, second, extra)},
        }
        assert gha.condition(gate["if"], ctx) and gha.condition(step["if"], ctx)
        env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
        result = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False)
        expected = talk == second == extra == "success" or (skip and talk == second == extra == "skipped")
        assert result.returncode == (0 if expected else 1), (talk, second, extra)


@pytest.mark.parametrize("name", ["Rust tests (Linux)", "Engine contract (goal)", "Engine contract"])
def test_required_check_rejects_incomplete_or_incompatible_shards(name: str) -> None:
    [gate] = [job for job in _JOBS.values() if job["name"] == name]
    _, a, b, *extra = gate["needs"]
    [step] = gate["steps"]
    for left, right in product(("success", "failure", "cancelled", "skipped", ""), repeat=2):
        for plan in ("second-" + _PLAN, "", "first-" + _PLAN, "second-" + "b" * 64):
            ctx = {
                "github": {"event_name": "merge_group"},
                "__status__": {"always": True, "cancelled": "cancelled" in (left, right)},
                "needs": {
                    "detect": {"result": "success", "outputs": {**_ALL_LANES, "tested": "[]"}},
                    a: {"result": left, "outputs": {"plan": "first-" + _PLAN}},
                    b: {"result": right, "outputs": {"plan": plan}},
                    **{job: {"result": "success", "outputs": {"extra": "success"}} for job in extra},
                },
            }
            assert gha.condition(gate["if"], ctx) and gha.condition(step["if"], ctx)
            env = {key: gha.to_string(gha.render(value, ctx)) for key, value in step["env"].items()}
            result = subprocess.run(["bash", "-e", "-c", step["run"]], env=env, check=False)
            expected = left == right == "success" and plan == "second-" + _PLAN
            assert result.returncode == (0 if expected else 1)


def test_lint_runs_on_every_entry():
    names = [job["name"] for job in _JOBS.values()]
    assert {"lint", "detect"} <= _started(str(names).replace("'", '"'))


def test_a_failed_detect_skips_nothing():
    ctx = {"github": {"event_name": "merge_group"},
           "needs": {"detect": {"result": "failure", "outputs": {}}, "engine-native-linux-x64": {"result": "success"}},
           "__status__": {"cancelled": False, "always": True}}
    assert {"rust", "rust-macos", "app", "ci-scripts", "engine_contract", "engine_contract_goal"} | _ENGINE_JOBS | _PARTS <= {
        key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_push_to_dev_runs_only_post_merge_jobs_and_no_merge_queue_duplicates():
    assert _started("[]", event="push", lanes={**_ALL_LANES, "engine": "false"}) == {
        "detect", "rust-macos", "rust-arm64", "binaries-x64", "binaries-arm64", "test-image",
        "engine-native-darwin-arm64", "engine_contract",
    }
    assert _started("[]", event="push", lanes={**_ALL_LANES, "engine": "true"}) == {
        "detect", "rust-macos", "rust-arm64", "binaries-x64", "binaries-arm64", "test-image",
    } | _ENGINE_NATIVE_JOBS | {"engine_contract"}


@pytest.mark.parametrize("event", ["push", "workflow_dispatch", "pull_request", "merge_group"])
def test_mac_worker_is_checked_on_every_native_run_but_uploaded_only_on_push_and_dispatch(event):
    job = _JOBS["engine-native-darwin-arm64"]
    for name in ("Build the Apple Silicon worker", "Check the unpacked worker and engine"):
        [step] = [s for s in job["steps"] if s.get("name") == name]
        assert gha.condition(step.get("if", "true"), {"github": {"event_name": event}})
    uploads = [step for step in job["steps"] if step.get("with", {}).get("name") == "lina-darwin-arm64"]
    [upload] = uploads
    assert gha.condition(upload["if"], {"github": {"event_name": event}}) == (event in {"push", "workflow_dispatch"})


def test_mac_archive_checks_both_unpacked_files_with_the_input_before_verify_arch(tmp_path):
    steps = _JOBS["engine-native-darwin-arm64"]["steps"]
    [check] = [s["run"] for s in steps if s.get("name") == "Check the unpacked worker and engine"]
    for path in ("target/release/lina-node", "engine/packages/coding-agent/dist/lina-engine"):
        binary = tmp_path / path
        binary.parent.mkdir(parents=True)
        binary.write_text('#!/bin/sh\n[ "$1" = --version ] && echo "${0##*/} version"\n', encoding="utf-8")
        binary.chmod(0o755)
    result = subprocess.run(
        ["bash", "-eo", "pipefail", "-c", 'lipo() { echo "$@"; }\n' + check],
        cwd=tmp_path, env={**os.environ, "RUNNER_TEMP": str(tmp_path)}, check=True, capture_output=True, text=True,
    )
    assert result.stdout.splitlines() == [
        "lina-node -verify_arch arm64", "lina-node version",
        "lina-engine -verify_arch arm64", "lina-engine version",
    ]


def test_engine_jobs_skip_cleanly_when_engine_lane_is_off():
    started = _started("[]", event="pull_request", lanes={**_ALL_LANES, "engine": "false"})
    assert not (started & _ENGINE_JOBS)


def test_engine_tests_skip_when_linux_native_build_fails():
    started = _started("[]", event="pull_request", native_result="failure")
    assert not (started & _ENGINE_TEST_JOBS)


def test_workflow_dispatch_runs_every_job():
    assert _started("[]", event="workflow_dispatch") == set(_JOBS)


def test_dev_red_fix_pr_runs_post_merge_jobs():
    started = _started("[]", event="pull_request", lanes={**_ALL_LANES, "engine": "false", "dev_red_fix": "true"})
    assert {"rust-macos", "rust-arm64", "binaries-x64", "binaries-arm64"} | _ENGINE_NATIVE_JOBS <= started
    assert "app-arm64" not in _JOBS
