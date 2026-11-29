"""Stop releases a negotiated bridge turn while its read is blocked."""

import json
from pathlib import Path
from time import monotonic

import pytest

from tests.tui_gateway._rust_tool_bridge_faults import ANSWER, assert_bridge_dispatches, fault_dashboard, next_turn, submit
from tests.tui_gateway._rust_tool_bridge_ws import Client
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_rust_tool_bridge_parity import script
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
STOP_BUDGET = 2.0


def _stop_while_blocked(ws: Client) -> tuple[bool, bool]:
    """Read both Stop acknowledgement and public terminal event under one budget."""
    ws.sequence += 1
    ws.connection.send(json.dumps({
        "jsonrpc": "2.0", "id": ws.sequence, "method": "session.interrupt",
        "params": {"session_id": SID},
    }))
    deadline = monotonic() + STOP_BUDGET
    acknowledged = settled = False
    while not (acknowledged and settled) and (remaining := deadline - monotonic()) > 0:
        try:
            frame = json.loads(ws.connection.recv(timeout=remaining))
        except TimeoutError:
            break
        if frame.get("id") == ws.sequence:
            assert frame.get("result", {}).get("status") == "interrupted"
            acknowledged = True
        if frame.get("method") == "event":
            event = frame["params"]
            ws.events.append(event)
            if event.get("session_id") == SID and event["type"] == "message.complete":
                settled = True
    return acknowledged, settled


def test_stop_settles_blocked_read_and_fences_late_events(tmp_path: Path) -> None:
    with loopback_model((Reply(calls=script("single_read")), Reply(text=ANSWER))) as model:
        with fault_dashboard(tmp_path, model, "blocked_read") as ws:
            home = tmp_path / "home"
            submit(ws, "Run one read, then stop.")
            wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="admitted read blocked")
            # Prove the reporter works before checking that Stop fences its second update.
            ws._until(lambda frame: frame.get("method") == "event"
                      and frame["params"]["type"] == "tool.progress"
                      and frame["params"].get("session_id") == SID
                      and frame["params"]["payload"]["progress"] == 1)
            offset = len(ws.events)
            acknowledged, settled = _stop_while_blocked(ws)
            assert len(model.requests) == 1
            (home / "release").touch()
            ws.finish()
            wait_until((home / "worker-returned").is_file, timeout=TIMEOUT, what="blocked read returned")
            next_turn(ws, model)

            late = [event["type"] for event in ws.events[offset:]
                    if event.get("session_id") == SID and event["type"] in {"tool.progress", "tool.complete"}]
            statuses = [event["payload"]["status"] for event in ws.events
                        if event.get("session_id") == SID and event["type"] == "message.complete"]
            assert len(model.requests) == 2
            assert_bridge_dispatches(home, ws, ["read_file"])
            assert (acknowledged, settled, statuses, late) == (True, True, ["interrupted", "complete"], []), (
                f"Stop acknowledged={acknowledged}, settled within two seconds={settled}, "
                f"terminal statuses={statuses}, late public tool events={late}"
            )


def test_stop_between_slots_prevents_both_dispatches(tmp_path: Path) -> None:
    with loopback_model((Reply(calls=script("two_calls")), Reply(text=ANSWER))) as model:
        with fault_dashboard(tmp_path, model, "between_slots") as ws:
            home = tmp_path / "home"
            submit(ws, "Read and search in one bridged round.")
            wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="second slot held at the pipe boundary")
            assert _stop_while_blocked(ws) == (True, True)
            assert ws.finish()["status"] == "interrupted"
            next_turn(ws, model)

            assert_bridge_dispatches(home, ws, [])
            assert len(model.requests) == 2
            assert not [e["type"] for e in ws.events if e.get("session_id") == SID
                        and e["type"] in {"tool.start", "tool.progress", "tool.complete"}]
            assert not [r["role"] for r in stored_rows(home) if r["active"] and (r["role"] == "tool" or r.get("tool_calls"))]
