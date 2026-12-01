"""Inject faults at the tool and pipe boundaries of the existing dashboard harness."""

from __future__ import annotations

import json
import os
import signal
import sys
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from shutil import which
from time import monotonic
from typing import Literal

import pytest

from hermes_state_store import StoreUnavailableError
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway._parity_network_guard import build_network_guard, guarded_arm
from tests.tui_gateway._turn_host_parity_support import ROOT, SID, TIMEOUT, Json, ModelServer
from tests.tui_gateway.test_turn_host_parity import _config
from tests.waiting import wait_until

MODULE = "tests.tui_gateway._rust_tool_bridge_faults"
Fault = Literal[
    "blocked_read", "between_slots", "same_result", "conflicting_result",
    "reserved", "running", "result_sent", "window_close", "mutated_progress",
]
ACTION_BUDGET = 2.0
NEXT_PROMPT = "Continue with a fresh turn."
ANSWER = "Fresh turn completed."


def install_surface() -> None:
    dashboard.install_surface()

    from agent.tool_progress_relay import current_tool_progress
    from run_agent import AIAgent
    from tools.registry import registry

    fault = os.environ["BRIDGE_TEST_FAULT"]
    home = Path.home()
    dispatch = registry.dispatch
    execute = AIAgent._execute_tool_calls

    def await_release() -> None:
        (home / "blocked").touch()
        wait_until((home / "release").is_file, timeout=TIMEOUT, what="test released tool gate")

    def latched_read(name, args, **kwargs):
        result = dispatch(name, args, **kwargs)
        if name == "read_file" and not (home / "blocked").exists():
            progress = current_tool_progress()
            assert progress is not None
            progress(1, 2)
            await_release()
            progress(2, 2)
            (home / "read-returned").touch()
        return result

    if fault in {"blocked_read", "running", "window_close", "mutated_progress"}:
        registry.dispatch = latched_read
    if fault == "window_close":
        def observe_batch(agent, *args, **kwargs):
            try:
                return execute(agent, *args, **kwargs)
            finally:
                (home / "batch-returned").touch()

        AIAgent._execute_tool_calls = observe_batch
    if MODULE not in sys.orig_argv:
        return

    from tui_gateway.host_supervisor import HostSupervisor
    from tui_gateway.rust_host_supervisor import RustHostSupervisor
    from tui_gateway.rust_tool_bridge import RustToolRound

    receive = RustToolRound.receive
    run = RustToolRound._run
    send = HostSupervisor._send_frame
    write = HostSupervisor._write_frame

    def after_reservation(agent, assistant_message, *args, **kwargs):
        if not (home / "blocked").is_file():
            await_release()
        return execute(agent, assistant_message, *args, **kwargs)

    def hold_second_slot(round_, frame: Json, size: int) -> None:
        # Drop slot 1 at the pipe boundary so the reader stays free to receive
        # the interrupt terminal. Only slot 0 can reach the round collector.
        if frame["index"] == 0:
            receive(round_, frame, size)
        else:
            (home / "blocked").touch()

    def observe_interrupt(host: HostSupervisor, proc, frame: Json) -> None:
        write(host, proc, frame)
        if frame["type"] == "interrupt":
            (home / "close-interrupt-sent").touch()

    def observe_worker(round_, calls) -> None:
        try:
            run(round_, calls)
        finally:
            (home / "worker-returned").touch()

    def observe_pipe(host: HostSupervisor, frame: Json) -> None:
        send(host, frame)
        if fault == "mutated_progress" and frame["type"] == "tool.progress":
            # A changed value with the original sequence number is stale.
            send(host, {**frame, "progress": 2.0, "percent": 100})
            (home / "mutated-progress-sent").touch()
        if frame.get("type") != "tool.result":
            return
        if fault in {"same_result", "conflicting_result"} and frame["index"] == 0:
            # Slot 1 is still pending, so both copies reach the same live round.
            duplicate = dict(frame)
            if fault == "conflicting_result":
                duplicate["content"] = "Conflicting synthetic result"
            send(host, duplicate)
            (home / "duplicate-sent").touch()

    RustToolRound._run = observe_worker
    if fault == "between_slots":
        RustToolRound.receive = hold_second_slot
    if fault == "reserved":
        AIAgent._execute_tool_calls = after_reservation
    if fault == "result_sent":
        stdout_lines = RustHostSupervisor._stdout_lines

        def replay_after_exit(host, proc):
            call_line = None
            for line in stdout_lines(host, proc):
                if json.loads(line).get("type") == "tool.call":
                    call_line = line
                yield line
            if call_line is not None and proc.wait(timeout=TIMEOUT) == -signal.SIGKILL:
                # Deliver a buffered duplicate on the original pipe reader after child death.
                host._reader.size = len(call_line.encode("utf-8"))
                yield call_line
                (home / "dead-call-replayed").write_text(json.loads(call_line)["call_id"])

        RustHostSupervisor._stdout_lines = replay_after_exit
    if fault in {"same_result", "conflicting_result", "mutated_progress"}:
        HostSupervisor._send_frame = observe_pipe
    if fault == "window_close":
        HostSupervisor._write_frame = observe_interrupt


@contextmanager
def fault_dashboard(
    root: Path, model: ModelServer, fault: Fault, *, impl: Literal["python", "rust"] = "rust",
) -> Iterator[dashboard.Client]:
    workspace = root / "workspace"
    workspace.mkdir()
    (workspace / "a.txt").write_text("Synthetic read.\n", encoding="utf-8")
    (workspace / "b.txt").write_text("sample hit\n", encoding="utf-8")
    home = root / "home"
    home.mkdir()
    _config(home, workspace, model.url, impl)
    (home / "models_dev_cache.json").write_text('{"parity":{"models":{}}}', encoding="utf-8")
    try:
        store = PROCESS_STORE.app_dsn()
    except StoreUnavailableError:
        PROCESS_STORE.refused_this_test = False
        pytest.fail("Disposable pgvector store required for bridge recovery", pytrace=False)

    guard = build_network_guard(root)
    binary = rust_binary()
    with pytest.MonkeyPatch.context() as patch:
        patch.setattr(dashboard, "MODULE", MODULE)
        with (
            guarded_arm(guard, home, {"BRIDGE_TEST_FAULT": fault}) as env,
            dashboard.dashboard_ws(home, binary, store, env) as ws,
        ):
            ws.rpc("session.create", cwd=str(workspace), messages=[])
            try:
                yield ws
            finally:
                (home / "release").touch()


def settle_within_budget(
    ws: dashboard.Client, *, child_pid: int | None, blocked: str, terminal: bool = True,
) -> None:
    """Require the real terminal event (unless ``terminal`` is false) and, for Stop, the RPC acknowledgement."""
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
        if acknowledged and (status == expected_status or not terminal) and monotonic() <= deadline:
            return
    pytest.fail(
        f"Expected public {expected_status!r} settlement within {ACTION_BUDGET}s while {blocked} "
        f"was pending (acknowledged={acknowledged}, terminal status={status!r})"
    )


def rust_binary() -> Path:
    return Path(which("lina-turn-host") or ROOT / "target/debug/lina-turn-host").resolve(strict=True)


def probe_receipts(home: Path) -> list[Json]:
    return [json.loads(line) for line in (home / "probe.jsonl").read_text().splitlines()]


def assert_bridge_dispatches(home: Path, ws: dashboard.Client, names: list[str]) -> None:
    probes = probe_receipts(home)
    starts = [probe for probe in probes if probe["kind"] == "start"]
    assert [(p["rust"], p["bridge"]) for p in starts] == [(True, "tool_bridge.v1")] * 2, (
        "Both turns must negotiate the Rust tool bridge"
    )
    assert sorted((p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch") == sorted(
        (ws.pid, name) for name in names
    ), "Unexpected tool execution count or owner"


def submit(ws: dashboard.Client, text: str) -> None:
    result = ws.rpc("prompt.submit", session_id=SID, text=text)
    status, isolated = result.get("status"), result.get("turn_isolation")
    assert (status, isolated) == ("streaming", True), f"prompt.submit status={status}, turn_isolation={isolated}"


def next_turn(ws: dashboard.Client, model: ModelServer) -> None:
    def idle(event: Json) -> bool:
        return (event.get("session_id") == SID and event["type"] == "session.info"
                and event["payload"].get("running") is False)

    terminal = max(i for i, event in enumerate(ws.events)
                   if event.get("session_id") == SID and event["type"] == "message.complete")
    if not any(idle(event) for event in ws.events[terminal + 1:]):
        ws._until(lambda frame: frame.get("method") == "event" and idle(frame["params"]))
    offset = len(ws.events)
    submit(ws, NEXT_PROMPT)
    final = ws.finish(offset)
    assert (final["status"], final["text"]) == ("complete", ANSWER), "Fresh turn did not complete as scripted"
    ws.rpc("gateway.ping")
    last_user = next(row for row in reversed(model.requests[-1]["messages"]) if row["role"] == "user")
    assert NEXT_PROMPT in last_user["content"].splitlines(), "Fresh model request did not use the next prompt"
    assert not model.errors, "Unexpected model request"


if __name__ == "__main__":
    dashboard._serve()
