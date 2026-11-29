"""Public turn settlement while a bridged write's edit snapshot is pending."""

from __future__ import annotations

import json
import os
import signal
from pathlib import Path
from time import monotonic
from typing import Final

import pytest

from hermes_state_store import StoreUnavailableError
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway._parity_network_guard import build_network_guard, guarded_arm
from tests.tui_gateway._rust_tool_bridge_faults import rust_binary, submit
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Json, Reply, loopback_model
from tests.tui_gateway.test_turn_host_parity import _config, _host_pid
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
ACTION_BUDGET: Final = 2.0
TARGET: Final = "synthetic-note.txt"
TOOL_EVENTS: Final = frozenset({"tool.start", "tool.progress", "tool.complete"})


def install_surface() -> None:
    from agent import display
    from tui_gateway.rust_tool_bridge import RustToolRound

    dashboard.ADMITTED = (*dashboard.ADMITTED, "write_file")
    dashboard.install_surface()
    home = Path.home()
    capture = display.capture_local_edit_snapshot
    run_round = RustToolRound._run

    def slow_snapshot(
        tool_name: str, function_args: Json | None, *, task_id: str | None = None,
    ) -> display.LocalEditSnapshot | None:
        if tool_name == "write_file" and function_args and function_args.get("path") == TARGET:
            (home / "snapshot-entered").touch()
            try:
                wait_until((home / "release-snapshot").is_file, timeout=TIMEOUT, what="test released snapshot")
                return capture(tool_name, function_args, task_id=task_id)
            finally:
                (home / "snapshot-exited").touch()
        return capture(tool_name, function_args, task_id=task_id)

    def observe_round(round_, calls) -> None:
        try:
            run_round(round_, calls)
        finally:
            (home / "round-exited").touch()

    display.capture_local_edit_snapshot = slow_snapshot
    RustToolRound._run = observe_round


def _settle_within_budget(ws: dashboard.Client, *, child_pid: int | None) -> None:
    """Require the real terminal event and, for Stop, the matching RPC acknowledgement."""
    deadline = monotonic() + ACTION_BUDGET
    request_id = None
    if child_pid is None:
        ws.sequence += 1
        request_id = ws.sequence
        ws.connection.send(json.dumps({
            "jsonrpc": "2.0", "id": request_id, "method": "session.interrupt",
            "params": {"session_id": SID},
        }))
    else:
        os.kill(child_pid, signal.SIGKILL)

    expected_status = "interrupted" if child_pid is None else "error"
    acknowledged = request_id is None
    status = None
    while (remaining := deadline - monotonic()) > 0:
        try:
            frame = json.loads(ws.connection.recv(timeout=remaining))
        except TimeoutError:
            break
        if request_id is not None and frame.get("id") == request_id:
            assert frame.get("result", {}).get("status") == "interrupted", frame
            acknowledged = True
        if frame.get("method") == "event":
            event = frame["params"]
            ws.events.append(event)
            if event.get("session_id") == SID and event["type"] == "message.complete":
                status = event["payload"]["status"]
                assert status == expected_status
        if acknowledged and status == expected_status and monotonic() <= deadline:
            return
    pytest.fail(
        f"Expected public {expected_status!r} settlement within {ACTION_BUDGET}s while the snapshot "
        f"was pending (acknowledged={acknowledged}, terminal status={status!r})"
    )


@pytest.mark.parametrize("kill_child", [False, True], ids=["session-interrupt", "child-death"])
def test_turn_settles_while_write_snapshot_is_pending(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, kill_child: bool,
) -> None:
    home = tmp_path / "home"
    workspace = tmp_path / "workspace"
    home.mkdir()
    workspace.mkdir()
    release = home / "release-snapshot"
    snapshot_exited = home / "snapshot-exited"
    target = workspace / TARGET
    target.write_text("Synthetic before.\n", encoding="utf-8")
    call: Json = {
        "id": "call_slow_snapshot",
        "type": "function",
        "function": {
            "name": "write_file",
            "arguments": json.dumps({"path": TARGET, "content": "Synthetic after.\n"}),
        },
    }
    try:
        store = PROCESS_STORE.app_dsn()
    except StoreUnavailableError:
        PROCESS_STORE.refused_this_test = False
        pytest.fail("Disposable pgvector store required for bridge snapshot settlement", pytrace=False)

    binary = rust_binary()
    guard = build_network_guard(tmp_path)
    monkeypatch.setattr(dashboard, "MODULE", __name__)
    with loopback_model((Reply(calls=(call,)),)) as model:
        _config(home, workspace, model.url, "rust")
        (home / "models_dev_cache.json").write_text('{"parity":{"models":{}}}', encoding="utf-8")
        with guarded_arm(guard, home, {}) as env, dashboard.dashboard_ws(home, binary, store, env) as ws:
            try:
                ws.rpc("session.create", cwd=str(workspace), messages=[])
                offset = len(ws.events)
                submit(ws, "Update the synthetic note.")
                pid = _host_pid(home, "rust", binary)
                wait_until((home / "snapshot-entered").is_file, timeout=TIMEOUT, what="write snapshot entered")

                _settle_within_budget(ws, child_pid=pid if kill_child else None)
                assert not snapshot_exited.exists(), "Snapshot must still be pending at public settlement"
            finally:
                release.touch()

            wait_until(snapshot_exited.is_file, timeout=TIMEOUT, what="write snapshot exited")
            wait_until((home / "round-exited").is_file, timeout=TIMEOUT, what="bridged tool round exited")
            ws.rpc("gateway.ping")  # Collect tool lifecycle frames through the worker's return.
            late = [event["type"] for event in ws.events[offset:]
                    if event.get("session_id") == SID and event["type"] in TOOL_EVENTS]
            assert late == [], f"Cancelled snapshot emitted public tool events: {late}"


if __name__ == "__main__":
    dashboard._serve()
