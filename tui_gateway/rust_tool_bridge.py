"""Execute one negotiated read-only model round in the session's owning process."""

from __future__ import annotations

import contextlib
import json
import logging
import re
import threading
import time

from tui_gateway.contracts.compute_host import (
    LARGE_RESPONSE_CONTROLS, StagedReasoning, ToolCall, ToolProgress, ToolResult,
)
from tui_gateway.rust_plan_input import BRIDGE_TOOLS
from tui_gateway.rust_turn_plan import RustTurnConflict

logger = logging.getLogger(__name__)

CAPABILITY = "tool_bridge.v1"
MAX_LINE_BYTES = 1024 * 1024
MAX_CONTROL_BYTES = 16 * MAX_LINE_BYTES
_LARGE_CONTROLS = frozenset(name.encode("ascii") for name in LARGE_RESPONSE_CONTROLS)
_LEADING_KIND = re.compile(rb'^\s*\{\s*"type"\s*:\s*"([^"\\]*)"')
MAX_ROUND_BYTES = 4 * MAX_LINE_BYTES
MAX_CALLS = 32


def supports_tool_bridge(hello):
    capabilities = hello.get("capabilities")
    return (isinstance(capabilities, list) and all(isinstance(name, str) for name in capabilities)
            and CAPABILITY in capabilities)


def bounded_stdout_lines(stream):
    """Read bytes before decoding. The limit excludes the JSONL delimiter."""
    while raw := stream.readline(MAX_LINE_BYTES + 1):
        if len(raw) > MAX_LINE_BYTES and not raw.endswith(b"\n"):
            # Rust emits "type" first on every stdout frame, so any frame
            # without a leading large-control discriminator fails at 1 MiB.
            kind = _LEADING_KIND.match(raw)
            if not kind or kind[1] not in _LARGE_CONTROLS:
                raise ValueError("oversized Rust frame")
            raw += stream.readline(MAX_CONTROL_BYTES + 1 - len(raw))
        if not raw.endswith(b"\n"):
            raise ValueError("incomplete or oversized Rust frame")
        yield raw[:-1]


class RustToolRound:
    """One active turn per pipe, with at most one incomplete or executing round."""

    def __init__(self, host, proc, frame):
        from tui_gateway import server

        self.host = host
        self.proc = proc
        self.session = host.session
        self.stage = self.session["_rust_turn_stage"]
        self.turn_id = self.stage["turn_id"]
        # _invoke_agent passes the stored key as AIAgent.run_conversation(task_id=...).
        self.task_id = self.stage["session_key"]
        self.agent = self.session["agent"]
        self.lease = self.stage.get("tool_lease")
        names = [t["function"]["name"] for t in frame["turn_plan"]["tools"]]
        if (not self.stage.get("tool_bridge") or self.lease is None or proc is None
                or proc is not self.stage.get("tool_proc") or proc.poll() is not None
                or frame.get("turn_id") != self.turn_id or not supports_tool_bridge(host._hello)
                or sorted(names) != sorted(BRIDGE_TOOLS)):
            raise RustTurnConflict("tool bridge was not admitted")
        self.home = str(server._session_home(self.session))
        self.cwd = str(server._session_cwd(self.session))
        self.vouch = server._active_session_lease_vouch(self.session)
        self.reader = None
        self.round_no = 1
        self.slots = {}
        self.byte_count = 0
        self.executing = False
        self.lock = threading.Lock()
        self.agent._invalid_json_retries = 0
        self.agent._invalid_tool_retries = 0

    @property
    def pending(self):
        with self.lock:
            return bool(self.slots)

    def _check_owner(self):
        from tui_gateway import server

        host, session, stage, agent = self.host, self.session, self.stage, self.agent
        with session["history_lock"]:
            if (host._proc is not self.proc or self.proc.poll() is not None
                    or host._tool_round is not self or host._event_source != (self.reader, self.turn_id)
                    or host._final_event is not None or not session.get("running")
                    or session.get("_closing") or session.get("_turn_cancel_requested")
                    or session.get("_compute_host_turn_host") is not host
                    or session.get("_compute_host_turn_id") != self.turn_id
                    or session.get("_rust_turn_stage") is not stage or session.get("agent") is not agent
                    or session.get("session_key") != stage["session_key"] or agent.session_id != stage["session_key"]
                    or session.get("history_version") != stage["history_version"]
                    or session.get("history") != stage["history"] or agent.valid_tool_names != BRIDGE_TOOLS
                    or self.home != str(server._session_home(session)) or self.cwd != str(server._session_cwd(session))
                    or self.home != host.expected_hermes_home
                    or self.vouch != server._active_session_lease_vouch(session)):
                raise RustTurnConflict("tool round lost session ownership")
        lease = self.lease
        if (not lease.is_turn_active() or lease.agent is not agent or lease.db is not agent._session_db
                or lease.holder != agent._active_session_turn_lease_holder
                or (lease.db.session_turn_lease_expires_at(lease.session_id, lease.holder) or 0) <= time.time()):
            raise RustTurnConflict("tool round lost durable lease")

    def receive(self, frame, size):
        from agent.memory_provider import spawn_context_thread

        slot = ToolCall.model_validate(frame, strict=True)
        with self.lock:
            if self.reader is None:
                self.reader = threading.current_thread()
            if (self.reader is not threading.current_thread() or slot.sid != self.host.sid
                    or slot.turn_id != self.turn_id or slot.round_no != self.round_no
                    or slot.count > MAX_CALLS or size > MAX_LINE_BYTES
                    or self.host._event_source != (self.reader, self.turn_id)):
                raise RustTurnConflict("invalid tool round")
            previous = self.slots.get(slot.index)
            if previous == slot:
                return
            if (previous or self.executing or self.byte_count + size > MAX_ROUND_BYTES
                    or any(s.count != slot.count or s.call_id == slot.call_id for s in self.slots.values())):
                raise RustTurnConflict("conflicting tool round")
            self.slots[slot.index] = slot
            self.byte_count += size
            if len(self.slots) != slot.count:
                return
            self.executing = True
            calls = [self.slots[i] for i in range(slot.count)]
        spawn_context_thread(self._run, name="rust-tool-round", args=(calls,)).start()

    def _run(self, calls):
        try:
            with _worker_scope(self.host.sid, self.session, self.agent):
                with self.host.settlement_lock:
                    state, payload = self._prepare_round(calls)
                    if state != "execute":
                        self._send_results(payload)
                        return
                response, messages, start, interim = payload
                self._check_owner()
                if interim is not None:
                    self.agent._emit_interim_assistant_message(interim)
                kept_ids = {tc.id for tc in response.tool_calls}
                with self._relay_progress([c for c in calls if c.call_id in kept_ids]):
                    self._check_owner()
                    self.agent._execute_tool_calls(response, messages, self.task_id, self.round_no)
                with self.host.settlement_lock:
                    results = self._finish_round(calls, messages, start)
                    self._send_results(results)
        except Exception as exc:  # health: allow BLE001 -- terminate pipe on any bridge failure without leaking private rows
            # Termination enters the ordinary crash settlement, which preserves
            # the committed prefix. Never log exceptions containing private rows.
            logger.warning("Rust tool bridge round failed (%s)", type(exc).__name__)
            self.host._stop_pipe(self.proc)

    def _send_results(self, results):
        with self.lock, self.host._lock:
            self._check_owner()
            for result in results:
                self.host._send_frame(result)
            self.slots.clear()
            self.byte_count = 0
            self.executing = False
            self.round_no += 1

    def _prepare_round(self, calls):
        from agent.conversation_loop import _invalid_tool_name_error_content
        from agent.transports.types import NormalizedResponse, ToolCall as ModelCall
        from agent.turn_tool_round import stage_tool_call_message
        from agent.turn_tool_validation import validate_tool_calls

        self._check_owner()
        agent, stage = self.agent, self.stage
        messages = [*stage["history"], *stage["rows"]]
        start = len(messages)
        head = calls[0].assistant
        response = NormalizedResponse(head.content, [ModelCall(c.call_id, c.name, c.arguments) for c in calls],
                                      head.finish_reason, provider_data=head.model_dump(
                                          include={"reasoning_content", "reasoning_details"}, exclude_none=True))
        verdict = validate_tool_calls(agent, response, head.finish_reason, messages=messages,
                                      conversation_history=stage["history"], api_call_count=self.round_no,
                                      effective_task_id=self.task_id)
        if verdict.action == "return":
            raise RustTurnConflict("validation cannot produce a tool round")
        if verdict.action == "continue" and len(messages) == start:
            return "retry", _retry_results(calls)
        slot_ids = [slot.call_id for slot in calls]
        if verdict.action == "ok":
            response.tool_calls = agent._deduplicate_tool_calls(response.tool_calls)
            if not _is_subsequence([tc.id for tc in response.tool_calls], slot_ids):
                raise RustTurnConflict("validation changed tool slots")
            assistant, duplicate = stage_tool_call_message(
                agent, assistant_message=response, finish_reason=head.finish_reason, messages=messages)
            messages.append(assistant)
            for tc in response.tool_calls:
                if tc.name not in BRIDGE_TOOLS:
                    messages.append({"role": "tool", "tool_call_id": tc.id, "name": tc.name,
                                     "content": _invalid_tool_name_error_content(tc.name, agent.valid_tool_names)})
            response.tool_calls = [tc for tc in response.tool_calls if tc.name in BRIDGE_TOOLS]
        elif [tc.id for tc in response.tool_calls] != slot_ids:
            raise RustTurnConflict("validation changed tool slots")
        self._check_owner()
        if agent._flush_messages_to_session_db(messages, stage["history"]) is False:
            raise RustTurnConflict("tool call persistence failed")
        self._adopt_committed(messages)
        if verdict.action != "ok":
            rows = messages[start:]
            self._verify_persisted_tool_rows(rows)
            return "done", _results(calls, rows)
        return "execute", (response, messages, start, None if duplicate else assistant)

    def _finish_round(self, calls, messages, start):
        self._check_owner()
        if (getattr(self.agent, "_incremental_persistence_failed", False)
                or getattr(self.agent, "_tool_guardrail_halt_decision", None) is not None):
            raise RustTurnConflict("tool batch failed")
        rows = messages[start:]
        results = _results(calls, rows)
        self._verify_persisted_tool_rows(rows)
        self._adopt_committed(messages)
        return results

    def _verify_persisted_tool_rows(self, rows):
        # The budget may rewrite an already-flushed row. That operation can
        # fail independently of the first flush, so verify the actual store.
        expected = [(r["tool_call_id"], r["content"]) for r in rows[1:]]
        stored = self.lease.db.get_messages_as_conversation(self.stage["session_key"])[-len(expected):]
        if [(r.get("tool_call_id"), r.get("content")) for r in stored] != expected:
            raise RustTurnConflict("model input differs from persisted results")

    @contextlib.contextmanager
    def _relay_progress(self, calls):
        callback = self.agent.tool_progress_callback
        by_id = {c.call_id: c for c in calls}
        sequences = {}
        active = True

        def relay(event, *args, **kwargs):
            if callback is not None:
                callback(event, *args, **kwargs)
            if event != "tool.progress" or (c := by_id.get(kwargs.get("tool_call_id"))) is None:
                return
            with self.lock, self.host._lock:
                if not active or self.host._proc is not self.proc or self.proc.poll() is not None:
                    return
                seq = sequences.get(c.call_id, 0) + 1
                frame = ToolProgress(**_identity(c), type=event, seq=seq, progress=kwargs["progress"],
                                     total=kwargs.get("total"), percent=kwargs.get("percent"))
                sequences[c.call_id] = seq
                self.host._send_frame(frame.model_dump())

        self.agent.tool_progress_callback = relay
        try:
            yield
        finally:
            with self.lock:
                active = False
            self.agent.tool_progress_callback = callback

    def _adopt_committed(self, messages):
        from agent.context_compressor import _DB_PERSISTED_MARKER
        from tui_gateway.rust_turn_plan import _adopt_rust_snapshot

        rows = messages[len(self.stage["history"]):]
        if not all(r.get(_DB_PERSISTED_MARKER) for r in rows):
            raise RustTurnConflict("tool row was not committed")
        self.stage["rows"] = list(rows)
        _adopt_rust_snapshot(self.session, messages)


@contextlib.contextmanager
def _worker_scope(sid, session, agent):
    from hermes_constants import reset_hermes_home_override
    from tui_gateway import server

    st = server._TurnRun(agent=agent, one_turn_restore=None, terminal_callback=None, receipt_committed=False)
    try:
        server._bind_turn_input_scopes(sid, session, st.scopes)
        server._wire_callbacks(sid)
        server._register_session_cwd(session)
        yield
    finally:
        try:
            server._release_turn_scopes(sid, session, st)
        finally:
            if st.scopes.home is not None:
                reset_hermes_home_override(st.scopes.home)


def _identity(c):
    return c.model_dump(include={"v", "sid", "turn_id", "round_no", "index", "call_id", "name"})


def _is_subsequence(sub, seq):
    if not sub or len(set(sub)) != len(sub):
        return False
    items = iter(seq)
    return all(item in items for item in sub)


def _checked_wire_bytes(wire, round_bytes):
    wire_bytes = len(json.dumps(wire, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
    if wire_bytes > MAX_LINE_BYTES:
        raise RustTurnConflict("oversized tool result")
    if round_bytes + wire_bytes > MAX_ROUND_BYTES:
        raise RustTurnConflict("oversized tool result round")
    return wire_bytes


def _retry_results(calls):
    results = []
    round_bytes = 0
    last = len(calls) - 1
    for index, c in enumerate(calls):
        result = ToolResult(**_identity(c), type="tool.result", content="", error=None, truncated=False,
                            round_action="retry" if index == last else None)
        wire = result.model_dump(exclude={"staged_calls", "staged_reasoning", "staged_content"})
        round_bytes += _checked_wire_bytes(wire, round_bytes)
        results.append(wire)
    return results


def _results(calls, rows):
    from agent.tool_executor import _detect_tool_failure, extract_persisted_path

    by_id = {c.call_id: c for c in calls}
    staged = [{"call_id": c["id"], **c["function"]} for c in rows[0]["tool_calls"]]
    staged_ids = [c["call_id"] for c in staged]
    if (not _is_subsequence(staged_ids, [c.call_id for c in calls])
            or len(rows) != len(staged) + 1 or {r.get("tool_call_id") for r in rows[1:]} != set(staged_ids)):
        raise RustTurnConflict("incomplete persisted round")
    staged_by_id = {c["call_id"]: c for c in staged}
    changed = staged != [{"call_id": c.call_id, "name": c.name, "arguments": c.arguments} for c in calls]
    # The parent can derive text from details or supply a provider's thinking pad.
    raw = calls[0].assistant.reasoning_content
    reasoning, content = rows[0].get("reasoning"), rows[0].get("reasoning_content")
    staged_reasoning = (StagedReasoning(reasoning=reasoning, reasoning_content=content)
                        if (reasoning, content) != (raw or None, raw) else None)
    expected_content = (calls[0].assistant.content or "").strip()
    actual_content = rows[0].get("content") or ""
    staged_content = actual_content if actual_content != expected_content else None
    results = []
    round_bytes = 0
    for dropped in (c for c in calls if c.call_id not in staged_by_id):
        result = ToolResult(**_identity(dropped), type="tool.result", content="", error=None,
                            truncated=False, round_action=None)
        wire = result.model_dump(exclude={"staged_calls", "staged_reasoning", "staged_content"})
        round_bytes += _checked_wire_bytes(wire, round_bytes)
        results.append(wire)
    for i, row in enumerate(rows[1:], 1):
        c = by_id[row["tool_call_id"]]
        name = row.get("name") or row.get("tool_name")
        content = row["content"]
        if row["role"] != "tool" or not isinstance(content, str) or name != staged_by_id[c.call_id]["name"]:
            raise RustTurnConflict("unsupported tool result")
        error = None
        if name not in BRIDGE_TOOLS:
            error = {"code": "unavailable", "effect": "none"}
        elif _detect_tool_failure(name, content)[0]:
            error = {"code": "tool_error", "effect": "none"}
        last = i == len(rows) - 1
        result = ToolResult(**_identity(c), type="tool.result", content=content, error=error,
                            resolved_name=name if name != c.name else None,
                            truncated=bool(extract_persisted_path(content)),
                            round_action="continue" if last else None,
                            staged_calls=staged if changed and last else None,
                            staged_reasoning=staged_reasoning if last else None,
                            staged_content=staged_content if last else None)
        excluded = {k for k in ("staged_calls", "staged_reasoning", "staged_content") if getattr(result, k) is None}
        wire = result.model_dump(exclude=excluded)
        round_bytes += _checked_wire_bytes(wire, round_bytes)
        results.append(wire)
    return results
