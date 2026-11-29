"""Parent round ownership, storage fences and private pipe boundaries."""

import io
import json
import os
import sys
import threading
from contextlib import ExitStack
from pathlib import Path

import pytest

from tests.tui_gateway.test_rust_turn_plan import turn
from tui_gateway import server
from tui_gateway.rust_host_supervisor import RustHostSupervisor, select_host
from tui_gateway.rust_tool_bridge import MAX_CONTROL_BYTES, MAX_LINE_BYTES, bounded_stdout_lines
from tui_gateway.rust_turn_plan import RustTurnConflict, persist_rust_turn, prepare_rust_turn, rust_turn_lease

__all__ = ["turn"]
pytestmark = pytest.mark.platforms("linux")

CFG = {"compute_host_impl": "rust", "compute_host_heartbeat_secs": 15, "compute_host_respawn_max": 0}


def call(index=0, count=1, name="read_file"):
    frame = {"type": "tool.call", "v": 1, "sid": "runtime", "turn_id": "turn", "round_no": 1,
             "index": index, "count": count, "name": name, "call_id": f"call_{index}",
             "arguments": '{"path":"fixture.txt"}'}
    if not index:
        frame["assistant"] = {"content": None, "finish_reason": "tool_calls"}
    return frame


class Process:
    def __init__(self):
        self.returncode = None
        self.stdin = io.StringIO()
        self.killed = threading.Event()

    def poll(self):
        return self.returncode

    def kill(self):
        self.returncode = -9
        self.killed.set()


@pytest.fixture
def admitted(turn):
    from tools.file_tools import SEARCH_FILES_SCHEMA
    from tui_gateway.ws import WSTransport

    session, frame, db = turn
    frame["request_id"] = frame["turn_id"]
    session["transport"] = WSTransport(None, None)
    session["agent"].tools.append({"type": "function", "function": SEARCH_FILES_SCHEMA})
    session["agent"].valid_tool_names.add("search_files")
    plan, env = prepare_rust_turn(frame["sid"], session, frame)
    frame["turn_plan"] = plan
    assert plan["tool_bridge"] == "tool_bridge.v1" and session["_rust_turn_stage"]["tool_bridge"]
    host = RustHostSupervisor(frame["sid"], session, home=session["profile_home"], credentials=env,
                              endpoint=plan["base_url"], cfg={"compute_host_heartbeat_secs": 15,
                                                              "compute_host_respawn_max": 0})
    host._proc = Process()
    host._hello["capabilities"] = ["tool_bridge.v1"]
    host.start()
    session.update(_compute_host_turn_host=host, _compute_host_turn_id=frame["turn_id"])
    with rust_turn_lease(session, frame):
        yield host, frame, db


def begin(admitted):
    host, frame, db = admitted
    host.submit_turn(frame)
    host._handle_host_frame({"type": "turn.started", "sid": host.sid, "request_id": frame["turn_id"]})
    host._reader.size = 256
    return host, db


def ingress(host, frame):
    host._dispatch_stdout_frame(host._proc, frame, {host.sid: "turn"}, {})


def _install_stub_host(tmp_path, monkeypatch, revision, child_body, *, capabilities=("tool_bridge.v1",)):
    bin_dir = tmp_path / "stub-bin"
    bin_dir.mkdir(exist_ok=True)
    host_bin = bin_dir / "lina-turn-host"
    log_path = tmp_path / "stub-received.jsonl"
    hello = {"type": "hello", "host_pid": 0, "boot_id": "stub", "build_sha": revision,
             "cwd": str(tmp_path), "hermes_home": "",
             "capabilities": list(capabilities) if isinstance(capabilities, tuple) else capabilities}
    script = (
        f"#!{sys.executable}\n"
        "import json, os, pathlib, sys\n"
        f"LOG = pathlib.Path({str(log_path)!r})\n"
        "def emit(frame):\n"
        "    sys.stdout.write((frame if isinstance(frame, str) else json.dumps(frame)) + '\\n')\n"
        "    sys.stdout.flush()\n"
        "def record(frame):\n"
        "    with LOG.open('a', encoding='utf-8') as fh:\n"
        "        fh.write(json.dumps(frame) + '\\n')\n"
        f"hello = json.loads({json.dumps(hello)!r})\n"
        "hello['host_pid'] = os.getpid()\n"
        "hello['hermes_home'] = os.environ.get('HERMES_HOME', '')\n"
        "def send_hello():\n"
        "    emit(hello)\n"
        + child_body
    )
    host_bin.write_text(script, encoding="utf-8")
    host_bin.chmod(0o755)
    monkeypatch.setenv("PATH", f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}")
    return log_path


def _read_jsonl(path):
    if not path.is_file():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]


def _admit_bridge(turn, tmp_path, monkeypatch, revision, child_body):
    from tools.file_tools import SEARCH_FILES_SCHEMA
    from tui_gateway.ws import WSTransport

    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    session["agent"].tools.append({"type": "function", "function": SEARCH_FILES_SCHEMA})
    session["agent"].valid_tool_names.add("search_files")
    log_path = _install_stub_host(tmp_path, monkeypatch, revision, child_body)
    return session, frame, db, log_path


def _run_stub_turn(session, frame, log_path):
    frame["request_id"] = frame["turn_id"]
    done = threading.Event()
    result_box = []
    with ExitStack() as leases:
        with session["history_lock"]:
            session["_compute_host_turn_id"] = frame["turn_id"]
        host = select_host(frame["sid"], session, CFG, frame, leases)
        assert isinstance(host, RustHostSupervisor)
        # Host selection acquires the lease. The dispatcher claims the selected
        # host before sending turn.start, using the same turn ID on the wire.
        with session["history_lock"]:
            session["_compute_host_turn_host"] = host

        def on_complete(res):
            try:
                if res.get("type") == "turn.end":
                    with host.settlement_lock:
                        persist_rust_turn(session, res)
            finally:
                result_box.append(res)
                done.set()

        try:
            host.submit_turn(frame, on_complete=on_complete)
            assert done.wait(10), "turn did not settle"
        finally:
            host.shutdown()
    return result_box[0], _read_jsonl(log_path)


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("hello", [{}, {"capabilities": None}, {"capabilities": 1},
                                  {"capabilities": "tool_bridge.v1"}, {"capabilities": ["tool_bridge.v1", 3]}])
def test_malformed_hello_selects_python_before_lease(turn, tmp_path, monkeypatch, real_build_revision, hello):
    from tools.file_tools import SEARCH_FILES_SCHEMA
    from tui_gateway.ws import WSTransport

    session, frame, db = turn
    session["transport"] = WSTransport(None, None)
    session["agent"].tools.append({"type": "function", "function": SEARCH_FILES_SCHEMA})
    session["agent"].valid_tool_names.add("search_files")
    sentinel_python = object()
    child_body = (
        f"hello.pop('capabilities', None)\nhello.update(json.loads({json.dumps(hello)!r}))\nsend_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'shutdown':\n"
        "        emit({'type': 'shutdown.ack', 'request_id': msg.get('request_id')})\n        break\n"
    )
    log_path = _install_stub_host(tmp_path, monkeypatch, real_build_revision, child_body)
    monkeypatch.setattr(server, "_get_compute_host_supervisor", lambda cfg: sentinel_python)
    with ExitStack() as leases:
        assert select_host(frame["sid"], session, CFG, frame, leases) is sentinel_python
    assert [msg["type"] for msg in _read_jsonl(log_path)] == ["shutdown"]
    assert "turn_plan" not in frame
    assert not db.get_messages_as_conversation("stored")


@pytest.mark.parametrize("kind", ["tool.call", "tool.progress", "tool.result"])
def test_bridge_byte_limit(kind):
    prefix = json.dumps({"type": kind})[:-1].encode() + b', "text":"'
    padding = MAX_LINE_BYTES - len(prefix) - 2
    raw = prefix + "한".encode() + b"x" * (padding - 3) + b'"}'
    assert list(bounded_stdout_lines(io.BytesIO(raw + b"\n"))) == [raw]
    for ending in (b"\n", b""):
        with pytest.raises(ValueError):
            list(bounded_stdout_lines(io.BytesIO(raw + b" " + ending)))


@pytest.mark.parametrize("kind", ["turn.end", "read_file.policy", "context.preflight", "rpc"])
def test_native_large_control_with_late_discriminator(kind):
    raw = json.dumps({"messages": [{"type": "tool.call", "text": "x" * MAX_LINE_BYTES}], "type": kind}).encode()
    assert list(bounded_stdout_lines(io.BytesIO(raw + b"\n"))) == [raw]


def test_legacy_control_ceiling_and_ambiguous_kind():
    head = b'{"payload":"'
    end = b'","type":"turn.end"}'
    raw = head + b"x" * (MAX_CONTROL_BYTES - len(head) - len(end)) + end
    assert next(bounded_stdout_lines(io.BytesIO(raw + b"\n"))) == raw
    malformed = (
        raw + b" \n", raw,
        b'{"nested":{"type":"turn.end"},"text":"' + b"x" * MAX_LINE_BYTES + b'"}\n',
        b'{"type":"turn.end","text":"' + b"x" * MAX_LINE_BYTES + b'","type":"tool.call"}\n',
    )
    for line in malformed:
        with pytest.raises(ValueError):
            next(bounded_stdout_lines(io.BytesIO(line)))


def test_outbound_round_byte_limit_checked_before_delivery():
    from tui_gateway.contracts.compute_host import ToolCall
    from tui_gateway.rust_tool_bridge import MAX_ROUND_BYTES, _results

    calls = [ToolCall.model_validate(call(i, 5)) for i in range(5)]
    rows = [{"tool_calls": [{"id": c.call_id, "type": "function",
                             "function": {"name": c.name, "arguments": c.arguments}} for c in calls]}]
    rows.extend({"role": "tool", "tool_call_id": c.call_id, "tool_name": c.name, "content": "한\n"}
                for c in calls)

    def wire_size(frame):
        return len(json.dumps(frame, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))

    padding, remainder = divmod(MAX_ROUND_BYTES - sum(map(wire_size, _results(calls, rows))), len(calls))
    for row in rows[1:]:
        row["content"] += "x" * padding
    rows[-1]["content"] += "x" * remainder
    assert sum(map(wire_size, _results(calls, rows))) == MAX_ROUND_BYTES
    rows[-1]["content"] += "x"
    delivered = []
    with pytest.raises(RustTurnConflict):
        delivered.extend(_results(calls, rows))
    assert not delivered


def test_stderr_is_discarded(admitted, caplog):
    host, _, _ = admitted
    child = Process()
    child.returncode = 1
    private = b"private-fixture\n" * 2000
    with io.TextIOWrapper(io.BytesIO(private)) as stderr:
        child.stderr = stderr
        host._drain_stderr(child)
    detail = host._hello_timeout_detail(child)
    assert detail == f"exit_code=1 stderr_lines=2000 stderr_bytes={len(private)}"
    assert "private-fixture" not in caplog.text


@pytest.mark.parametrize("enabled", [True, False])
def test_streaming_tool_generating_follows_session_progress_setting(admitted, monkeypatch, enabled):
    from tui_gateway import server

    host, _ = begin(admitted)
    events = []
    monkeypatch.setattr(server, "_tool_progress_enabled", lambda sid: enabled)
    monkeypatch.setattr(server, "_emit", lambda kind, sid, payload: events.append((kind, sid, payload)))
    generating = {"name": "read_file"}
    tool = {**generating, "tool_id": "call_0"}
    for kind, payload in (("tool.generating", generating), ("tool.start", tool),
                          ("tool.progress", {**tool, "progress": 1.0}), ("tool.complete", tool)):
        host._receive_event({"method": "event", "params": {"session_id": host.sid, "type": kind,
                                                            "payload": payload}})
    assert events == ([("tool.generating", host.sid, generating)] if enabled else [])


@pytest.mark.parametrize("op", ["authorize", "hints"])
def test_policy_never_runs_on_admitted_bridge(admitted, monkeypatch, op):
    host, _ = begin(admitted)
    monkeypatch.setattr("tui_gateway.rust_file_policy.handle_file_policy",
                        lambda *args: pytest.fail("bridge invoked native read policy"))
    host._handle_host_frame({"type": "read_file.policy", "op": op, "sid": host.sid,
                             "turn_id": "turn", "request_id": "policy", "path": "fixture.txt"})
    assert json.loads(host._proc.stdin.getvalue().splitlines()[-1])["ok"] is False


@pytest.mark.parametrize("replacement", [None, [], ["tool_bridge.v1"]])
def test_negotiated_process_lost_before_start(admitted, monkeypatch, replacement):
    host, frame, _ = admitted
    old = host._proc
    old.kill()
    if replacement is not None:
        host._proc = Process()
        host._hello["capabilities"] = replacement
    monkeypatch.setattr(host, "start", lambda: pytest.fail("submission restarted child"))
    with pytest.raises(RustTurnConflict):
        host.submit_turn(frame)
    assert old.stdin.getvalue() == host._proc.stdin.getvalue() == ""


def test_partial_duplicate_then_conflict_never_executes(admitted):
    host, db = begin(admitted)
    first = call(count=2)
    ingress(host, first)
    ingress(host, first.copy())
    assert host._proc.poll() is None
    ingress(host, {**first, "arguments": "{}"})
    assert host._proc.killed.is_set()
    assert [r["role"] for r in db.get_messages_as_conversation("stored")] == ["user"]


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("op", ["authorize", "hints"])
def test_bridge_rejects_native_policy_frames_on_the_pipe(turn, tmp_path, monkeypatch, real_build_revision, op):
    monkeypatch.setattr("tui_gateway.rust_file_policy.handle_file_policy",
                        lambda *args: pytest.fail("bridge invoked native read policy"))
    child_body = (
        "send_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        f"        emit({{'type': 'read_file.policy', 'op': {op!r}, 'sid': msg['sid'], 'turn_id': tid, 'request_id': 'policy', 'path': 'fixture.txt'}})\n"
        "    elif msg.get('type') == 'shutdown':\n        break\n"
    )
    session, frame, _, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, _ = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"


@pytest.mark.usefixtures("real_build_revision")
def test_conflicting_slot_stops_pipe_without_running_tool(turn, tmp_path, monkeypatch, real_build_revision):
    effects = []
    monkeypatch.setattr("model_tools.handle_function_call", lambda *a, **kw: effects.append(1) or "x")
    child_body = (
        "send_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        "        slot = {'type': 'tool.call', 'v': 1, 'sid': msg['sid'], 'turn_id': tid, 'round_no': 1, 'index': 0, 'count': 2, 'call_id': 'c0', 'name': 'read_file', 'arguments': '{\"path\":\"a\"}', 'assistant': {'content': None, 'finish_reason': 'tool_calls'}}\n"
        "        emit(slot)\n        emit(slot)\n        emit({**slot, 'arguments': '{}'})\n"
        "    elif msg.get('type') == 'shutdown':\n        break\n"
    )
    session, frame, db, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, _ = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"
    assert effects == []
    assert [r["role"] for r in db.get_messages_as_conversation("stored")] == ["user"]


@pytest.mark.parametrize("lost", ["closing", "generation"])
def test_refused_round_before_execution_has_no_effect(admitted, monkeypatch, lost):
    host, db = begin(admitted)
    effects = []
    monkeypatch.setattr(host.session["agent"], "_execute_tool_calls", lambda *args: effects.append(1))
    if lost == "closing":
        host.session["_closing"] = True
    else:
        host._proc = Process()
    ingress(host, call())
    assert host._proc.killed.wait(5)
    assert effects == []
    assert [r["role"] for r in db.get_messages_as_conversation("stored")] == ["user"]


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("lost", ["lease", "closing", "profile", "storage"])
def test_refused_round_has_no_effect(turn, tmp_path, monkeypatch, real_build_revision, lost):
    effects = []
    child_body = (
        "send_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        "        emit({'type': 'tool.call', 'v': 1, 'sid': msg['sid'], 'turn_id': tid, 'round_no': 1, 'index': 0, 'count': 1, 'call_id': 'c0', 'name': 'read_file', 'arguments': '{}', 'assistant': {'content': None, 'finish_reason': 'tool_calls'}})\n"
        "    elif msg.get('type') == 'shutdown':\n        break\n"
    )
    session, frame, db, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    agent = session["agent"]
    monkeypatch.setattr(agent, "_execute_tool_calls", lambda *args: effects.append(1))
    if lost == "lease":
        monkeypatch.setattr(agent, "_emit_interim_assistant_message",
                            lambda *_: db.release_session_turn_lease("stored", agent._active_session_turn_lease_holder))
    elif lost == "closing":
        orig_flush = agent._flush_messages_to_session_db

        def mark_closing(*args, **kwargs):
            session["_closing"] = True
            return orig_flush(*args, **kwargs)

        monkeypatch.setattr(agent, "_flush_messages_to_session_db", mark_closing)
    elif lost == "profile":
        home = Path(session["profile_home"])
        monkeypatch.setattr(server, "_session_home", lambda record: (
            home / "other" if record.get("_compute_host_turn_host") else home
        ))
    else:
        monkeypatch.setattr(agent, "_flush_messages_to_session_db", lambda *_: False)
    result, wire = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"
    assert effects == []
    assert [m["type"] for m in wire] == ["turn.start"]
    if lost != "closing":
        expected = ["user", "assistant"] if lost == "lease" else ["user"]
        assert [r["role"] for r in db.get_messages_as_conversation("stored")] == expected


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("failure", ["result_insert", "result_rewrite"])
def test_result_storage_failure_sends_no_result(turn, tmp_path, monkeypatch, real_build_revision, failure):
    completed, writes = [], []
    child_body = (
        "send_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        "        emit({'type': 'tool.call', 'v': 1, 'sid': msg['sid'], 'turn_id': tid, 'round_no': 1, 'index': 0, 'count': 1, 'call_id': 'c0', 'name': 'read_file', 'arguments': '{}', 'assistant': {'content': None, 'finish_reason': 'tool_calls'}})\n"
        "    elif msg.get('type') == 'shutdown':\n        break\n"
    )
    session, frame, db, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    agent = session["agent"]
    agent.tool_progress_callback = lambda event, *a, **kw: completed.append(event)
    monkeypatch.setattr("model_tools.handle_function_call", lambda *a, **kw: "fixture result")
    if failure == "result_insert":
        flush = agent._flush_messages_to_session_db

        def fail_insert(messages, *args):
            if messages[-1]["role"] == "tool":
                writes.append("insert")
                return False
            return flush(messages, *args)

        monkeypatch.setattr(agent, "_flush_messages_to_session_db", fail_insert)
    else:
        def replace_content(batch, **kwargs):
            batch[-1]["content"] = "fixture spill"

        def refuse_rewrite(*args, **kwargs):
            writes.append("rewrite")
            return 0

        monkeypatch.setattr("agent.tool_executor.enforce_turn_budget", replace_content)
        monkeypatch.setattr(db, "rewrite_pruned_rows", refuse_rewrite)
    result, wire = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"
    assert [m["type"] for m in wire] == ["turn.start"]
    rows = db.get_messages_as_conversation("stored")
    if failure == "result_insert":
        assert writes == ["insert"] and "tool.completed" not in completed
        assert [r["role"] for r in rows] == ["user", "assistant"]
    else:
        assert writes == ["rewrite"] and completed.count("tool.completed") == 1
        assert rows[-1]["tool_call_id"] == "c0" and rows[-1]["content"] == "fixture result"
    assert session["_rust_turn_stage"]["rows"][-1]["role"] == "assistant"


def test_mixed_batch_persists_before_ui_and_pipe(admitted, monkeypatch):
    from agent.tool_progress_relay import current_tool_progress
    from tests.waiting import wait_until

    host, db = begin(admitted)
    effects, completed = [], []
    def rows():
        return db.get_messages_as_conversation("stored")

    def execute(name, args, task_id, **kwargs):
        effects.append((name, task_id, [r["role"] for r in rows()]))
        current_tool_progress()(1, 2, "private-fixture")
        return '{"content":"fixture result"}'

    def progress(kind, *args, **kwargs):
        if kind == "tool.completed":
            completed.append(rows()[-1]["tool_call_id"])

    monkeypatch.setattr("model_tools.handle_function_call", execute)
    host.session["agent"].tool_progress_callback = progress
    ingress(host, call(count=2))
    ingress(host, call(count=2))
    ingress(host, call(1, 2, "unlisted_fixture"))
    wait_until(lambda: host._proc.poll() is not None or not host._tool_round.pending,
               what="bridge result delivery", timeout=10)
    assert effects == [("read_file", "stored", ["user", "assistant", "tool"])]
    assert completed == ["call_0"]
    wire = [json.loads(line) for line in host._proc.stdin.getvalue().splitlines()][1:]
    assert [(f["type"], f["call_id"]) for f in wire] == [
        ("tool.progress", "call_0"), ("tool.result", "call_1"), ("tool.result", "call_0")]
    assert wire[0]["seq"] == 1 and wire[0].get("message") is None
    assert wire[1]["error"]["code"] == "unavailable"
    assert [r["content"] for r in rows()[-2:]] == [f["content"] for f in wire[1:]]
    assert wire[-1]["round_action"] == "continue"
    stage = host.session["_rust_turn_stage"]
    messages = [*stage["wire_history"], {"role": "user", "content": stage["api_text"]},
                {"role": "assistant", "content": "", "finish_reason": "tool_calls",
                 "tool_calls": [{"id": f["call_id"], "type": "function", "function": {
                     "name": f["name"], "arguments": f["arguments"]}}
                     for f in (call(count=2), call(1, 2, "unlisted_fixture"))]},
                *({"role": "tool", "tool_call_id": f["call_id"], "tool_name": f["name"],
                   "content": f["content"]} for f in wire[1:]), {"role": "assistant", "content": "done"}]
    end = {"type": "turn.end", "request_id": "turn", "messages": messages, "status": "complete"}
    persist_rust_turn(host.session, end)
    with pytest.raises(RustTurnConflict):
        persist_rust_turn(host.session, end)
    assert [r["role"] for r in rows()] == ["user", "assistant", "tool", "tool", "assistant"]
