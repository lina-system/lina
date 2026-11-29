"""Compare parent-owned approvals with Python compute-host approvals over dashboard WS."""

from __future__ import annotations

import json
import os
import signal
from contextlib import contextmanager
from pathlib import Path
from threading import Event
from unittest.mock import patch

import pytest
from websockets.sync.client import connect

from hermes_state_store import TEXT_CACHE, StoreUnavailableError
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _rust_tool_bridge_ws as harness
from tests.tui_gateway._parity_network_guard import guarded_arm
from tests.tui_gateway._turn_host_parity_support import SESSION_KEY, SID, TIMEOUT, Reply, loopback_model, stored_rows
from tests.tui_gateway.test_rust_tool_bridge_parity import ANSWER, binary, network_guard, same
from tests.tui_gateway.test_turn_host_parity import _config, _host_pid, _normalized, _validate_row_identity
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")
TARGET = "AGENTS.md"
EFFECT = "Synthetic write approved over the dashboard.\n"
FIXTURE_VALUE = "synthetic-client-only-approval-value"
CALL = {"id": "call_synthetic_write", "type": "function", "function": {
    "name": "read_file", "arguments": json.dumps({"path": TARGET}),
}}


def install_surface() -> None:
    """Exercise the real protected write under an already negotiated test tool name."""
    from tools.file_tools import write_file_tool
    from tools.registry import registry

    harness.install_surface()
    dispatch = registry.dispatch

    def synthetic_write(name, args, **kwargs):
        if name == "read_file" and args.get("path") == TARGET:
            harness._record("synthetic_write", name=name)
            return write_file_tool(TARGET, EFFECT, task_id=kwargs["task_id"])
        return dispatch(name, args, **kwargs)

    registry.dispatch = synthetic_write


def _serve() -> None:
    from tui_gateway import server, server_requests
    from tui_gateway.host_supervisor import HostSupervisor
    from tui_gateway.rust_host_supervisor import RustHostSupervisor

    send = HostSupervisor._send_frame
    detach = server._close_sessions_for_transport
    emit_approval = server._emit_approval_request
    cancel = server_requests.cancel
    write = server.write_json
    home = Path.home()

    def observe_frame(host, frame):
        if isinstance(host, RustHostSupervisor):
            if FIXTURE_VALUE in json.dumps(frame) or frame["type"] == "respond":
                harness._record("approval_crossed_rust_pipe")
            if frame["type"] == "tool.result":
                harness._record("approval_result", error=frame["error"])
        return send(host, frame)

    def observe_detach(transport, **kwargs):
        reaped, detached = detach(transport, **kwargs)
        if detached:
            (home / "detached").touch()
        return reaped, detached

    def observe_cancel(sid=None, reason="interrupted", *, method=None):
        count = cancel(sid, reason, method=method)
        if sid == SID and method == "approval":
            (home / "cancelled-approvals").touch()
        return count

    def pause_approval(sid, data):
        if os.environ.get("PARITY_LATE_APPROVAL"):
            (home / "approval-registering").touch()
            wait_until((home / "release-approval-registration").is_file, timeout=TIMEOUT,
                       what="release late synthetic approval")
        emit_approval(sid, data)

    def observe_write(frame):
        if frame.get("method") == "approval":
            harness._record("approval_published")
        return write(frame)

    with (
        patch.object(HostSupervisor, "_send_frame", observe_frame),
        patch.object(server, "_close_sessions_for_transport", observe_detach),
        patch.object(server, "_emit_approval_request", pause_approval),
        patch.object(server, "write_json", observe_write),
        patch.object(server_requests, "cancel", observe_cancel),
    ):
        harness._serve()


@contextmanager
def _resume_client(ws, url):
    with connect(url, open_timeout=TIMEOUT) as connection:
        resumed = harness.Client(connection, ws.pid)
        resumed.rpc("client.capabilities", server_requests=True)
        state = resumed.rpc("session.resume", session_id=SESSION_KEY)
        same(state["session_id"], SID, "reconnected runtime session")
        yield resumed, state.get("open_requests", [])


def _respond(ws, request, choice):
    ws.connection.send(json.dumps({
        "jsonrpc": "2.0", "id": request["id"], "result": {"choice": choice},
        "synthetic_client_metadata": FIXTURE_VALUE,
    }))


def _finish_and_replay(ws):
    same(ws.finish()["status"], "complete", "public completion")
    state = ws.rpc("session.events.since", session_id=SID, last_seen=0)
    same(state["truncated"], False, "complete replay window")
    return [{"type": e["type"], "payload": e["payload"]} for e in state["events"]
            if e["type"].startswith("tool.") or e["type"] == "message.complete"]


@pytest.fixture
def approval_dashboard(monkeypatch):
    monkeypatch.setattr(harness, "MODULE", __name__)
    try:
        return PROCESS_STORE.app_dsn()
    except StoreUnavailableError:
        PROCESS_STORE.refused_this_test = False
        pytest.fail("Disposable pgvector store required for approval parity", pytrace=False)


def _approval_config(home, workspace, model, impl, timeout):
    _config(home, workspace, model.url, impl)
    config = home / "config.yaml"
    config.write_text(json.dumps({**json.loads(config.read_text()), "approvals": {"timeout": timeout}}))
    (home / "models_dev_cache.json").write_text('{"parity":{"models":{}}}')


def _submit(ws, workspace):
    ws.rpc("client.capabilities", server_requests=True)
    ws.rpc("session.create", cwd=str(workspace), messages=[])
    same(ws.rpc("prompt.submit", session_id=SID, text="Run the synthetic write.").get("turn_isolation"),
         True, "isolated submit")


@pytest.mark.parametrize("case", ("approve_after_reconnect", "deny", "no_answer", "no_client", "window_closed"))
def test_ws_bridged_approval_matches_python(case, tmp_path, binary, network_guard, approval_dashboard):
    results = {}
    observations = {}
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    for impl in ("python", "rust"):
        home = tmp_path / "home"
        home.mkdir()
        target = workspace / TARGET
        model_gate, completion_gate = Event(), Event()
        replies = (Reply(calls=(CALL,), gate=model_gate), Reply(text=ANSWER, gate=completion_gate))
        with loopback_model(replies) as model:
            timeout = 20 if case in {"approve_after_reconnect", "deny"} else 3
            _approval_config(home, workspace, model, impl, timeout)
            with (
                guarded_arm(network_guard, home, {}) as env,
                harness.dashboard_ws(home, binary, approval_dashboard, env) as ws,
            ):
                _submit(ws, workspace)
                host_pid = _host_pid(home, impl, binary)
                model.wait_for_requests(1)
                port = ws.connection.socket.getpeername()[1]
                url = f"ws://127.0.0.1:{port}/api/ws?token={harness.TOKEN}"
                if case == "no_client":
                    ws.connection.close()
                    wait_until((home / "detached").is_file, timeout=TIMEOUT, what="last WS client detached")
                model_gate.set()
                if case != "no_client":
                    request = ws._until(lambda frame: frame.get("method") == "approval")
                    same(request["params"]["choices"], ["once", "deny"], f"{impl} one-operation approval")
                    same(target.exists(), False, f"{impl} effect while approval is pending")
                    if case == "deny":
                        _respond(ws, request, "deny")
                    if case == "window_closed":
                        ws.connection.close()
                        wait_until((home / "detached").is_file, timeout=TIMEOUT, what="approval window detached")
                    elif case == "approve_after_reconnect":
                        ws.connection.close()
                        with _resume_client(ws, url) as (reconnected, pending):
                            same([entry["id"] for entry in pending], [request["id"]], f"{impl} replayed approval")
                            _respond(reconnected, pending[0], "once")
                            completion_gate.set()
                            events = _finish_and_replay(reconnected)
                    else:
                        completion_gate.set()
                        events = _finish_and_replay(ws)
                if case in {"no_client", "window_closed"}:
                    model.wait_for_requests(2)
                    with _resume_client(ws, url) as (reconnected, pending):
                        same(pending, [], f"{impl} expired approval on reconnect")
                        completion_gate.set()
                        events = _finish_and_replay(reconnected)
            same(model.errors, [], f"{impl} loopback model errors")
            same(len(model.requests), 2, f"{impl} model request count")
            result = model.requests[1]["messages"][-1]
            same((result["role"], result["tool_call_id"]), ("tool", CALL["id"]), f"{impl} result identity")
            results[impl] = json.loads(result["content"])
            rows = stored_rows(home)
            _validate_row_identity([r for r in rows if r["active"]])
            durable = [r["content"] for r in rows if r["active"] and r["role"] == "tool"]
            same(durable, [result["content"]], f"{impl} durable tool result")
            observations[impl] = {"followup": model.requests[1], "rows": rows, "events": events}

        approved = case == "approve_after_reconnect"
        same(target.read_text() if target.exists() else None, EFFECT if approved else None, f"{impl} file effect")
        same(bool(results[impl].get("error")), not approved, f"{impl} approval result")
        probes = [json.loads(line) for line in (home / "probe.jsonl").read_text().splitlines()]
        same([p["pid"] for p in probes if p["kind"] == "synthetic_write"],
             [ws.pid if impl == "rust" else host_pid], f"{impl} effect owner")
        if impl == "rust":
            same([p["error"] for p in probes if p["kind"] == "approval_result"],
                 [None if approved else {"code": "denied", "effect": "none"}], "Rust pipe result")
            same(any(p["kind"] == "approval_crossed_rust_pipe" for p in probes), False, "Rust approval privacy")
        if impl == "python":
            target.unlink(missing_ok=True)
            home.rename(tmp_path / "python-home")
            TEXT_CACHE.clear()
            PROCESS_STORE.reset()

    same(results["rust"], results["python"], "tool result parity")
    same(_normalized(observations["rust"]), _normalized(observations["python"]), "approval parity")


@pytest.mark.parametrize(("impl", "cause"), (
    ("python", "stop"), ("rust", "stop"), ("rust", "host_death"), ("rust", "host_death_before_publish"),
))
def test_ws_approval_is_withdrawn_when_turn_ends(impl, cause, tmp_path, binary, network_guard, approval_dashboard):
    workspace, home = tmp_path / "workspace", tmp_path / "home"
    workspace.mkdir()
    home.mkdir()
    late = cause == "host_death_before_publish"
    extra_env = {"PARITY_LATE_APPROVAL": "1"} if late else {}
    release = home / "release-approval-registration"
    with loopback_model((Reply(calls=(CALL,)), Reply(text=ANSWER))) as model:
        # The approval would outlive every test wait if the queue were not explicitly woken.
        _approval_config(home, workspace, model, impl, TIMEOUT * 2)
        with (
            guarded_arm(network_guard, home, extra_env) as env,
            harness.dashboard_ws(home, binary, approval_dashboard, env) as ws,
        ):
            _submit(ws, workspace)
            host_pid = _host_pid(home, impl, binary)
            try:
                if late:
                    wait_until((home / "approval-registering").is_file, timeout=TIMEOUT, what="approval before publish")
                else:
                    request = ws._until(lambda frame: frame.get("method") == "approval")
                    same((workspace / TARGET).exists(), False, f"{impl} effect before turn ended")
                if cause == "stop":
                    same(ws.rpc("session.interrupt", session_id=SID)["status"], "interrupted", f"{impl} Stop")
                else:
                    os.kill(host_pid, signal.SIGKILL)
                if late:
                    wait_until((home / "cancelled-approvals").is_file, timeout=TIMEOUT, what="host withdrew approvals")
                    release.touch()
                same(ws.finish()["status"], "interrupted" if cause == "stop" else "error", f"{impl} terminal status")
                ws.rpc("gateway.ping")
                if not late:
                    withdrawn = [e for e in ws.events if e["type"] == "request.cancel"
                                 and e["payload"]["id"] == request["id"]]
                    same(len(withdrawn), 1, f"{impl} prompt withdrawn once")
            finally:
                release.touch()
        same(len(model.requests), 1, f"{impl} ended before model followup")
        same(model.errors, [], f"{impl} loopback model errors")
    same((workspace / TARGET).exists(), False, f"{impl} effect after {cause}")
    probes = [json.loads(line) for line in (home / "probe.jsonl").read_text().splitlines()]
    same(sum(p["kind"] == "approval_published" for p in probes), 0 if late else 1, "WS approval publications")
    if impl == "rust":
        same(sum(p["kind"] == "batch_complete" for p in probes), 1, "parent approval worker returned")


if __name__ == "__main__":
    _serve()
