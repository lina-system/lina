"""Own the process, private file policy and client events of one Rust-hosted session."""

from __future__ import annotations

import contextlib
import json
import logging
import os
import random
import re
import threading
from pathlib import Path
from types import SimpleNamespace
from weakref import WeakKeyDictionary

from pydantic import TypeAdapter, ValidationError

from tui_gateway.contracts.compute_host import ModelRetry, ProviderError, TransportError
from tui_gateway.host_supervisor import HostSupervisor, NativeHostBuildError, _build_sha
from tui_gateway.rust_plan_input import AdmissionReason
from tui_gateway.rust_tool_bridge import CAPABILITY, RustToolRound, bounded_stdout_lines, supports_tool_bridge
from tui_gateway.rust_turn_plan import rust_plan_state

logger = logging.getLogger(__name__)
_MODEL_FAILURE = TypeAdapter(ProviderError | TransportError)

_TURN_EVENTS = frozenset({
    "message.start", "message.delta", "message.interim", "message.complete",
    "reasoning.delta", "thinking.delta", "tool.generating", "tool.start", "tool.complete",
})


class _ProviderFailure(Exception):
    def __init__(self, failure: ProviderError, detail: str):
        self.status_code = failure.status_code
        self.body = {**failure.body_reset, "error": {
            "message": detail, "code": failure.code, "retry_after": failure.body_retry_after, **failure.error_reset,
        }}
        self.response = SimpleNamespace(headers={
            "Retry-After": failure.retry_after, "x-ratelimit-reset": failure.rate_limit_reset,
        })
        super().__init__(detail)


class RustHostSupervisor(HostSupervisor):
    requires_build_sha = True
    # start() runs under the supervisor lock, which the exit watcher needs to clear a child.
    exit_retry_secs = 0.0

    def __init__(self, sid, session, *, home, credentials, endpoint, cfg):
        if not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", sid):
            raise ValueError("invalid compute host session id")
        self.sid = sid
        self.session = session
        self.endpoint = endpoint
        self.settlement_lock = threading.Lock()
        self._retired = False
        self._event_source = None
        self._tool_round = None
        self._reader = threading.local()
        self._final_event = None
        self.pending_goal = None
        self._failure_status = None
        self._read_grant = None
        self._stdout_lock = threading.Lock()
        self._stdout_drained = WeakKeyDictionary()
        self._stderr_stats = WeakKeyDictionary()
        self._stderr_drained = WeakKeyDictionary()
        self._started_child = False
        self._replacement_ready = False
        super().__init__(
            argv=["lina-turn-host"],
            registry_path=Path(home) / "state" / f"dashboard-rust-host-{sid}.json",
            expected_hermes_home=home,
            env={"HERMES_HOME": home, "OPENAI_API_KEY": credentials["OPENAI_API_KEY"]},
            rpc_sink=self._receive_supervisor_error,
            heartbeat_secs=cfg["compute_host_heartbeat_secs"],
            respawn_max=cfg["compute_host_respawn_max"],
            autostart=False,
        )
        if proxy := credentials.get("LINA_TURN_MODEL_PROXY"):
            self.env["LINA_TURN_MODEL_PROXY"] = proxy

    def _child_environment(self):
        # The default supervisor boots a Python agent which hydrates its own profile.
        # This process gets only the credentials resolved for its one model endpoint.
        return {"PATH": os.environ.get("PATH", os.defpath), **self.env}

    def start(self):
        with self._lock:
            if self._retired:
                raise RuntimeError("Rust compute host was retired")
            super().start()
            stage = self.session.get("_rust_turn_stage")
            if stage and stage.get("tool_bridge") and supports_tool_bridge(self._hello):
                stage.setdefault("tool_proc", self._proc)

    def _stdout_end(self, proc):
        with self._stdout_lock:
            return self._stdout_drained.setdefault(proc, threading.Event())

    def _drain_stdout(self, proc):
        try:
            super()._drain_stdout(proc)
        except (ValueError, RecursionError):
            self._stop_pipe(proc)
        finally:
            self._stdout_end(proc).set()

    def _stdout_lines(self, proc):
        for raw in bounded_stdout_lines(proc.stdout.buffer):
            self._reader.size = len(raw)
            yield raw.decode("utf-8")

    def _drain_stderr(self, proc):
        # Native diagnostics may include provider or file content.
        # Record only bounded content-free counts for startup failure messages.
        with self._stdout_lock:
            done = self._stderr_drained.setdefault(proc, threading.Event())
        lines = 0
        nbytes = 0
        last_byte = None
        try:
            while chunk := proc.stderr.buffer.read(8192):
                nbytes += len(chunk)
                lines += chunk.count(b"\n")
                last_byte = chunk[-1]
                with self._stdout_lock:
                    total_lines = lines + (1 if last_byte != 10 else 0)
                    self._stderr_stats[proc] = (total_lines, nbytes)
        finally:
            done.set()

    def _hello_timeout_detail(self, proc):
        if proc.poll() is not None:
            with self._stdout_lock:
                done = self._stderr_drained.get(proc)
            if done is not None:
                done.wait(timeout=0.05)
        with self._stdout_lock:
            lines, nbytes = self._stderr_stats.get(proc, (0, 0))
        return f"exit_code={proc.poll()} stderr_lines={lines} stderr_bytes={nbytes}"

    @staticmethod
    def _stop_pipe(proc):
        if proc.poll() is None:
            try:
                proc.kill()
            except ProcessLookupError:
                pass

    def _wait_for_exit(self, proc):
        from tui_gateway import server_requests

        proc.wait()
        bridge = self._tool_round
        if bridge is not None and bridge.proc is proc and bridge.pending and bridge.stop():
            server_requests.cancel(self.sid, "interrupted", method="approval")
        if not self._closing:
            # Flush already-written progress before publishing a crash. A slow
            # parent read-policy callback cannot indefinitely hold settlement.
            self._stdout_end(proc).wait(timeout=1)
        super()._wait_for_exit(proc)

    def submit_turn(self, frame, *, on_complete=None):
        # Serialize a synchronous pipe failure with child exit and shutdown. Only
        # a successfully written start may be settled by an asynchronous callback.
        with self._lock:
            with self.session["history_lock"]:
                if (self.session.get("_closing") or self.session.get("_turn_cancel_requested")
                        or self.session.get("_compute_host_turn_host") is not self
                        or self.session.get("_compute_host_turn_id") != frame.get("turn_id")):
                    raise RuntimeError("Rust turn lost ownership before dispatch")
            self._tool_round = None
            if (frame.get("turn_plan") or {}).get("tool_bridge") == CAPABILITY:
                self._tool_round = RustToolRound(self, self._proc, frame)
                return self._submit_started_turn(frame, on_complete=on_complete)
            return super().submit_turn(frame, on_complete=on_complete)

    def interrupt(self, sid, *, request_id=None, turn_id=None):
        from agent.memory_provider import spawn_context_thread
        from tui_gateway import server_requests

        with self._lock:
            if self._retired or not self.is_running():
                return
            if sid != self.sid or turn_id is None or turn_id not in self._pending_turns:
                return
            reason = "window_close" if self.session.get("_closing") else "interrupt"
            cancel = self._tool_round is not None and self._tool_round.stop()
            proc = self._proc
            retiring = self._retiring_for_frame_failure or proc.stdin is None
        # A stalled client transport or a full child pipe must hold neither
        # Stop nor the supervisor lock, and neither stall delays the other.
        if cancel:
            # Bind the cancel to this turn's approvals before the interrupt can
            # settle it and admit the next turn.
            ids = {r["id"] for r in server_requests.open_requests(sid) if r["method"] == "approval"}
            spawn_context_thread(server_requests.cancel, name="rust-host-cancel", args=(sid, "interrupted"),
                                 kwargs={"method": "approval", "ids": ids}).start()
        if retiring:
            raise RuntimeError("compute host is not running")
        frame = {"type": "interrupt", "sid": sid, "request_id": request_id or f"interrupt-{turn_id}",
                 "turn_id": turn_id, "reason": reason}
        spawn_context_thread(self._send_interrupt, name="rust-host-interrupt", args=(proc, frame)).start()

    def _send_interrupt(self, proc, frame):
        # A child that exits first settles the turn through its exit watcher.
        with contextlib.suppress(OSError, ValueError):
            self._write_frame(proc, frame)

    def _receive_activity(self, params):
        turn_id = params.get("turn_id")
        with self.session["history_lock"]:
            if (turn_id and self.session.get("running") and not self.session.get("_closing")
                    and self.session.get("_compute_host_turn_host") is self
                    and self.session.get("_compute_host_turn_id") == turn_id
                    and self._event_source == (threading.current_thread(), turn_id)):
                # Keep the child's monotonic sample so a repeated observation still ages.
                self.session["_compute_host_activity_ns"] = params.get("activity_ns")

    def _receive_event(self, message):
        from tui_gateway import server
        from tui_gateway.contracts.registry import EVENTS

        params = message.get("params")
        if not isinstance(params, dict) or params.get("session_id") != self.sid:
            return
        if message.get("method") == "compute_host.activity":
            self._receive_activity(params)
            return
        name = params.get("type")
        payload = params.get("payload")
        if (message.get("method") != "event" or not isinstance(name, str)
                or name not in _TURN_EVENTS or not isinstance(payload, dict)):
            return
        try:
            EVENTS[name].payload.model_validate_json(json.dumps(payload), strict=True)
        except ValidationError:
            return
        with self.session["history_lock"]:
            turn_id = self.session.get("_compute_host_turn_id")
            if (not turn_id or self.session.get("_compute_host_turn_host") is not self
                    or self.session.get("_closing")
                    or self._event_source != (threading.current_thread(), turn_id)
                    or ("turn_id" in payload and payload["turn_id"] != turn_id)
                    or self._final_event is not None):
                return
            if name == "message.complete":
                self._final_event = payload
                return
            if self._tool_round is not None and name in {"tool.start", "tool.progress", "tool.complete"}:
                return
        if name == "thinking.delta":
            text = payload["text"]
            if text:
                from agent.display import KawaiiSpinner

                face = random.choice(KawaiiSpinner.get_thinking_faces())
                verb = random.choice(KawaiiSpinner.get_thinking_verbs())
                text = f"{face} {verb}..."
            server._agent_thinking_update(self.sid, text)
            return
        if name == "tool.generating" and not server._tool_progress_enabled(self.sid):
            return
        server._emit(name, self.sid, payload)
        if name == "message.start":
            if (info := self.session.pop("_rust_pre_model_info", None)) is not None:
                server._emit("session.info", self.sid, info)

    def _receive_supervisor_error(self, message):
        from tui_gateway import server

        with self.session["history_lock"]:
            visible = self.session.get("_compute_host_turn_host") is self and not self.session.get("_closing")
        if visible:
            server._emit("error", self.sid, message["params"]["payload"])

    def _classify_model_failure(self, failure):
        from agent.error_classifier import classify_api_error
        from agent.redact import redact_sensitive_text
        from tui_gateway import server

        agent = rust_plan_state(self.session)
        if isinstance(failure, TransportError):
            error = ConnectionError("Model connection interrupted")
        else:
            detail = redact_sensitive_text(failure.message, force=True)
            detail = server._strip_prompt_echo(detail, (self.session.get("_rust_turn_stage") or {}).get("text"))
            if isinstance(agent.api_key, str) and agent.api_key:
                detail = detail.replace(agent.api_key, "[REDACTED]")
            error = _ProviderFailure(failure, detail)
        return error, classify_api_error(
            error, provider=agent.provider, model=agent.model, base_url=self.endpoint, api_key=agent.api_key,
        )

    def terminal_details(self, frame: dict) -> dict:
        with self.session["history_lock"]:
            payload = self._final_event or {}
        details = {key: payload[key] for key in ("text", "status", "error") if key in payload}
        if payload.get("status") == "complete" and (exhausted := frame.get("empty_response_exhausted")) in {
            "empty", "reasoning",
        }:
            from agent.turn_finalizer import _explain_abnormal_exit
            from tui_gateway import server

            with server._session_profile_runtime_scope(self.session, hydrate_secrets=False):
                text = _explain_abnormal_exit(
                    rust_plan_state(self.session), "(empty)", "empty_response_exhausted", False, logger)
            payload["text"] = text
            self._failure_status = (
                "⚠️ Model produced reasoning but no visible response after all retries. Returning empty."
                if exhausted == "reasoning"
                else "❌ Model returned no content after all retries. No fallback providers configured."
            )
            return {**details, "text": text}
        if payload.get("status") == "error" and frame.get("context_failure") in {
            "context_pressure", "context_preflight_unavailable",
        }:
            return {**details, "failure_reason": frame["context_failure"], "failure_retryable": True}
        if payload.get("status") == "error" and frame.get("failure_reason") == "content_policy_blocked":
            from agent.error_surface import build_error_surface_from_result
            from agent.redact import redact_sensitive_text
            from agent.turn_failure_copy import content_policy_copy, provider_label_for
            from tui_gateway import server

            with server._session_profile_runtime_scope(self.session, hydrate_secrets=False):
                detail = redact_sensitive_text(payload.get("error", ""), force=True)
                detail = server._strip_prompt_echo(detail, (self.session.get("_rust_turn_stage") or {}).get("text"))
                agent = rust_plan_state(self.session)
                text = "⚠️ " + content_policy_copy(
                    label=provider_label_for(agent.provider),
                    summary=detail or "the model returned no explanation",
                )
                error = f"content_policy_blocked: {detail or 'model declined (content_filter)'}"
                surface = build_error_surface_from_result(
                    {**frame, "error": error}, provider=agent.provider, model=agent.model,
                )
            payload.update(text=text, error=error, recoverable=False)
            if surface is not None:
                payload["error_surface"] = surface
            return {**details, "text": text, "error": error}
        if payload.get("status") != "error" or frame.get("provider_error") is None:
            return details
        from agent.error_classifier import FailoverReason
        from agent.error_surface import build_error_surface_from_result
        from agent.turn_failure_copy import exhausted_copy, nonretryable_copy, provider_label_for
        from tui_gateway import server

        try:
            failure = _MODEL_FAILURE.validate_python(frame["provider_error"], strict=True)
        except ValidationError:
            return details
        agent = rust_plan_state(self.session)
        with server._session_profile_runtime_scope(self.session, hydrate_secrets=False):
            error, classifier = self._classify_model_failure(failure)
            summary = agent._summarize_api_error(error)
            result = {"error": summary, "failure_reason": classifier.reason.value,
                      "failure_retryable": classifier.retryable}
            label = provider_label_for(agent.provider)
            if classifier.retryable:
                text = exhausted_copy(classifier.reason.value, label=label, attempts=failure.attempts,
                                      summary=summary, error=error)
                if classifier.reason in (FailoverReason.rate_limit, FailoverReason.upstream_rate_limit):
                    attempts = "attempt" if failure.attempts == 1 else "retries"
                    status = f"❌ Rate limited after {failure.attempts} {attempts} — {summary}"
                else:
                    status = f"❌ API failed after {failure.attempts} retries — {summary}"
            else:
                from agent.turn_recovery import _NONRETRYABLE_LABELS

                text = nonretryable_copy(classifier, provider=agent.provider, model=agent.model, summary=summary)
                heading = _NONRETRYABLE_LABELS.get(classifier.reason, f"{label} rejected the request and retrying won't help")
                status = f"❌ {heading}: {summary}"
            surface = build_error_surface_from_result(result, provider=agent.provider, model=agent.model)
        payload.update(text=text, error=summary, recoverable=True)
        if surface is not None:
            payload["error_surface"] = surface
        self._failure_status = status
        return {**details, **result, "text": text, "error_surface": surface}

    def finish_events(self, *, persisted, receipt=None, handoff=None):
        from tui_gateway import server

        with self.session["history_lock"]:
            payload, self._final_event = self._final_event, None
            self._event_source = None
            self._tool_round = None
            self._read_grant = None
            failure_status, self._failure_status = self._failure_status, None
        if persisted and payload is not None:
            from tui_gateway.render import render_message

            if payload.get("status") == "interrupted" and payload.get("text") == "":
                payload["text"] = None
            if handoff is not None:
                payload["text"] = handoff["final_response"]
            if (agent := rust_plan_state(self.session)) is not None and isinstance(payload.get("usage"), dict):
                payload["usage"] = server._get_usage(agent)
            if isinstance(payload.get("text"), str) and (
                    rendered := render_message(payload["text"], self.session.get("cols", 80))):
                payload["rendered"] = rendered
            if receipt is not None and payload.get("status") == "complete":
                payload["persisted_turn"] = receipt
            if failure_status is not None:
                from gateway.warning_notifications import DiagnosticText

                server._agent_status_update(self.sid, "lifecycle", DiagnosticText(failure_status))
            server._emit("message.complete", self.sid, payload)

    def _dispatch_stdout_frame(self, proc, frame, active, failed):
        kind = frame.get("type")
        bridge = self._tool_round
        if kind in ("tool.call", "tool.result", "tool.progress"):
            try:
                if (kind != "tool.call" or bridge is None or bridge.proc is not proc
                        or active.get(self.sid) != bridge.turn_id):
                    raise ValueError("unexpected tool frame")
                bridge.receive(frame, self._reader.size)
            except Exception:
                self._stop_pipe(proc)
            return
        if bridge and bridge.proc is proc:
            stopped_end = kind == "turn.end" and frame.get("interrupted") is True and bridge.stopped
            if (kind == "read_file.policy" or (bridge.pending and not stopped_end and
                    kind in ("turn.end", "context.preflight", "iteration.summary"))):
                self._stop_pipe(proc)
                return
        super()._dispatch_stdout_frame(proc, frame, active, failed)
        pending = self.pending_goal
        if pending is not None and frame.get("type") == "turn.end" and frame.get("request_id") == pending[0]:
            from tui_gateway import server

            self.pending_goal = None
            _, rid, prompt, version = pending
            server._start_rust_goal_followup(rid, self.sid, self.session, prompt, version)

    def _handle_host_frame(self, frame):
        kind = frame.get("type")
        if kind in ("turn.started", "turn.end", "turn.error") and frame.get("sid") != self.sid:
            return
        if kind == "hello":
            self._replacement_ready = self._started_child
        if kind == "turn.started":
            with self.session["history_lock"]:
                turn_id = self.session.get("_compute_host_turn_id")
                if (not turn_id or frame.get("request_id") != turn_id or self.session.get("_closing")
                        or self.session.get("_compute_host_turn_host") is not self):
                    return
                self._event_source = (threading.current_thread(), turn_id)
                info = self.session.pop("_rust_ready_info", None)
                replacement = self._replacement_ready
                self._replacement_ready = False
                self._started_child = True
            if replacement and info is None:
                from tui_gateway import server

                with server._session_profile_runtime_scope(self.session, hydrate_secrets=False):
                    live = server._compute_host_session_info(self.session)
                    info = {**live, "running": False, "turn_started_at": None}
                    self.session.setdefault("_rust_pre_model_info", live)
            if info is not None:
                from tui_gateway import server

                server._emit("session.info", self.sid, info)
            return
        if kind == "rpc":
            if isinstance(message := frame.get("message"), dict):
                self._receive_event(message)
            return
        if kind == "iteration.summary":
            self._prepare_iteration_summary(frame)
            return
        if kind == "context.preflight":
            self._answer_context_preflight(frame)
            return
        if kind == "model.retry":
            self._answer_model_retry(frame)
            return
        if kind != "read_file.policy":
            return super()._handle_host_frame(frame)
        from tui_gateway import server
        from tui_gateway.rust_file_policy import handle_file_policy

        op, path = frame.get("op"), frame.get("path")
        reply = {
            "type": "read_file.policy.ack", "sid": self.sid,
            "turn_id": frame.get("turn_id"), "request_id": frame.get("request_id"), "ok": False,
        }
        with self.session["history_lock"]:
            owns_read = (
                self.session.get("_compute_host_turn_host") is self
                and not (self.session.get("_rust_turn_stage") or {}).get("tool_bridge")
                and self.session.get("running")
                and not self.session.get("_closing")
                and frame.get("sid") == self.sid
                and frame.get("turn_id")
                and frame["turn_id"] == self.session.get("_compute_host_turn_id")
                and self._event_source == (threading.current_thread(), frame["turn_id"])
            )
            if op == "redact":
                permitted = owns_read and self._read_grant == (
                    frame.get("turn_id"), path, frame.get("resolved"), frame.get("identity"))
            else:
                permitted = owns_read and (
                    op == "hints" or (op == "authorize" and not self.session.get("_turn_cancel_requested"))
                )
            if permitted:
                self._read_grant = None
        if permitted:
            try:
                with server._session_profile_runtime_scope(self.session):
                    reply.update(handle_file_policy(self.session, frame))
                if op == "authorize" and reply["ok"]:
                    with self.session["history_lock"]:
                        if (self.session.get("_turn_cancel_requested") or self.session.get("_closing")
                                or self._event_source != (threading.current_thread(), frame["turn_id"])):
                            reply = {"type": "read_file.policy.ack", "sid": self.sid, "ok": False,
                                     "turn_id": frame["turn_id"], "request_id": frame.get("request_id")}
                        else:
                            self._read_grant = (frame["turn_id"], path, reply["resolved"], dict(reply["identity"]))
            except Exception:
                # The request can contain file content. Never put it or an exception
                # derived from it into logs or a public failure event.
                reply["ok"] = False
        self._send_frame(reply)

    def _prepare_iteration_summary(self, frame):
        from tui_gateway.rust_turn_plan import prepare_iteration_summary

        turn_id = frame.get("turn_id")
        reply = {"type": "iteration.summary.ack", "sid": self.sid, "request_id": frame.get("request_id"),
                 "turn_id": turn_id, "ok": False}
        with self.session["history_lock"]:
            owns_turn = (turn_id and frame.get("sid") == self.sid and self.session.get("running")
                         and not self.session.get("_closing") and not self.session.get("_turn_cancel_requested")
                         and self.session.get("_compute_host_turn_host") is self
                         and self.session.get("_compute_host_turn_id") == turn_id
                         and self._event_source == (threading.current_thread(), turn_id)
                         and self._final_event is None)
        if owns_turn:
            try:
                reply.update(body=prepare_iteration_summary(self.session, frame), ok=True)
            except Exception:
                # Request options and transcript text are private to this turn.
                reply["ok"] = False
        self._send_frame(reply)

    def _answer_context_preflight(self, frame):
        from tui_gateway.contracts.compute_host import ContextPreflight
        from tui_gateway.rust_turn_plan import RustTurnConflict

        try:
            check = ContextPreflight.model_validate(frame)
        except ValidationError:
            return  # An invalid request cannot authorize a model call.
        try:
            decision, retry_delay_s = self._prepare_context_preflight(check)
        except RustTurnConflict:
            decision, retry_delay_s = "unavailable", None
        except Exception as exc:
            # Keep the reader alive without exposing private provider diagnostics.
            logger.warning("Rust context preflight failed (%s)", type(exc).__name__)
            decision, retry_delay_s = "unavailable", None
        ack = {
            "type": "context.preflight.ack", "sid": self.sid, "request_id": check.request_id,
            "turn_id": check.turn_id, "decision": decision,
        }
        if retry_delay_s is not None:
            ack["retry_delay_s"] = retry_delay_s
        self._send_frame(ack)

    def _owns_policy_request(self, check):
        with self.session["history_lock"]:
            return (check.sid == self.sid and self.session.get("running")
                         and not self.session.get("_closing") and not self.session.get("_turn_cancel_requested")
                         and self.session.get("_compute_host_turn_host") is self
                         and self.session.get("_compute_host_turn_id") == check.turn_id
                         and self._event_source == (threading.current_thread(), check.turn_id)
                         and self._final_event is None)

    def _answer_model_retry(self, frame):
        from agent.error_classifier import FailoverReason
        from agent.retry_utils import is_zai_coding_overload_error, provider_error_backoff
        from agent.turn_recovery import free_tier_cooldown_ends_turn
        from tui_gateway import server

        check = ModelRetry.model_validate(frame)
        delay = None
        if self._owns_policy_request(check):
            with self.settlement_lock, server._session_profile_runtime_scope(self.session):
                agent = rust_plan_state(self.session)
                error, verdict = self._classify_model_failure(check.failure)
                rate_limited = verdict.reason in (FailoverReason.rate_limit, FailoverReason.upstream_rate_limit)
                if (check.failure.attempts < agent._api_max_retries and verdict.retryable
                        and verdict.reason in (FailoverReason.rate_limit, FailoverReason.upstream_rate_limit,
                                               FailoverReason.overloaded, FailoverReason.server_error, FailoverReason.timeout)
                        and not (rate_limited and free_tier_cooldown_ends_turn(agent, error, self.endpoint))):
                    adaptive = rate_limited or is_zai_coding_overload_error(
                        base_url=self.endpoint, model=agent.model, error=error,
                    )
                    delay, _, _ = provider_error_backoff(
                        error, attempt=check.failure.attempts, base_url=self.endpoint, model=agent.model,
                        adaptive=adaptive,
                    )
        self._send_frame({"type": "model.retry.ack", "sid": self.sid, "turn_id": check.turn_id,
                          "request_id": check.request_id, "retry_delay_s": delay})

    def _prepare_context_preflight(self, check):
        from tui_gateway import server
        from tui_gateway.rust_turn_plan import prepare_context_preflight, prepare_empty_retry

        if not self._owns_policy_request(check):
            return "unavailable", None
        with self.settlement_lock, server._session_profile_runtime_scope(self.session):
            if check.empty_retry:
                return "allow", prepare_empty_retry(self.session, check)
            return prepare_context_preflight(self.session, check), None

    def shutdown(self):
        with self._lock:
            if self._retired:
                return
            self._retired = self._closing = True
        try:
            super().shutdown()
        finally:
            self._fail_pending_turns(reason="shutdown", message="compute host shut down")


def _select_python_host(session, cfg):
    from tui_gateway import server

    server._retire_session_rust_host(session)
    session.pop("_rust_plan_state", None)
    session.pop("_rust_parent_info", None)
    session.pop("_rust_planner_announced", None)
    if session.get("_rust_parent_history"):
        return None  # A previous Python child may still cache a pre-Rust transcript.
    return server._get_compute_host_supervisor(cfg)


def select_host(sid, session, cfg, frame, leases):
    """Prepare the eligible session before launching a child with its provider credential."""
    if cfg.get("compute_host_impl") != "rust":
        return _select_python_host(session, cfg)
    reason = AdmissionReason.SELECTION_ERROR
    try:
        host, reason = _select_rust_host(sid, session, cfg, frame, leases)
        return host
    finally:
        # A refusal, including a startup/lease exception, goes through the same
        # diagnostic boundary as success. Never attach a frame or exception.
        level = logging.WARNING if reason in {
            AdmissionReason.BUILD_UNKNOWN, AdmissionReason.BUILD_MISMATCH, AdmissionReason.SELECTION_ERROR,
        } else logging.INFO
        logger.log(level, "rust_admission reason=%s", reason.value)


def _select_rust_host(sid, session, cfg, frame, leases):
    from agent.process_bootstrap import _get_proxy_for_base_url
    from hermes_constants import get_hermes_home
    from tui_gateway import server
    from tui_gateway.rust_turn_plan import plan_rust_admission, rust_turn_lease

    with session["history_lock"]:
        recover_context = session.pop("_rust_context_recovery_pending", False)
    if recover_context:
        server._retire_session_rust_host(session)
        return None, AdmissionReason.CONTEXT_RECOVERY  # Continue inline for Python compaction.
    if _build_sha() == "unknown":
        return _select_python_host(session, cfg), AdmissionReason.BUILD_UNKNOWN
    if session.get("_compute_host_active") and not server._restore_compute_host_history(session):
        return _select_python_host(session, cfg), AdmissionReason.HISTORY_UNAVAILABLE
    if session.get("_compute_host_active"):
        frame.update(history=list(session["history"]), history_version=session.get("history_version", 0))
    rust_frame = frame.copy()
    prepared = None
    session["_rust_host_preparing"] = True
    try:
        prepared = plan_rust_admission(sid, session, rust_frame)
    finally:
        session.pop("_rust_host_preparing", None)
        if prepared is None or isinstance(prepared, AdmissionReason):
            session.pop("_rust_pre_model_info", None)
            session.pop("_rust_ready_info", None)
    if isinstance(prepared, AdmissionReason):
        return _select_python_host(session, cfg), prepared
    with session["history_lock"]:
        host = session.get("_rust_host")
    plan, env = prepared
    if proxy := _get_proxy_for_base_url(plan["base_url"]):
        env = {**env, "LINA_TURN_MODEL_PROXY": proxy}
    home = str(session.get("profile_home") or get_hermes_home())
    if host and (host.endpoint != plan["base_url"] or host.env != {"HERMES_HOME": home, **env}):
        server._retire_session_rust_host(session)
        host = None
    with session["history_lock"]:
        if session.get("_closing") or session.get("_turn_cancel_requested"):
            return None, AdmissionReason.TURN_UNAVAILABLE
        if host is None:
            host = RustHostSupervisor(sid, session, home=home, credentials=env, endpoint=plan["base_url"], cfg=cfg)
            session["_rust_host"] = host
    try:
        host.start()
    except NativeHostBuildError:
        refusal = AdmissionReason.BUILD_MISMATCH
    else:
        refusal = None
        if plan.get("tool_bridge") and (
            plan["tool_bridge"] != CAPABILITY or not supports_tool_bridge(host._hello)
        ):
            refusal = AdmissionReason.MISSING_CAPABILITY
    # This lease may persist the user row, so acquire it only after hello validates.
    if refusal:
        with session["history_lock"]:
            session.pop("_rust_turn_stage", None)
            session.pop("_rust_pre_model_info", None)
            session.pop("_rust_ready_info", None)
        return _select_python_host(session, cfg), refusal
    leases.enter_context(rust_turn_lease(session, rust_frame))
    if session.get("_rust_plan_state") is not None:
        if (info := session.pop("_rust_parent_info", None)) is not None:
            server._emit("session.info", sid, info)
            session["_parent_agent_announced"] = True
        session["_rust_planner_announced"] = True
    frame.update(rust_frame)
    frame["turn_plan"] = plan
    return host, AdmissionReason.BRIDGED if plan.get("tool_bridge") else AdmissionReason.NATIVE
