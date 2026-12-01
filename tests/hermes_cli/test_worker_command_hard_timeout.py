"""A command runner that keeps writing still ends at ``hard_timeout_s`` (lina#988).

Stall grace only moves when the CLI goes quiet. A CLI that prints every second never goes quiet, so
``state`` has to stop its process group on the hard limit and the end report has to name that limit.
"""

from __future__ import annotations

import json
import os
import signal

import pytest

from hermes_cli.worker.runners.base import Task
from hermes_cli.worker.runners.command import CommandRunner
from tests.hermes_cli.test_worker_runners import Lane
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("posix")  # process groups

_CHATTY = "while true; do echo tick; sleep 1; done"


def _group_gone(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return True
    return False


def _kill_group(pid: int | None) -> None:
    if not pid:
        return
    try:
        os.killpg(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def test_state_stops_a_chatty_cli_at_hard_timeout(tmp_path):
    task = Task("chatty", tmp_path)
    task.work.mkdir()
    runner = CommandRunner("cli", {"argv": ["/bin/sh", "-c", _CHATTY], "access": "workspace-write"},
                           {"hard_timeout_s": 2, "stall_grace_s": 60})
    handle = runner.start(task, "keep writing", None)
    seen: dict[str, str] = {}

    def stalled() -> bool:
        seen["state"] = runner.state(handle)
        return seen["state"] == "stalled"

    try:
        wait_until(stalled, timeout=20, what="state() returns stalled")
        assert seen["state"] == "stalled"
        assert _group_gone(handle.data["pid"])
        assert "tick" in task.path("stdout.1.txt").read_text(encoding="utf-8")
    finally:
        _kill_group(handle.data.get("pid"))


def _pid(lane: Lane, task_id: str) -> int | None:
    path = lane.task_dir(task_id) / "handle.json"
    if not path.exists():
        return None
    return json.loads(path.read_text(encoding="utf-8")).get("pid")


def test_the_end_report_says_the_run_reached_hard_timeout(tmp_path, monkeypatch):
    lane = Lane(tmp_path, monkeypatch, hard=2)
    task_id = lane.submit("chat")
    try:
        assert lane.ended(task_id, 1) == "stalled"
        assert "the run reached hard_timeout_s" in lane.job(task_id)["notice"]
        assert "tick" in (lane.task_dir(task_id) / "stdout.1.txt").read_text(encoding="utf-8")
        assert _group_gone(_pid(lane, task_id))
    finally:
        _kill_group(_pid(lane, task_id))
        lane.launcher.join()
