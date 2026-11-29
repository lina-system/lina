"""Window close and advisory progress at the public tool-round boundary."""

from pathlib import Path
from typing import Literal

import pytest

from tests.tui_gateway._rust_tool_bridge_faults import ANSWER, fault_dashboard, probe_receipts, rust_binary, submit
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_rust_tool_bridge_parity import script
from tests.tui_gateway.test_turn_host_parity import _host_pid
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")


@pytest.mark.parametrize("impl", ["python", "rust"])
def test_window_close_while_read_is_held_prevents_late_delivery(tmp_path: Path, impl: Literal["python", "rust"]) -> None:
    with loopback_model((Reply(calls=script("single_read")),)) as model:
        with fault_dashboard(tmp_path, model, "window_close", impl=impl) as ws:
            home = tmp_path / "home"
            submit(ws, "Read once before closing the window.")
            pid = _host_pid(home, impl, rust_binary())
            wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="read blocked in the selected host")
            ws._until(lambda frame: frame.get("method") == "event"
                      and frame["params"].get("session_id") == SID
                      and frame["params"]["type"] == "tool.progress")
            offset = len(ws.events)
            assert ws.rpc("session.close", session_id=SID)["closed"] is True
            assert (home / "close-interrupt-sent").is_file()
            assert not (home / "read-returned").exists()
            (home / "release").touch()
            wait_until((home / "batch-returned").is_file, timeout=TIMEOUT, what="closed turn's tool batch returned")
            ws.rpc("gateway.ping")

            assert not [
                e["type"] for e in ws.events[offset:] if e.get("session_id") == SID
                and e["type"] in {"tool.progress", "tool.complete", "message.complete"}
            ]
        assert len(model.requests) == 1 and not model.errors
        probes = probe_receipts(home)
        assert [(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"] == [
            (True, "tool_bridge.v1") if impl == "rust" else (False, None)
        ]
        assert [(p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch"] == [
            (ws.pid if impl == "rust" else pid, "read_file")
        ]


@pytest.mark.parametrize("impl", ["python", "rust"])
def test_progress_replay_cannot_change_the_read_result(tmp_path: Path, impl: Literal["python", "rust"]) -> None:
    with loopback_model((Reply(calls=script("single_read")), Reply(text=ANSWER))) as model:
        with fault_dashboard(tmp_path, model, "mutated_progress", impl=impl) as ws:
            home = tmp_path / "home"
            submit(ws, "Read once with progress.")
            pid = _host_pid(home, impl, rust_binary())
            wait_until((home / "blocked").is_file, timeout=TIMEOUT, what="read waiting after initial progress")
            assert (home / "mutated-progress-sent").is_file() is (impl == "rust")
            assert len(model.requests) == 1
            assert not [row["role"] for row in stored_rows(home) if row["active"] and row["role"] == "tool"]
            (home / "release").touch()
            final = ws.finish()
            assert (final["status"], final["text"]) == ("complete", ANSWER)
            ws.rpc("gateway.ping")

            updates = [e["payload"]["progress"] for e in ws.events
                       if e.get("session_id") == SID and e["type"] == "tool.progress"]
            assert updates == [1.0, 2.0]
            assert len(model.requests) == 2 and not model.errors
            durable = [r["content"] for r in stored_rows(home) if r["active"] and r["role"] == "tool"]
            forwarded = [r["content"] for r in model.requests[1]["messages"] if r["role"] == "tool"]
            assert len(durable) == 1
            assert durable == forwarded
            assert "Synthetic read." in durable[0]
        probes = probe_receipts(home)
        assert [(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"] == [
            (True, "tool_bridge.v1") if impl == "rust" else (False, None)
        ]
        assert [(p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch"] == [
            (ws.pid if impl == "rust" else pid, "read_file")
        ]
