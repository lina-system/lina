"""scripts/release/ci_passed.py: a release tag waits for a green last full run on the trunk and a full CI run of its commit."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts" / "release"))

from ci_passed import problem


def run(event, conclusion, status="completed", created_at="2026-12-19T00:00:00Z"):
    return {"event": event, "status": status, "conclusion": conclusion, "html_url": "u", "created_at": created_at}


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
    assert "last nightly or manual CI run is red" in problem(tag, [run("schedule", "failure"), run("schedule", "success")])
    assert problem(tag, [run("schedule", None, "in_progress"), run("schedule", "cancelled"), *GREEN]) is None


# The trunk's nightly and manual runs are read separately; the newest finished one decides, whichever event it is.
def test_a_manual_run_on_the_trunk_stands_in_for_the_nightly():
    tag = [run("workflow_dispatch", "success")]
    manual = [run("workflow_dispatch", "success", created_at="2026-12-19T04:00:00Z")]
    assert problem(tag, [], manual) is None
    assert problem(tag, [run("schedule", "failure", created_at="2026-12-18T17:17:00Z")], manual) is None


def test_a_newer_red_full_run_blocks_and_push_or_queue_runs_never_count():
    tag = [run("workflow_dispatch", "success")]
    old_green = [run("workflow_dispatch", "success", created_at="2026-12-19T04:00:00Z")]
    red_nightly = [run("schedule", "failure", created_at="2026-12-19T17:17:00Z")]
    assert "is red" in problem(tag, red_nightly, old_green)
    assert "is red" in problem(tag, old_green, [run("workflow_dispatch", "failure", created_at="2026-12-19T05:00:00Z")])
    later = [run(event, "success", created_at="2026-12-19T18:00:00Z") for event in ("push", "merge_group")]
    assert "is red" in problem(tag, red_nightly, later)
    assert "no nightly or manual CI run has finished" in problem(tag, later)


# After the trunk is renamed, its first nightly has not run yet: a green commit still waits for a full run there.
@pytest.mark.parametrize("trunk", [[], [run("schedule", None, "in_progress"), run("workflow_dispatch", "cancelled")]])
def test_a_trunk_with_no_finished_full_run_blocks_the_release(trunk):
    assert "no nightly or manual CI run has finished" in problem([run("workflow_dispatch", "success")], trunk, [])


def test_a_running_full_run_is_named_and_unreadable_runs_fail():
    assert "still going" in problem([run("workflow_dispatch", None, "in_progress")], GREEN)
    assert "not a list of runs" in problem({"workflow_runs": []}, GREEN)
    assert "not a list of runs" in problem([], GREEN, {"workflow_runs": []})
