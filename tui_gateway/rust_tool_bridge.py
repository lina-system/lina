"""Execute one negotiated tool round in the session's owning process."""

from __future__ import annotations

import contextlib
import json
import re
import threading
import time
from functools import partial

from tui_gateway.contracts.compute_host import StagedReasoning, ToolCall, ToolProgress, ToolResult
from tui_gateway.rust_plan_input import BRIDGE_TOOLS, NATIVE_TOOLS, admitted_tool_names
from tui_gateway.rust_turn_plan import RustTurnConflict

CAPABILITY = "tool_bridge.v1"
MAX_LINE_BYTES = 1024 * 1024
MAX_CONTROL_BYTES = 16 * MAX_LINE_BYTES
_LARGE_CONTROLS = {b"turn.end", b"turn.error", b"read_file.policy", b"iteration.summary",
                   b"context.preflight", b"model.retry", b"rpc"}
_LEADING_KIND = re.compile(rb'^\s*\{\s*"type"\s*:\s*"([^"\\]*)"')
_JSON_TOKENS = re.compile(rb'"(?:[^"\\]++|\\.)*"|[][{}:,]')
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
            # Rust serializes tool.call with type first. Legacy controls can put
            # type AFTER their transcript or native read payload.
            kind = _LEADING_KIND.match(raw)
            if kind and kind[1] not in _LARGE_CONTROLS:
                raise ValueError("oversized Rust frame")
            raw += stream.readline(MAX_CONTROL_BYTES + 1 - len(raw))
            if not _large_control(raw):
                raise ValueError("oversized Rust frame")
        if not raw.endswith(b"\n"):
            raise ValueError("incomplete or oversized Rust frame")
        yield raw[:-1]


def _large_control(raw):
    # Inspect only top-level keys, before allocating a parsed transcript.
    # Nested or repeated discriminators cannot authorize a large frame.
    tokens = iter(_JSON_TOKENS.finditer(raw))
    depth = 0
    found = False
    key = False
    for token in tokens:
        text = token[0] if token.end() - token.start() <= 6 else None
        if text in (b"{", b"["):
            depth += 1
            key = depth == 1 and text == b"{"
        elif text in (b"}", b"]"):
            depth -= 1
        elif depth == 1 and text == b",":
            key = True
        elif depth == 1 and key:
            key = False
            # Native controls use plain ASCII keys. Refuse alternate encodings
            # of the discriminator before json.loads can collapse duplicates.
            if b"\\" in token[0]:
                return False
            if text != b'"type"':
                continue
            colon = next(tokens, None)
            if colon is None or colon[0] != b":":
                return False
            value = next(tokens, None)
            if found or value is None or value[0][1:-1] not in _LARGE_CONTROLS:
                return False
            found = True
    return found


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
        self.tool_names = admitted_tool_names(frame["turn_plan"]["tools"])
        if (not self.stage.get("tool_bridge") or self.lease is None or proc is None
                or proc is not self.stage.get("tool_proc") or proc.poll() is not None
                or frame.get("turn_id") != self.turn_id or not supports_tool_bridge(host._hello)
                or not self.tool_names or self.tool_names == NATIVE_TOOLS
                or self.tool_names != self.stage.get("tool_names")
                or self.tool_names != admitted_tool_names(self.agent.tools)
                or self.tool_names != self.agent.valid_tool_names):
            raise RustTurnConflict("tool bridge was not admitted")
        self.home = str(server._session_home(self.session))
        self.cwd = str(server._session_cwd(self.session))
        self.vouch = server._active_session_lease_vouch(self.session)
        self.reader = None
        self.round_no = 1
        self.slots = {}
        self.byte_count = 0
        self.executing = False
        self.lock = threading.Condition(threading.RLock())
        self.stopped = False
        self.settled = threading.Event()
        self._workers = 0
        self._calls = {}
        self._states = {}
        self._saved = {}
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
            if (self.stopped or host._proc is not self.proc or self.proc.poll() is not None
                    or host._tool_round is not self or host._event_source != (self.reader, self.turn_id)
                    or host._final_event is not None or not session.get("running")
                    or session.get("_closing") or session.get("_turn_cancel_requested")
                    or session.get("_compute_host_turn_host") is not host
                    or session.get("_compute_host_turn_id") != self.turn_id
                    or session.get("_rust_turn_stage") is not stage or session.get("agent") is not agent
                    or session.get("session_key") != stage["session_key"] or agent.session_id != stage["session_key"]
                    or session.get("history_version") != stage["history_version"]
                    or session.get("history") != stage["history"]
                    or agent.valid_tool_names != self.tool_names
                    or admitted_tool_names(agent.tools) != self.tool_names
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
        with self.host._lock, self.lock:
            if self.reader is None:
                self.reader = threading.current_thread()
            if (self.reader is not threading.current_thread() or slot.sid != self.host.sid
                    or slot.turn_id != self.turn_id or self.host._proc is not self.proc
                    or slot.count > MAX_CALLS or size > MAX_LINE_BYTES
                    or self.host._event_source != (self.reader, self.turn_id)):
                raise RustTurnConflict("invalid tool round")
            if self.stopped:
                return
            key = slot.round_no, slot.call_id
            if key in self._calls:
                if self._calls[key] != slot:
                    raise RustTurnConflict("conflicting tool call identity")
                if key in self._saved:
                    self._check_owner()
                    self.host._send_frame(self._saved[key])
                return
            if slot.round_no != self.round_no:
                raise RustTurnConflict("invalid tool round number")
            previous = self.slots.get(slot.index)
            if previous == slot:
                return
            if (previous or self.executing or self.byte_count + size > MAX_ROUND_BYTES
                    or any(s.count != slot.count or s.call_id == slot.call_id for s in self.slots.values())):
                raise RustTurnConflict("conflicting tool round")
            self.slots[slot.index] = slot
            self._calls[key] = slot
            self._states[key] = "collected"
            self.byte_count += size
            if len(self.slots) != slot.count:
                return
            self.executing = True
            calls = [self.slots[i] for i in range(slot.count)]
        spawn_context_thread(self._run, name="rust-tool-round", args=(calls,)).start()

    def stop(self):
        """Return True on the first stop. The caller then withdraws the open
        approval, after it has released the supervisor lock."""
        from agent.interrupt_compat import request_hard_interrupt

        with self.lock:
            if self.stopped:
                return False
            self.stopped = True
            self.stage["bridge_stopped"] = True
            for key, state in self._states.items():
                if state == "running":
                    self._states[key] = "outcome_unknown"
        request_hard_interrupt(self.agent)
        return True

    @contextlib.contextmanager
    def dispatch(self, round_no, call_id):
        key = round_no, call_id
        with self.lock:
            admitted = (not self.stopped and self.proc.poll() is None
                        and not self.session.get("_closing") and not self.session.get("_turn_cancel_requested")
                        and self._states.get(key) == "reserved")
            if admitted:
                self._states[key] = "running"
                self._workers += 1
        try:
            yield admitted
        finally:
            if admitted:
                with self.lock:
                    self._workers -= 1
                    self.lock.notify_all()

    def has_workers(self):
        with self.lock:
            return bool(self.executing or self._workers)

    def wait_workers(self):
        with self.lock:
            self.lock.wait_for(lambda: not self.executing and not self._workers)

    def _run(self, calls):
        try:
            self._check_owner()
            with _worker_scope(self.host.sid, self.session, self.agent):
                results = self._execute(calls)
            with self.host._lock, self.lock:
                self._check_owner()
                if self._workers:
                    # A timed-out effect can still change the workspace. Rust
                    # must finish this turn before it requests any more tools.
                    results[-1]["round_action"] = "stop"
                for result in results:
                    key = result["round_no"], result["call_id"]
                    self._saved[key] = result
                    effect = (result["error"] or {}).get("effect")
                    self._states[key] = "outcome_unknown" if effect == "unknown" else "saved"
                    self.host._send_frame(result)
                self.slots.clear()
                self.byte_count = 0
                self.round_no += 1
                self.executing = False
                self.lock.notify_all()
        except Exception:
            # Termination enters the ordinary crash settlement, which preserves
            # the committed prefix. Never log exceptions containing private rows.
            with self.lock:
                if not self.stopped and not self.session.get("_turn_cancel_requested"):
                    self.host._stop_pipe(self.proc)
                self.executing = False
                self.lock.notify_all()

    def _execute(self, calls):
        from agent.conversation_loop import _invalid_tool_name_error_content
        from agent.transports.types import NormalizedResponse, ToolCall as ModelCall
        from agent.turn_tool_round import stage_tool_call_message
        from agent.turn_tool_validation import validate_tool_calls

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
        if verdict.action == "truncated":
            results = [_empty_result(c, "truncated" if i == len(calls) - 1 else None)
                       for i, c in enumerate(calls)]
            results[-1] = results[-1].model_copy(update={"content": verdict.truncated_notice})
            return _wire_results(results)
        if verdict.action == "return":
            raise RustTurnConflict("validation cannot produce a tool round")
        if verdict.action == "continue" and len(messages) == start:
            return _wire_results([
                _empty_result(c, "retry" if i == len(calls) - 1 else None)
                for i, c in enumerate(calls)
            ])
        if [tc.id for tc in response.tool_calls] != [slot.call_id for slot in calls]:
            raise RustTurnConflict("validation changed tool slots")
        if verdict.action == "ok":
            response.tool_calls = agent._deduplicate_tool_calls(response.tool_calls)
            assistant, duplicate = stage_tool_call_message(
                agent, assistant_message=response, finish_reason=head.finish_reason, messages=messages)
            messages.append(assistant)
            for tc in response.tool_calls:
                if tc.name not in self.tool_names:
                    messages.append({"role": "tool", "tool_call_id": tc.id, "name": tc.name,
                                     "content": _invalid_tool_name_error_content(tc.name, agent.valid_tool_names)})
            response.tool_calls = [tc for tc in response.tool_calls if tc.name in self.tool_names]
        self._check_owner()
        if agent._flush_messages_to_session_db(messages, stage["history"]) is False:
            raise RustTurnConflict("tool call persistence failed")
        self._adopt_committed(messages)
        if verdict.action == "ok":
            self._check_owner()
            if not duplicate:
                agent._emit_interim_assistant_message(assistant)
            with self._relay_progress(calls):
                self._check_owner()
                from agent.tool_executor import tool_dispatch_scope

                with self.lock:
                    for c in calls:
                        self._states[c.round_no, c.call_id] = "reserved"
                token = tool_dispatch_scope.set(partial(self.dispatch, self.round_no))
                try:
                    agent._execute_tool_calls(response, messages, self.task_id, self.round_no)
                finally:
                    tool_dispatch_scope.reset(token)
                    # A stopped executor can have committed only a prefix of its
                    # result rows. Never manufacture the remaining outcomes.
                    from agent.context_compressor import _DB_PERSISTED_MARKER

                    if self.stopped and not getattr(agent, "_incremental_persistence_failed", False):
                        offset = len(stage["history"])
                        committed = [m for m in messages[offset:] if m.get(_DB_PERSISTED_MARKER)]
                        self._adopt_committed([*stage["history"], *committed])
        if (getattr(agent, "_incremental_persistence_failed", False)
                or getattr(agent, "_tool_guardrail_halt_decision", None) is not None):
            raise RustTurnConflict("tool batch failed")
        rows = messages[start:]
        results = _results(calls, rows, tool_names=self.tool_names)
        # The budget may rewrite an already-flushed row. That operation can
        # fail independently of the first flush, so verify the actual store.
        stored = self.lease.db.get_messages_as_conversation(stage["session_key"])[-(len(rows) - 1):]
        if [(r.get("tool_call_id"), r.get("content")) for r in stored] != [
                (r["tool_call_id"], r["content"]) for r in rows[1:]]:
            raise RustTurnConflict("model input differs from persisted results")
        self._adopt_committed(messages)
        return results

    @contextlib.contextmanager
    def _relay_progress(self, calls):
        from tui_gateway.tool_progress import lifecycle_publish_scope

        callback = self.agent.tool_progress_callback
        by_id = {c.call_id: c for c in calls}
        sequences = {}
        active = True

        def live():
            return active and not self.stopped and self.host._proc is self.proc and self.proc.poll() is None

        @contextlib.contextmanager
        def publication():
            # Admit under the lock, write after it: a stalled transport must not
            # hold off Stop or child-death settlement.
            with self.lock:
                admitted = live()
            yield admitted

        def fenced(fn):
            def call(*args, **kwargs):
                with self.lock:
                    if not live():
                        return
                # Snapshot reads and diff preparation can block. Recheck round
                # ownership at publication, after that work has completed.
                token = lifecycle_publish_scope.set(publication)
                try:
                    return fn(*args, **kwargs)
                finally:
                    lifecycle_publish_scope.reset(token)
            return call if fn is not None else None

        public = fenced(callback)

        def relay(event, *args, **kwargs):
            if public is not None:
                public(event, *args, **kwargs)
            with self.host._lock, self.lock:
                if not live() or event != "tool.progress" or (c := by_id.get(kwargs.get("tool_call_id"))) is None:
                    return
                seq = sequences.get(c.call_id, 0) + 1
                frame = ToolProgress(**_identity(c), type=event, seq=seq, progress=kwargs["progress"],
                                     total=kwargs.get("total"), percent=kwargs.get("percent"))
                sequences[c.call_id] = seq
                self.host._send_frame(frame.model_dump())

        self.agent.tool_progress_callback = relay
        start, complete = self.agent.tool_start_callback, self.agent.tool_complete_callback
        self.agent.tool_start_callback = fenced(start)
        self.agent.tool_complete_callback = fenced(complete)
        try:
            yield
        finally:
            with self.lock:
                active = False
            self.agent.tool_progress_callback = callback
            self.agent.tool_start_callback = start
            self.agent.tool_complete_callback = complete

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


def _empty_result(call, action=None):
    return ToolResult(**_identity(call), type="tool.result", content="", error=None,
                      truncated=False, round_action=action)


def _results(calls, rows, *, tool_names: frozenset[str] = BRIDGE_TOOLS):
    from agent.tool_executor import _detect_tool_failure, extract_persisted_path
    from utils import safe_json_loads

    by_id = {c.call_id: c for c in calls}
    staged = [{"call_id": c["id"], **c["function"]} for c in rows[0]["tool_calls"]]
    staged_by_id = {c["call_id"]: c for c in staged}
    retained = [c.call_id for c in calls if c.call_id in staged_by_id]
    if (not retained or [c["call_id"] for c in staged] != retained
            or len(rows) != len(retained) + 1 or {r.get("tool_call_id") for r in rows[1:]} != set(retained)):
        raise RustTurnConflict("incomplete persisted round")
    changed = staged != [{"call_id": c.call_id, "name": c.name, "arguments": c.arguments} for c in calls]
    # The parent can derive text from details or supply a provider's thinking pad.
    raw = calls[0].assistant.reasoning_content
    reasoning, content = rows[0].get("reasoning"), rows[0].get("reasoning_content")
    staged_reasoning = (StagedReasoning(reasoning=reasoning, reasoning_content=content)
                        if (reasoning, content) != (raw or None, raw) else None)
    expected_content = (calls[0].assistant.content or "").strip()
    actual_content = rows[0].get("content") or ""
    staged_content = actual_content if actual_content != expected_content else None
    results = [_empty_result(c) for c in calls if c.call_id not in staged_by_id]
    for i, row in enumerate(rows[1:], 1):
        c = by_id[row["tool_call_id"]]
        name = row.get("name") or row.get("tool_name")
        content = row["content"]
        if row["role"] != "tool" or not isinstance(content, str) or name != staged_by_id[c.call_id]["name"]:
            raise RustTurnConflict("unsupported tool result")
        error = None
        if row.get("effect_disposition") == "unknown":
            error = {"code": "outcome_unknown", "effect": "unknown"}
        elif name not in tool_names:
            error = {"code": "unavailable", "effect": "none"}
        elif _detect_tool_failure(name, content)[0]:
            data = safe_json_loads(content)
            message = data.get("error") if isinstance(data, dict) else None
            # The Python write and plugin gates return legacy BLOCKED errors
            # before any effect. Preserve their persisted model-facing text.
            denied = isinstance(data, dict) and (
                data.get("user_consent") is False
                or isinstance(message, str) and message.startswith((
                    "BLOCKED: Action ", "BLOCKED: write to protected agent-instruction file",
                    "BLOCKED: write to SSH config file", "BLOCKED: plugin approval",
                ))
            )
            error = {"code": "denied" if denied else "tool_error", "effect": "none"}
        last = i == len(retained)
        result = ToolResult(**_identity(c), type="tool.result", content=content, error=error,
                            resolved_name=name if name != c.name else None,
                            truncated=bool(extract_persisted_path(content)),
                            round_action="continue" if last else None,
                            staged_calls=staged if changed and last else None,
                            staged_reasoning=staged_reasoning if last else None,
                            staged_content=staged_content if last else None)
        results.append(result)
    return _wire_results(results)


def _wire_results(results):
    frames = []
    round_bytes = 0
    for result in results:
        excluded = {k for k in ("staged_content", "staged_reasoning") if getattr(result, k) is None}
        wire = result.model_dump(exclude=excluded)
        wire_bytes = len(json.dumps(wire, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
        if wire_bytes > MAX_LINE_BYTES:
            raise RustTurnConflict("oversized tool result")
        round_bytes += wire_bytes
        if round_bytes > MAX_ROUND_BYTES:
            raise RustTurnConflict("oversized tool result round")
        frames.append(wire)
    return frames
