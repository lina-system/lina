"""Duplicate result handling and Rust process loss across bridge boundaries."""

import os
import signal
from pathlib import Path
from threading import Event
from time import monotonic
from typing import Literal

import pytest

from tests.tui_gateway._rust_tool_bridge_faults import (
    ANSWER,
    assert_bridge_dispatches,
    fault_dashboard,
    next_turn,
    rust_binary,
    submit,
)
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_rust_tool_bridge_parity import script
from tests.tui_gateway.test_turn_host_parity import _host_pid
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
FIRST_ANSWER = "Both synthetic tools completed."
READ_ID = "call_read_file"
SEARCH_ID = "call_search_files"


@pytest.mark.parametrize("fault", ["same_result", "conflicting_result"])
def test_duplicate_result_has_one_durable_effect_per_slot(
    tmp_path: Path, fault: Literal["same_result", "conflicting_result"],
) -> None:
    same_result = fault == "same_result"
    replies = (Reply(calls=script("two_calls")),)
    if same_result:
        replies += (Reply(text=FIRST_ANSWER),)
    with loopback_model((*replies, Reply(text=ANSWER))) as model:
        with fault_dashboard(tmp_path, model, fault) as ws:
            home = tmp_path / "home"
            submit(ws, "Read and search the synthetic workspace.")
            wait_until((home / "duplicate-sent").is_file, timeout=TIMEOUT, what="duplicate sent in live round")
            finish = ws.finish()
            requests_before_next = len(model.requests)
            assert finish["status"] == ("complete" if same_result else "error")
            assert requests_before_next == len(replies)
            if same_result:
                assert finish["text"] == FIRST_ANSWER
                tool_ids = [m["tool_call_id"] for m in model.requests[1]["messages"] if m["role"] == "tool"]
                assert sorted(tool_ids) == [READ_ID, SEARCH_ID]
            next_turn(ws, model)
            assert_bridge_dispatches(home, ws, ["read_file", "search_files"])
            assert [e["payload"]["status"] for e in ws.events
                    if e.get("session_id") == SID and e["type"] == "message.complete"] == [
                "complete" if same_result else "error", "complete",
            ]
            live = [row for row in stored_rows(home) if row["active"] and row["role"] == "tool"]
            assert sorted(row["tool_call_id"] for row in live) == [READ_ID, SEARCH_ID]
            assert all("Conflicting synthetic result" not in row["content"] for row in live)


@pytest.mark.parametrize("fault", ["reserved", "running", "result_sent"])
def test_rust_death_preserves_only_completed_effects_and_recovers_next_turn(
    tmp_path: Path, fault: Literal["reserved", "running", "result_sent"],
) -> None:
    sent = fault == "result_sent"
    running = fault == "running"
    model_gate = Event()
    replies = (Reply(calls=script("single_read")),)
    if sent:
        replies += (Reply(text="This reply stays blocked until Rust exits.", gate=model_gate),)
    with loopback_model((*replies, Reply(text=ANSWER))) as model:
        with fault_dashboard(tmp_path, model, fault) as ws:
            home = tmp_path / "home"
            binary = rust_binary()
            submit(ws, "Read once before Rust exits.")
            pid = _host_pid(home, "rust", binary)
            if sent:
                # Beginning the follow-up model request proves Rust received the result.
                model.wait_for_requests(2)
            else:
                wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="tool reached its controlled boundary")
            if running:
                ws._until(lambda frame: frame.get("method") == "event"
                          and frame["params"].get("session_id") == SID
                          and frame["params"]["type"] == "tool.progress")
            before_kill = [row for row in stored_rows(home) if row["active"]]
            staged = [row for row in before_kill if row.get("tool_calls")]
            assert [call["id"] for row in staged for call in row["tool_calls"]] == [READ_ID]
            assert [row["tool_call_id"] for row in before_kill if row["role"] == "tool"] == ([READ_ID] if sent else [])
            offset = len(ws.events)
            killed_at = monotonic()
            os.kill(pid, signal.SIGKILL)
            if running:
                assert ws.finish()["status"] == "error"
                # Allow the supervisor's 1s stdout drain and 1s for local event delivery.
                assert monotonic() - killed_at < 2
                assert not (home / "read-returned").exists()
            wait_until(lambda: not Path(f"/proc/{pid}").exists(), timeout=TIMEOUT, what="Rust process reaped")
            (home / "release").touch()
            assert ws.finish()["status"] == "error"
            if sent:
                assert (home / "dead-call-replayed").read_text() == READ_ID
            model_gate.set()
            assert len(model.requests) == len(replies)
            _host_pid(home, "rust", binary, previous=pid)
            next_turn(ws, model)
            assert_bridge_dispatches(home, ws, ["read_file"] if sent or running else [])
            assert len(model.requests) == len(replies) + 1
            assert [e["payload"]["status"] for e in ws.events
                    if e.get("session_id") == SID and e["type"] == "message.complete"] == ["error", "complete"]
            live = [row for row in stored_rows(home) if row["active"] and row["role"] == "tool"]
            if sent or running:
                assert [row["tool_call_id"] for row in live] == [READ_ID]
                assert "Synthetic read." in live[0]["content"]
            elif live:
                # A cancelled reservation can leave a transcript placeholder.
                assert [row["tool_call_id"] for row in live] == [READ_ID]
                assert "Synthetic read." not in live[0]["content"]
            if running:
                assert not [e["type"] for e in ws.events[offset:] if e.get("session_id") == SID
                            and e["type"] in {"tool.progress", "tool.complete"}]
