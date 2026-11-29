"""A restarted parent can only report the outcomes in its durable transcript."""

import json
from pathlib import Path
from threading import Event

import pytest

from hermes_state import SessionDB
from tui_gateway import server
from tui_gateway.turn_marker import record_turn_start


@pytest.mark.parametrize("deferred", [False, True], ids=["manual", "auto-continue"])
def test_resume_reports_unanswered_bridge_calls_without_dispatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, deferred: bool,
) -> None:
    key = "interrupted-bridge"
    db_path = tmp_path / "state.db"
    with SessionDB(db_path) as writer:
        writer.create_session(key, source="desktop")
        writer.update_session_tool_names(key, {"tools": ["read_file", "search_files"]})
        writer.append_message(key, "user", "Find the two sample files.")
        writer.append_message(key, "assistant", "", finish_reason="tool_calls", tool_calls=[
            {"id": "read", "type": "function", "function": {"name": "read_file", "arguments": "{}"}},
            {"id": "search", "type": "function", "function": {"name": "search_files", "arguments": "{}"}},
        ])
        if deferred:
            writer.append_message(key, "tool", '{"content":"sample"}', tool_call_id="read", tool_name="read_file")
            record_turn_start(tmp_path, key, "Find the two sample files.")

    hydrated = Event()
    dispatches: list[str] = []

    def queue_work(_target, *, name: str):
        dispatches.append(name)
        return hydrated

    with SessionDB(db_path) as reader:
        monkeypatch.setattr(server, "_get_db", lambda: reader)
        monkeypatch.setattr(server, "_hermes_home", tmp_path)
        monkeypatch.setattr(server, "_profile_home", lambda _: None)
        monkeypatch.setattr(server, "_default_session_cwd", lambda: str(tmp_path))
        monkeypatch.setattr(server, "_enable_gateway_prompts", lambda: None)
        monkeypatch.setattr(server, "_schedule_session_cap_enforcement", lambda: None)
        monkeypatch.setattr(server, "_schedule_agent_build", lambda _: None)
        monkeypatch.setattr(server, "_prewarm_session_agent", lambda *_: hydrated.set())
        monkeypatch.setattr(server, "_emit", lambda *_: None)
        monkeypatch.setattr(server, "_auto_continue_config", lambda: (True, 3600, 2))
        monkeypatch.setattr(server, "_start_session_work", queue_work)

        response = server.handle_request({"id": "resume", "method": "session.resume", "params": {
            "session_id": key, "source": "desktop", "defer_history": deferred, "omit_messages": deferred,
        }})
        assert "error" not in response, response
        sid = response["result"]["session_id"]
        try:
            if deferred:
                assert hydrated.wait(5)
            assert dispatches == []
            results = {m["tool_call_id"]: m for m in server._sessions[sid]["history"] if m["role"] == "tool"}
            assert set(results) == {"read", "search"}
            assert json.loads(results["search"]["content"])["code"] == "outcome_unknown"
            if deferred:
                assert json.loads(results["read"]["content"]) == {"content": "sample"}
            else:
                assert json.loads(results["read"]["content"])["code"] == "outcome_unknown"
            stored = reader.get_messages_as_conversation(key)
            assert [m["tool_call_id"] for m in stored if m["role"] == "tool"] == (["read"] if deferred else [])
        finally:
            server._sessions.pop(sid, None)
