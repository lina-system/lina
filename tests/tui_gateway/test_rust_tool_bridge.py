"""Parent round ownership, frame limits, and private pipe boundaries.

Streaming ``tool.generating`` gating and mixed-batch UI/store persistence are
covered by ``test_rust_tool_bridge_parity.py``; child-lost pre-start recovery is
covered by ``test_rust_host_bridge_admission.py`` and
``test_sigkill_after_parent_effect_recovers_next_turn``.
"""

from __future__ import annotations

import io
import json
import os
import sys
import threading
from contextlib import ExitStack

import pytest

from tests.tui_gateway.test_rust_turn_plan import turn
from tui_gateway import server
from tui_gateway.contracts.compute_host import LARGE_RESPONSE_CONTROLS
from tui_gateway.rust_host_supervisor import RustHostSupervisor, select_host
from tui_gateway.rust_tool_bridge import (
    MAX_CALLS, MAX_CONTROL_BYTES, MAX_LINE_BYTES, MAX_ROUND_BYTES, bounded_stdout_lines, _results,
)
from tui_gateway.rust_turn_plan import RustTurnConflict, persist_rust_turn

__all__ = ["turn"]
pytestmark = pytest.mark.platforms("linux")

CFG = {"compute_host_impl": "rust", "compute_host_heartbeat_secs": 15, "compute_host_respawn_max": 0}


def call(index=0, count=1, name="read_file", arguments='{"path":"fixture.txt"}'):
    frame = {"type": "tool.call", "v": 1, "sid": "runtime", "turn_id": "turn", "round_no": 1,
             "index": index, "count": count, "name": name, "call_id": f"call_{index}",
             "arguments": arguments}
    if not index:
        frame["assistant"] = {"content": None, "finish_reason": "tool_calls"}
    return frame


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
        f"hello = {json.dumps(hello)}\n"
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


def _run_stub_turn(session, frame, log_path, *, host_out=None):
    done = threading.Event()
    result_box = []
    with ExitStack() as leases:
        host = select_host(frame["sid"], session, CFG, frame, leases)
        assert isinstance(host, RustHostSupervisor)
        if host_out is not None:
            host_out.append(host)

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
        f"hello.pop('capabilities', None)\nhello.update({json.dumps(hello)})\nsend_hello()\n"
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


@pytest.mark.parametrize("kind", sorted(LARGE_RESPONSE_CONTROLS))
def test_native_large_control_requires_leading_discriminator(kind):
    raw = json.dumps({"type": kind, "payload": "x" * MAX_LINE_BYTES}).encode()
    assert list(bounded_stdout_lines(io.BytesIO(raw + b"\n"))) == [raw]
    late = json.dumps({"payload": "x" * MAX_LINE_BYTES, "type": kind}).encode()
    with pytest.raises(ValueError):
        next(bounded_stdout_lines(io.BytesIO(late + b"\n")))


def test_legacy_control_ceiling():
    head = b'{"type":"turn.end","payload":"'
    end = b'"}'
    raw = head + b"x" * (MAX_CONTROL_BYTES - len(head) - len(end)) + end
    assert next(bounded_stdout_lines(io.BytesIO(raw + b"\n"))) == raw
    for line in (raw + b" \n", raw):
        with pytest.raises(ValueError):
            next(bounded_stdout_lines(io.BytesIO(line)))


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("case", ["calls_ok", "calls_over", "line_ok", "line_over", "round_ok", "round_over"])
def test_inbound_call_and_round_limits(turn, tmp_path, monkeypatch, real_build_revision, case):
    effects = []
    monkeypatch.setattr("model_tools.handle_function_call", lambda *a, **kw: effects.append(1) or '{"content":"ok"}')
    child_body = (
        "send_hello()\n"
        f"case = {case!r}\n"
        f"max_calls, max_line, max_round = {MAX_CALLS}, {MAX_LINE_BYTES}, {MAX_ROUND_BYTES}\n"
        "def make_slot(tid, idx, count, arg_pad=0):\n"
        "    args = json.dumps({'path': f'f_{idx}.txt', **({'pad': 'x' * arg_pad} if arg_pad else {})}, separators=(',', ':'))\n"
        "    frame = {'type': 'tool.call', 'v': 1, 'sid': 'runtime', 'turn_id': tid, 'round_no': 1, 'index': idx, 'count': count, 'call_id': f'c_{idx}', 'name': 'read_file', 'arguments': args}\n"
        "    if idx == 0:\n"
        "        frame['assistant'] = {'content': None, 'finish_reason': 'tool_calls'}\n"
        "    return frame\n"
        "def make_sized(tid, idx, count, target_bytes):\n"
        "    base = len(json.dumps(make_slot(tid, idx, count, 1), ensure_ascii=False, separators=(',', ':')).encode('utf-8')) - 1\n"
        "    return make_slot(tid, idx, count, target_bytes - base)\n"
        "tid = None\nsent = []\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        "        if case in ('calls_ok', 'calls_over'):\n"
        "            count = max_calls if case == 'calls_ok' else max_calls + 1\n"
        "            sent = [make_slot(tid, i, count) for i in range(count)]\n"
        "        elif case in ('line_ok', 'line_over'):\n"
        "            sent = [make_sized(tid, 0, 1, max_line if case == 'line_ok' else max_line + 1)]\n"
        "        else:\n"
        "            per, rem = divmod(max_round if case == 'round_ok' else max_round + 1, 5)\n"
        "            sent = [make_sized(tid, i, 5, per + (rem if i == 4 else 0)) for i in range(5)]\n"
        "        for s in sent:\n            emit(s)\n"
        "    elif msg.get('type') == 'tool.result':\n"
        "        if msg.get('round_action') == 'continue':\n"
        "            msgs = [{'role': 'user', 'content': 'Read the file'}, {'role': 'assistant', 'content': '', 'finish_reason': 'tool_calls', 'tool_calls': [{'id': s['call_id'], 'type': 'function', 'function': {'name': 'read_file', 'arguments': s['arguments']}} for s in sent]}, *[{'role': 'tool', 'tool_name': 'read_file', 'tool_call_id': s['call_id'], 'content': '{\"content\":\"ok\"}'} for s in sent], {'role': 'assistant', 'content': 'done'}]\n"
        "            emit({'type': 'rpc', 'sid': msg['sid'], 'message': {'jsonrpc': '2.0', 'method': 'event', 'params': {'type': 'message.complete', 'session_id': msg['sid'], 'payload': {'text': 'done', 'status': 'complete'}}}})\n"
        "            emit({'type': 'turn.end', 'sid': msg['sid'], 'request_id': tid, 'turn_id': tid, 'interrupted': False, 'ended_ns': 2, 'messages': msgs})\n"
        "    elif msg.get('type') == 'shutdown':\n"
        "        emit({'type': 'shutdown.ack', 'request_id': msg.get('request_id')})\n        break\n"
    )
    session, frame, _, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, wire = _run_stub_turn(session, frame, log_path)
    if case.endswith("_ok"):
        assert result["type"] == "turn.end"
        assert len(effects) == (MAX_CALLS if case == "calls_ok" else 1 if case == "line_ok" else 5)
        assert any(m["type"] == "tool.result" for m in wire)
    else:
        assert result["type"] == "turn.error" and result["reason"] == "crash"
        assert effects == []
        assert [m["type"] for m in wire] == ["turn.start"]


def test_outbound_line_and_round_byte_limits():
    from tui_gateway.contracts.compute_host import ToolCall

    def wire_size(frame):
        return len(json.dumps(frame, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))

    # Exact outbound MAX_LINE_BYTES vs MAX_LINE_BYTES + 1
    single = [ToolCall.model_validate(call(0, 1))]
    rows_one = [
        {"tool_calls": [{"id": "call_0", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "call_0", "tool_name": "read_file", "content": ""},
    ]
    pad_one = MAX_LINE_BYTES - wire_size(_results(single, rows_one)[0])
    rows_one[1]["content"] = "x" * pad_one
    assert wire_size(_results(single, rows_one)[0]) == MAX_LINE_BYTES
    rows_one[1]["content"] += "x"
    with pytest.raises(RustTurnConflict):
        _results(single, rows_one)

    # Exact outbound MAX_ROUND_BYTES vs MAX_ROUND_BYTES + 1
    calls = [ToolCall.model_validate(call(i, 5)) for i in range(5)]
    rows = [{"tool_calls": [{"id": c.call_id, "type": "function",
                             "function": {"name": c.name, "arguments": c.arguments}} for c in calls]}]
    rows.extend({"role": "tool", "tool_call_id": c.call_id, "tool_name": c.name, "content": "한\n"}
                for c in calls)
    padding, remainder = divmod(MAX_ROUND_BYTES - sum(map(wire_size, _results(calls, rows))), len(calls))
    for row in rows[1:]:
        row["content"] += "x" * padding
    rows[-1]["content"] += "x" * remainder
    assert sum(map(wire_size, _results(calls, rows))) == MAX_ROUND_BYTES
    rows[-1]["content"] += "x"
    with pytest.raises(RustTurnConflict):
        _results(calls, rows)


@pytest.mark.usefixtures("real_build_revision")
def test_oversized_duplicate_type_frame_stops_child(turn, tmp_path, monkeypatch, real_build_revision):
    effects = []
    monkeypatch.setattr("model_tools.handle_function_call", lambda *a, **kw: effects.append(1) or "x")
    child_body = (
        "send_hello()\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        f"        smuggled = json.dumps({{'type': 'turn.end', 'pad': 'x' * {MAX_LINE_BYTES}}})[:-1] + ',\"type\":\"tool.call\",\"v\":1,\"sid\":\"runtime\",\"turn_id\":\"' + tid + '\",\"round_no\":1,\"index\":0,\"count\":1,\"call_id\":\"c0\",\"name\":\"read_file\",\"arguments\":\"{{}}\",\"assistant\":{{\"content\":null,\"finish_reason\":\"tool_calls\"}}}}'\n"
        "        emit(smuggled)\n"
        "    elif msg.get('type') == 'shutdown':\n"
        "        break\n"
    )
    session, frame, db, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, _ = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"
    assert effects == []
    assert [r["role"] for r in db.get_messages_as_conversation("stored")] == ["user"]


@pytest.mark.usefixtures("real_build_revision")
def test_tool_execution_runs_outside_settlement_lock(turn, tmp_path, monkeypatch, real_build_revision):
    lock_free = []
    hosts = []

    def execute(*args, **kwargs):
        acquired = hosts[0].settlement_lock.acquire(blocking=False)
        if acquired:
            hosts[0].settlement_lock.release()
        lock_free.append(acquired)
        return '{"content":"fixture result"}'

    monkeypatch.setattr("model_tools.handle_function_call", execute)
    child_body = (
        "send_hello()\n"
        "tid = None\n"
        "for line in sys.stdin:\n"
        "    msg = json.loads(line)\n    record(msg)\n"
        "    if msg.get('type') == 'turn.start':\n"
        "        tid = msg['turn_id']\n"
        "        emit({'type': 'turn.started', 'sid': msg['sid'], 'request_id': tid, 'started_ns': 1})\n"
        "        emit({'type': 'rpc', 'sid': msg['sid'], 'message': {'jsonrpc': '2.0', 'method': 'event', 'params': {'type': 'message.start', 'session_id': msg['sid'], 'payload': {'turn_id': tid}}}})\n"
        "        emit({'type': 'tool.call', 'v': 1, 'sid': msg['sid'], 'turn_id': tid, 'round_no': 1, 'index': 0, 'count': 1, 'call_id': 'c0', 'name': 'read_file', 'arguments': '{}', 'assistant': {'content': None, 'finish_reason': 'tool_calls'}})\n"
        "    elif msg.get('type') == 'tool.result':\n"
        "        msgs = [{'role': 'user', 'content': 'Read the file'}, {'role': 'assistant', 'content': '', 'finish_reason': 'tool_calls', 'tool_calls': [{'id': 'c0', 'type': 'function', 'function': {'name': 'read_file', 'arguments': '{}'}}]}, {'role': 'tool', 'tool_name': 'read_file', 'tool_call_id': 'c0', 'content': msg['content']}, {'role': 'assistant', 'content': 'done'}]\n"
        "        emit({'type': 'rpc', 'sid': msg['sid'], 'message': {'jsonrpc': '2.0', 'method': 'event', 'params': {'type': 'message.complete', 'session_id': msg['sid'], 'payload': {'text': 'done', 'status': 'complete'}}}})\n"
        "        emit({'type': 'turn.end', 'sid': msg['sid'], 'request_id': tid, 'turn_id': tid, 'interrupted': False, 'ended_ns': 2, 'messages': msgs})\n"
        "    elif msg.get('type') == 'shutdown':\n"
        "        emit({'type': 'shutdown.ack', 'request_id': msg.get('request_id')})\n        break\n"
    )
    session, frame, db, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, wire = _run_stub_turn(session, frame, log_path, host_out=hosts)
    assert result["type"] == "turn.end"
    assert lock_free == [True]
    assert [m["type"] for m in wire] == ["turn.start", "tool.result", "shutdown"]
    assert [r["role"] for r in db.get_messages_as_conversation("stored")] == ["user", "assistant", "tool", "assistant"]


@pytest.mark.usefixtures("real_build_revision")
def test_bridge_round_failure_logs_exception_type_without_private_payload(
    turn, tmp_path, monkeypatch, caplog, real_build_revision,
):
    class PrivateBridgeBoom(RuntimeError):
        pass

    monkeypatch.setattr("model_tools.handle_function_call", lambda *a, **kw: (_ for _ in ()).throw(
        PrivateBridgeBoom("private-row-content")))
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
    session, frame, _, log_path = _admit_bridge(turn, tmp_path, monkeypatch, real_build_revision, child_body)
    result, wire = _run_stub_turn(session, frame, log_path)
    assert result["type"] == "turn.error" and result["reason"] == "crash"
    assert "PrivateBridgeBoom" in caplog.text
    assert "private-row-content" not in caplog.text
    assert [m["type"] for m in wire] == ["turn.start"]


@pytest.mark.usefixtures("real_build_revision")
@pytest.mark.parametrize("op", ["authorize", "hints"])
def test_policy_never_runs_on_admitted_bridge(turn, tmp_path, monkeypatch, real_build_revision, op):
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
def test_partial_duplicate_then_conflict_never_executes(turn, tmp_path, monkeypatch, real_build_revision):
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
        monkeypatch.setattr(server, "_session_home", lambda _: session["profile_home"] + "/other")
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
