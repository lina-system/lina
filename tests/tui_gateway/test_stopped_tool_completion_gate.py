"""After Stop, only the isolated Python child drops a late bridge-surface completion."""

from threading import Lock
from types import SimpleNamespace

import pytest

from tui_gateway import server


@pytest.mark.parametrize(("child", "tools", "emitted"), [
    (True, {"read_file", "write_file"}, False),
    (True, {"read_file"}, True),
    (True, {"read_file", "terminal"}, True),
    (False, {"read_file", "write_file"}, True),
    (False, {"read_file"}, True),
], ids=["child-bridge", "child-native", "child-other", "parent-bridge", "parent-native"])
def test_stopped_completion_is_gated_by_child_process(monkeypatch, child, tools, emitted):
    if child:
        monkeypatch.setenv("HERMES_COMPUTE_HOST_CHILD", "1")
    else:
        monkeypatch.delenv("HERMES_COMPUTE_HOST_CHILD", raising=False)
    session = {"session_key": "stored", "history_lock": Lock(), "tool_progress_mode": "all",
               "_turn_cancel_requested": True, "agent": SimpleNamespace(valid_tool_names=tools)}
    events = []
    monkeypatch.setitem(server._sessions, "sid", session)
    monkeypatch.setattr(server, "_emit", lambda name, _sid, payload: events.append((name, payload["tool_id"])))
    monkeypatch.setattr(server, "_publish_session_control_snapshot", lambda *_a, **_k: None)

    server._on_tool_complete("sid", "call-1", "read_file", {"path": "synthetic.txt"}, '{"content": "x"}')

    assert events == ([("tool.complete", "call-1")] if emitted else [])
