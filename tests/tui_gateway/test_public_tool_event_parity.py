"""Ordered public tool notifications and server approval requests over /api/ws."""

import json
from concurrent.futures import ThreadPoolExecutor
from threading import Event, Lock

import pytest

from hermes_state_store import TEXT_CACHE
from tests._fixtures.memory_store import PROCESS_STORE
from tests.tui_gateway import _public_tool_event_surface as surface
from tests.tui_gateway import _rust_tool_bridge_ws as dashboard
from tests.tui_gateway._parity_network_guard import guarded_arm
from tests.tui_gateway._rust_tool_bridge_faults import probe_receipts
from tests.tui_gateway._turn_host_parity_support import SID, TIMEOUT, Reply, loopback_model
from tests.tui_gateway.test_rust_tool_bridge_approval_parity import _approval_config, _respond, _submit
from tests.tui_gateway.test_rust_tool_bridge_parity import ANSWER, binary
from tests.tui_gateway.test_rust_tool_bridge_real_write import AFTER, TARGET, write_sandbox
from tests.tui_gateway.test_turn_host_parity import _host_pid, _normalized
from tests.waiting import wait_until

pytestmark = pytest.mark.platforms("linux")


def test_child_progress_write_leaves_history_available(monkeypatch):
    from tui_gateway import server

    writing, release = Event(), Event()

    class StalledTransport:
        def write(self, frame):
            writing.set()
            return release.wait(TIMEOUT)

    lock = Lock()
    sid = "child-with-stalled-transport"
    monkeypatch.setitem(server._sessions, sid, {"history_lock": lock, "transport": StalledTransport()})
    frame = {"method": "event", "params": {"type": "tool.progress", "session_id": sid}}
    with ThreadPoolExecutor(max_workers=1) as pool:
        pending = pool.submit(server._relay_compute_host_rpc, frame)
        try:
            assert writing.wait(TIMEOUT)
            assert lock.acquire(timeout=2), "stalled transport held the session history lock"
            lock.release()
        finally:
            release.set()
        assert pending.result(timeout=TIMEOUT)


class TraceClient(dashboard.Client):
    def __init__(self, client):
        super().__init__(client.connection, client.pid)
        self.trace = []
        self.last_seq = 0

    def _until(self, predicate):
        def observe(frame):
            if frame.get("method") == "event":
                params = frame["params"]
                if params["type"] in {"tool.start", "tool.progress", "tool.complete"}:
                    assert params["session_id"] == SID and params["seq"] > self.last_seq
                    self.last_seq = params["seq"]
                    self.trace.append({"type": params["type"], "payload": params["payload"]})
            elif frame.get("method") == "approval":
                params = dict(frame["params"])
                assert frame["id"] and params.pop("request_id")
                self.trace.append({"type": "approval", "payload": params})
            return predicate(frame)

        return super()._until(observe)


def _drive(ws, case, home, target):
    if case in {"once", "deny"}:
        request = ws._until(lambda f: f.get("method") == "approval")
        params = request["params"]
        assert (params["session_id"], params["pattern_key"], params["choices"]) == (
            SID, "protected_instruction_file", ["once", "deny"])
        assert params["expires_at"] - surface.APPROVAL_TIME == params["timeout_s"] == TIMEOUT
        assert TARGET in params["command"] and not target.exists()
        _respond(ws, request, case)
    else:
        wait_until((home / "read-started").is_file, timeout=TIMEOUT, what="first read progress attempt")
        if case != "off":
            ws._until(lambda f: f.get("method") == "event" and f["params"]["type"] == "tool.progress")
        if case == "interrupt":
            assert ws.rpc("session.interrupt", session_id=SID)["status"] == "interrupted"
        (home / "release-read").touch()
        marker = "read-returned" if case == "interrupt" else "late-report-attempted"
        wait_until((home / marker).is_file, timeout=TIMEOUT, what=marker)
    assert ws.finish()["status"] == ("interrupted" if case == "interrupt" else "complete")
    ws.rpc("gateway.ping")


@pytest.mark.parametrize("case", ["progressive", "off", "once", "deny", "interrupt"])
def test_public_tool_event_parity(case, binary, write_sandbox, monkeypatch):
    tmp_path, network_guard, dsn = write_sandbox
    monkeypatch.setattr(dashboard, "MODULE", surface.__name__)
    workspace = tmp_path / "workspace"
    workspace.mkdir()
    (workspace / "pages.txt").write_text("Two synthetic pages.\n", encoding="utf-8")
    target = workspace / TARGET
    writing = case in {"once", "deny"}
    name = "write_file" if writing else "read_file"
    args = {"path": TARGET, "content": AFTER} if writing else {"path": "pages.txt"}
    call_id = "call_public_tool"
    call = {"id": call_id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}
    observed = {}
    for impl in ("python", "rust"):
        home = tmp_path / impl
        home.mkdir()
        gate = Event()
        with loopback_model((Reply(calls=(call,), gate=gate), Reply(text=ANSWER))) as model:
            _approval_config(home, workspace, model, impl, TIMEOUT)
            config = home / "config.yaml"
            settings = json.loads(config.read_text())
            settings["display"]["tool_progress"] = {"progressive": "verbose", "off": "off", "deny": "off"}.get(case, "all")
            config.write_text(json.dumps(settings))
            with (
                guarded_arm(network_guard, home, {"PUBLIC_TOOL_CASE": case}) as env,
                dashboard.dashboard_ws(home, binary, dsn, env) as client,
            ):
                ws = TraceClient(client)
                try:
                    _submit(ws, workspace)
                    host_pid = _host_pid(home, impl, binary)
                    gate.set()
                    _drive(ws, case, home, target)
                finally:
                    gate.set()
                    (home / "release-read").touch()
            assert not model.errors
            assert len(model.requests) == (1 if case == "interrupt" else 2)

        probes = probe_receipts(home)
        rust = impl == "rust"
        assert [(p["rust"], p["bridge"]) for p in probes if p["kind"] == "start"] == [
            (rust, "tool_bridge.v1" if rust else None)]
        assert [(p["pid"], p["name"]) for p in probes if p["kind"] == "dispatch"] == [
            (client.pid if rust else host_pid, name)]
        assert (target.read_text() if target.exists() else None) == (AFTER if case == "once" else None)
        target.unlink(missing_ok=True)
        observed[impl] = _normalized(ws.trace)
        if not rust:
            TEXT_CACHE.clear()
            PROCESS_STORE.reset()

    expected = {
        "progressive": ["tool.start", "tool.progress", "tool.progress", "tool.complete"],
        "off": [],
        "once": ["tool.start", "approval", "tool.complete"],
        "deny": ["tool.start", "approval", "tool.complete"],
        "interrupt": ["tool.start", "tool.progress"],
    }
    for impl, trace in observed.items():
        assert [entry["type"] for entry in trace] == expected[case], impl
        for entry in trace:
            payload = entry["payload"]
            if entry["type"] != "approval":
                assert (payload["tool_id"], payload["name"]) == (call_id, name)
            if entry["type"] in {"tool.start", "tool.complete"}:
                assert payload["args"] == args
            if case == "progressive" and entry["type"] == "tool.start":
                assert json.loads(payload["args_text"]) == args
            if case == "progressive" and entry["type"] == "tool.complete":
                assert "Two synthetic pages." in payload["result_text"]
        progress = [entry["payload"] for entry in trace if entry["type"] == "tool.progress"]
        updates = [(p["progress"], p["total"], p["percent"], p["message"]) for p in progress]
        pages = [(1, 2, 50, "First page"), (2, 2, 100, "Last page")]
        assert updates == (pages if case == "progressive" else pages[:1] if case == "interrupt" else [])
    assert observed["rust"] == observed["python"]
