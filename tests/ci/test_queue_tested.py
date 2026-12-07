"""A merge-queue entry skips only the jobs its pull request head already passed on the same tree
(scripts/ci/queue_tested.py, .github/workflows/ci.yml).
"""

from __future__ import annotations

from pathlib import Path

import pytest
from ruamel.yaml import YAML

from scripts.ci.queue_tested import passed_on_this_tree
from tests.ci import _gha_expr as gha

_REPO = Path(__file__).resolve().parents[2]
_JOBS = YAML(typ="safe").load((_REPO / ".github/workflows/ci.yml").read_text(encoding="utf-8-sig"))["jobs"]
_ALL_LANES = {"core": "true", "macos": "true", "helper": "true", "ci_scripts": "true", "app": "true"}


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


def _started(tested: str, detect: str = "success") -> set[str]:
    ctx = {"github": {"event_name": "merge_group"},
           "needs": {"detect": {"result": detect, "outputs": {**_ALL_LANES, "tested": tested}}},
           "__status__": {"cancelled": False}}
    return {key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}


def test_the_queue_skips_exactly_the_jobs_named_as_passed():
    everything = _started("[]")
    assert {"rust", "rust-macos", "app", "helper-macos", "ci-scripts"} <= everything
    assert everything - _started('["Rust tests (macOS)", "App (build, test and capture)"]') == {"rust-macos", "app"}


def test_lint_and_diff_checks_run_on_every_entry():
    names = [job["name"] for job in _JOBS.values()]
    assert {"lint", "diff-checks", "detect"} <= _started(str(names).replace("'", '"'))


def test_a_failed_detect_skips_nothing():
    ctx = {"github": {"event_name": "merge_group"}, "needs": {"detect": {"result": "failure", "outputs": {}}},
           "__status__": {"cancelled": False}}
    assert {"rust", "rust-macos", "app", "ci-scripts"} <= {
        key for key, job in _JOBS.items() if gha.condition(job.get("if", "true"), ctx)}
