"""scripts/release/ci_passed.py: a release tag waits for a green nightly on the trunk and a full CI run of its commit."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts" / "release"))

from ci_passed import problem


def run(event, conclusion, status="completed"):
    return {"event": event, "status": status, "conclusion": conclusion, "html_url": "u"}


GREEN = [run("schedule", "success")]


@pytest.mark.parametrize("event", ["schedule", "workflow_dispatch"])
def test_a_full_run_of_the_commit_and_a_green_nightly_allow_the_release(event):
    assert problem([run("push", "success"), run(event, "success")], GREEN) is None


@pytest.mark.parametrize("tag_runs", [
    [],
    # A push and a queue entry skip macOS jobs, so their green is not enough.
    [run("merge_group", "success"), run("push", "success")],
    [run("workflow_dispatch", "failure")],
])
def test_a_commit_without_a_passed_full_run_fails(tag_runs):
    assert "no nightly or manual CI run passed" in problem(tag_runs, GREEN)


def test_a_red_nightly_blocks_even_a_green_commit_and_a_cancelled_one_does_not_count():
    tag = [run("workflow_dispatch", "success")]
    assert "nightly CI run is red" in problem(tag, [run("schedule", "failure"), run("schedule", "success")])
    assert problem(tag, [run("schedule", None, "in_progress"), run("schedule", "cancelled"), *GREEN]) is None


# After the trunk is renamed, its first nightly has not run yet: a green commit still waits for one.
@pytest.mark.parametrize("nightly", [[], [run("schedule", None, "in_progress"), run("schedule", "cancelled")]])
def test_a_trunk_with_no_finished_nightly_blocks_the_release(nightly):
    assert "no nightly CI run has finished" in problem([run("workflow_dispatch", "success")], nightly)


def test_a_running_full_run_is_named_and_unreadable_runs_fail():
    assert "still going" in problem([run("workflow_dispatch", None, "in_progress")], GREEN)
    assert "not a list of runs" in problem({"workflow_runs": []}, GREEN)
