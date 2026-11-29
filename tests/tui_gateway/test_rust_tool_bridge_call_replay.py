"""A repeated call on the same live pipe observes one durable tool outcome."""

import json
from threading import Event

import pytest

from tests.tui_gateway.test_rust_tool_bridge import admitted, begin, call, ingress, turn
from tests.waiting import wait_until

__all__ = ["admitted", "turn"]
pytestmark = [pytest.mark.platforms("linux"), pytest.mark.usefixtures("real_build_revision")]


def test_running_replay_joins_and_saved_replay_resends_one_result(admitted, monkeypatch):
    host, db = begin(admitted)
    entered, release = Event(), Event()
    effects = []

    def read_once(name, args, task_id, **kwargs):
        effects.append((name, task_id))
        entered.set()
        assert release.wait(5)
        return "synthetic result"

    monkeypatch.setattr("model_tools.handle_function_call", read_once)
    first = call()
    ingress(host, first)
    try:
        assert entered.wait(5)
        ingress(host, first.copy())
    finally:
        release.set()

    def results():
        frames = map(json.loads, host._proc.stdin.getvalue().splitlines())
        return [frame for frame in frames if frame["type"] == "tool.result"]

    wait_until(lambda: len(results()) == 1, timeout=5, what="first durable tool result")
    ingress(host, first.copy())
    saved, replay = results()
    assert saved == replay
    assert saved["call_id"] == first["call_id"]
    assert effects == [("read_file", "stored")]
    assert [r["content"] for r in db.get_messages_as_conversation("stored") if r["role"] == "tool"] == [
        saved["content"]
    ]
