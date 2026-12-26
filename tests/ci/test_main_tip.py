"""The newest commit of main never stays without a verdict."""

from datetime import datetime, timedelta, timezone

import pytest

from scripts.ci.main_tip import check

NOW = datetime(2026, 12, 26, 12, 0, tzinfo=timezone.utc)
TIP = "a" * 40


def run(conclusion, event="push", attempt=1):
    return {"id": 7, "event": event, "conclusion": conclusion, "run_attempt": attempt}


def act(runs, age=timedelta(minutes=30), tips=(TIP,)):
    writes, seen = [], list(tips)

    def api(path, method="GET", body=None):
        if method == "POST":
            writes.append((path.removeprefix("repos/o/r/actions/"), body))
            return {}
        if path == "repos/o/r/commits/main":
            return {"sha": seen.pop(0) if len(seen) > 1 else seen[0], "commit": {"committer": {"date": (NOW - age).isoformat()}}}
        assert f"head_sha={TIP}" in path and "branch=main" in path
        return {"workflow_runs": runs if "/ci.yml/" in path else [run("success")]}

    check(api, "o/r", "main", NOW)
    return writes


@pytest.mark.parametrize("runs", [
    [run(None)], [run("failure")], [run("success")], [run("cancelled"), run(None, "workflow_dispatch")],
])
def test_a_running_or_decided_tip_is_left_alone(runs):
    assert act(runs) == []


@pytest.mark.parametrize("runs", [[], [run("success", "schedule")]])
def test_a_tip_without_a_run_gets_one(runs):
    assert act(runs) == [("workflows/ci.yml/dispatches", {"ref": "main"})]


def test_a_cancelled_push_run_is_repeated_once():
    assert act([run("cancelled")]) == [("runs/7/rerun", None)]
    assert act([run("cancelled", attempt=2)]) == []


def test_a_cancelled_replacement_is_repeated_once():
    assert act([run("cancelled", "workflow_dispatch")]) == [("runs/7/rerun", None)]
    assert act([run("cancelled", "workflow_dispatch", attempt=2)]) == []


def test_the_push_run_is_repeated_before_its_replacement():
    assert act([{**run("cancelled", "workflow_dispatch"), "id": 8}, run("cancelled")]) == [("runs/7/rerun", None)]


def test_a_fresh_merge_is_left_alone():
    assert act([], age=timedelta(minutes=9)) == []


@pytest.mark.parametrize("runs", [[], [run("cancelled")]])
def test_a_merge_during_the_check_stops_the_write(runs):
    """A run for the old commit would replace the waiting run of the new one."""
    assert act(runs, tips=(TIP, "b" * 40)) == []
