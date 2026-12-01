"""Plan native turns from the session's runtime, tool schemas and transcript.

The bridge admits ownership before preparation, holds ``rust_turn_lease`` from
dispatch through persistence, and buffers message.complete until persistence
succeeds. Both entry points run outside history_lock. Per-read policy/redaction
must run in Python under the original session's profile before model egress.
The returned environment is a COMPLETE model environment, never an overlay.
"""

from __future__ import annotations

import contextlib
import copy
import ipaddress
import json
import re
import sys
import threading
import time
from collections.abc import Iterator
from pathlib import Path
from types import SimpleNamespace
from typing import TYPE_CHECKING, Literal
from urllib.parse import urlsplit

from tui_gateway.rust_plan_input import (
    NATIVE_TOOLS, AdmissionReason, admitted_tool_names, bridge_agent_refusal, bridge_websocket, compatible_tool_pin,
)

if TYPE_CHECKING:
    from tui_gateway.contracts.compute_host import ContextPreflight, ContextResponseUsage, JsonObject


_BODY_PARAMS = frozenset({
    "frequency_penalty", "logit_bias", "logprobs", "max_completion_tokens",
    "max_tokens", "parallel_tool_calls", "presence_penalty", "reasoning_effort",
    "response_format", "seed", "service_tier", "stop", "stream_options",
    "temperature", "tool_choice", "top_logprobs", "top_p", "timeout",
    "prompt_cache_key", "prompt_cache_retention",
})
ConversationHeader = Literal[
    "session-id", "x-opencode-session", "x-litellm-session-id", "x-grok-conv-id",
]
_AFFINITY_HEADERS: tuple[ConversationHeader, ...] = (
    "session-id", "x-opencode-session", "x-litellm-session-id", "x-grok-conv-id",
)
# These hooks run inside the Python turn loop. Rust cannot deliver them.
_PYTHON_TURN_HOOKS = (
    "pre_llm_call", "post_llm_call", "transform_llm_output",
    "pre_api_request", "post_api_request", "api_request_error",
    "pre_tool_call", "post_tool_call", "transform_tool_result",
    "on_stream_start", "on_stream_delta", "on_stream_end", "on_interim_message",
    "pre_verify",
)


class RustTurnConflict(RuntimeError):
    """The prepared turn no longer owns the transcript it was built against."""


def rust_plan_state(session: dict):
    return session.get("_rust_plan_state") or session.get("agent")


@contextlib.contextmanager
def _planning_state(sid: str, session: dict):
    from tui_gateway import server
    from tui_gateway.rust_plan_runtime import build_plan_state

    if session.get("agent") is not None:
        session.pop("_rust_plan_state", None)
        yield session["agent"]
        return
    if not session.get("session_key") or session.get("agent_build_started") or not server._await_resume_history(sid, session):
        yield AdmissionReason.RUNTIME_UNAVAILABLE
        return
    with server._session_db(session) as db:
        if db is None:
            yield AdmissionReason.STORE_UNAVAILABLE
            return
        row = db.get_session(session["session_key"])
        if not compatible_tool_pin(row):
            yield AdmissionReason.TOOL_PIN_MISMATCH
            return
        saved_tool_pin = (row or {}).get("tool_names")
        state = session.get("_rust_plan_state")
        if state is None:
            state = build_plan_state(sid, session, db)
            if state is None or isinstance(state, AdmissionReason):
                yield state or AdmissionReason.UNSUPPORTED_RUNTIME
                return
            session["_rust_plan_state"] = state
        names = admitted_tool_names(state.tools)
        if names and names != NATIVE_TOOLS:
            # The lightweight planner has no authorized executor. Attach the same
            # deferred AIAgent that an inline prompt would use for this session.
            session.pop("_rust_plan_state", None)
            if not bridge_websocket(session):
                yield AdmissionReason.BRIDGE_TRANSPORT
                return
            if not compatible_tool_pin(row, names):
                yield AdmissionReason.TOOL_PIN_MISMATCH
                return
            seen = session.get("config_model_seen")
            server._start_agent_build(sid, session)
            if not session.get("agent_build_started") or server._wait_agent_for_prompt(session, sid, sid):
                yield AdmissionReason.RUNTIME_UNAVAILABLE
                return
            agent = session.get("agent")
            # Deferred attachment records today's config for inline turns. A fresh
            # isolated host applies its first config sync in the turn prologue.
            if seen is None:
                session.pop("config_model_seen", None)
            else:
                session["config_model_seen"] = seen
            yield agent if agent and admitted_tool_names(agent.tools) == names else AdmissionReason.TOOL_SURFACE_MISMATCH
            return
        state._session_db = db
        try:
            previous_stage = session.get("_rust_turn_stage")
            yield state
            with session["history_lock"]:
                stage = session.get("_rust_turn_stage")
                if stage is not None and stage is not previous_stage:
                    stage["saved_tool_pin"] = saved_tool_pin
                    stage["pending_tool_pin"] = copy.deepcopy(state.pending_tool_pin)
        finally:
            state._session_db = None


def _agent_refusal(agent) -> AdmissionReason | None:
    """Require the actual OpenAI transport and an eligible tool surface."""
    from agent.context_compressor import ContextCompressor
    from agent.fast_mode import BOUNDED_MODES
    from agent.reasoning_promotion import answer_in_reasoning_capability
    from hermes_cli.plugins import has_hook, has_middleware
    from hermes_cli.plugins_dispatch import stream_held
    from tui_gateway.rust_plan_runtime import RustPlanState

    if isinstance(agent, RustPlanState):
        # A session can enable a Python-managed fast window after its first native turn.
        if agent.service_tier in BOUNDED_MODES:
            return AdmissionReason.UNSUPPORTED_RUNTIME
    else:
        from openai import OpenAI
        from run_agent import AIAgent

        if not isinstance(agent, AIAgent) or not isinstance(agent.client, OpenAI):
            return AdmissionReason.UNSUPPORTED_RUNTIME
    if agent.api_mode != "chat_completions":
        return AdmissionReason.UNSUPPORTED_RUNTIME
    if not admitted_tool_names(agent.tools):
        if "setup_beat" in agent.valid_tool_names:
            return AdmissionReason.BOT_MODE
        return AdmissionReason.UNSUPPORTED_TOOL
    if getattr(agent, "_persist_disabled", False) or getattr(agent, "credential_pool", None):
        return AdmissionReason.UNSUPPORTED_RUNTIME
    if getattr(agent, "_fallback_chain", None):
        return AdmissionReason.FALLBACK_CHAIN
    if (answer_in_reasoning_capability(agent) or getattr(agent, "prefill_messages", None)
            or getattr(agent, "_memory_manager", None)):
        return AdmissionReason.UNSUPPORTED_RUNTIME
    if type(agent.context_compressor) is not ContextCompressor:
        return AdmissionReason.COMPRESSION_POLICY
    # Python captures held transforms before streaming and rewrites before
    # persistence. The Rust host can publish deltas and commit raw output.
    if stream_held() or any(has_hook(name) for name in _PYTHON_TURN_HOOKS):
        return AdmissionReason.PYTHON_HOOK
    if any(has_middleware(name) for name in ("llm_request", "llm_execution", "tool_request", "tool_execution")):
        return AdmissionReason.PYTHON_MIDDLEWARE
    return None


def _model_environment(agent) -> dict[str, str] | None:
    """Export only the hydrated primary runtime credential, with no URL auth."""
    url = urlsplit(str(agent.base_url or ""))
    if not url.hostname or url.username or url.password or url.query or url.fragment:
        return None
    try:
        loopback = ipaddress.ip_address(url.hostname).is_loopback
    except ValueError:
        loopback = False
    if url.scheme != "https" and not (url.scheme == "http" and loopback):
        return None
    client_kwargs = agent._client_kwargs
    # A bearer-only Rust client cannot preserve custom headers/query/TLS/auth.
    if set(client_kwargs) - {"api_key", "base_url", "timeout"}:
        return None
    key = client_kwargs.get("api_key")
    if not isinstance(key, str) or not key or "\r" in key or "\n" in key:
        return None
    if key != agent.api_key or str(client_kwargs.get("base_url")) != str(agent.base_url):
        return None
    return {"OPENAI_API_KEY": key}


def _prepare_input(sid: str, session: dict, text: str, agent):
    """Run the production TUI prologue and release its thread-local scopes."""
    from tui_gateway import server
    from tui_gateway.rust_plan_input import prepare_plan_input

    if session.get("_rust_plan_state") is agent:
        return prepare_plan_input(
            sid, session, agent, text, before_prepare=lambda: _stage_plan_info(sid, session, agent))
    state = server._TurnRun(
        agent=session["agent"], one_turn_restore=None, terminal_callback=None,
        receipt_committed=False)
    try:
        prepared = server._prepare_turn_input(sid, session, state, text, [])
        if prepared is None:
            return None
        prompt, run_message, _, _ = prepared
        return (
            state.agent, prompt, run_message,
            copy.deepcopy(state.history), state.history_version,
        )
    finally:
        server._release_turn_scopes(sid, session, state)
        if state.scopes.home is not None:
            server.reset_hermes_home_override(state.scopes.home)


def _refresh_request_prompt(session, agent, history):
    if session.get("_rust_plan_state") is agent:
        agent.refresh_plan_prompt(history)
        return
    names = admitted_tool_names(agent.tools)
    if names and names != NATIVE_TOOLS:
        from tui_gateway.rust_plan_prompt import refresh_prompt_and_tools

        refresh_prompt_and_tools(agent, history)
        return
    from agent.conversation_loop import _restore_or_build_system_prompt
    from agent.prompt_refresh import refresh_warm_prompt

    refresh_warm_prompt(agent, None, history)
    if agent._cached_system_prompt is None:
        _restore_or_build_system_prompt(agent, None, history)


def prepare_rust_turn(sid: str, session: dict, frame: dict) -> tuple[dict, dict[str, str]] | None:
    result = plan_rust_admission(sid, session, frame)
    return None if isinstance(result, AdmissionReason) else result


def plan_rust_admission(sid: str, session: dict, frame: dict) -> tuple[dict, dict[str, str]] | AdmissionReason:
    """Return the real assembled request and minimal auth, or refuse this route.

    Caller owns the admitted running slot and supplies a server-built turn.start,
    never raw client route fields. No model call is made here. ``frame`` is
    rewritten only after eligibility succeeds: its history/text become the real
    API projection while the original durable user row stays staged in Python.
    The bridge must install the Python per-read policy callback before dispatch.
    """
    from hermes_platform.host.facts import os_family

    if os_family() != "linux" or not Path("/proc/self/fd").is_dir():
        return AdmissionReason.UNSUPPORTED_PLATFORM

    from tui_gateway import server

    if not session.get("running") or session.get("_closing") or session.get("_turn_cancel_requested"):
        return AdmissionReason.TURN_UNAVAILABLE
    if session.get("pending_model_switch"):
        return AdmissionReason.MODEL_SWITCH
    if (frame.get("attached_images") or session.get("attached_images")
            or not isinstance(frame.get("text"), str) or "@" in frame["text"]):
        return AdmissionReason.UNSUPPORTED_INPUT
    if session.get("seeded") and not session.get("_branch_seed_persisted"):
        return AdmissionReason.HISTORY_UNAVAILABLE
    if session.get("session_key") and server._active_goal_manager(session) is not None:
        return AdmissionReason.ACTIVE_GOAL
    with server._session_profile_runtime_scope(session), _planning_state(sid, session) as agent:
        if isinstance(agent, AdmissionReason):
            return agent
        if refusal := _agent_refusal(agent):
            return refusal
        surface = admitted_tool_names(agent.tools)
        if surface != agent.valid_tool_names:
            return AdmissionReason.TOOL_SURFACE_MISMATCH
        if surface != NATIVE_TOOLS and (refusal := bridge_agent_refusal(session, agent, surface)):
            return refusal
        with session["history_lock"]:
            if frame.get("history_version", 0) != int(session.get("history_version", 0)):
                return AdmissionReason.HISTORY_CHANGED
        # Like ComputeHost._run_real_turn, create the owning row before the
        # prologue: a model-sync marker is already a durable transcript write.
        if not server._ensure_session_db_row(session):
            return AdmissionReason.STORE_UNAVAILABLE
        prepared = _prepare_input(sid, session, frame["text"], agent)
        if prepared is None:
            return AdmissionReason.RUNTIME_UNAVAILABLE
        if isinstance(prepared, AdmissionReason):
            return prepared
        return _assemble_prepared_plan(session, frame, prepared, surface)


def _assemble_local_request(session, frame, prepared, key):
    from agent.chat_completion_helpers import build_api_kwargs
    from agent.opencode_affinity import resolve_affinity_key
    from agent.turn_context import (
        _merge_gateway_notes, compose_user_api_content, stage_date_note, stage_skills_index_note,
    )
    from agent.turn_request_assembly import assemble_api_request
    from tools.environments.local import LocalEnvironment
    from tools.file_tools import _get_file_ops
    from tui_gateway import server

    agent, prompt, run_message, history, _ = prepared
    # This resolves the actual per-task backend, including overrides and
    # refusal scopes. A host-path-capable remote backend is still ineligible.
    tokens = server._set_session_context(key, cwd=server._session_cwd(session))
    try:
        file_ops = _get_file_ops(key)
        if type(file_ops.env) is not LocalEnvironment:
            return AdmissionReason.UNSUPPORTED_BACKEND
        _refresh_request_prompt(session, agent, history)
        # Both a restored pin and a between-turn rebuild can widen the surface.
        if refusal := _agent_refusal(agent):
            return refusal
        agent._current_turn_timestamp = time.time()
        user = {"role": "user", "content": run_message}
        messages = [*copy.deepcopy(history), user]
        stage_skills_index_note(agent, agent._cached_system_prompt, messages)
        stage_date_note(agent, messages)
        plugin_context = _merge_gateway_notes(agent, messages, len(history), "")
        user_api_content = compose_user_api_content(run_message, "", plugin_context)
        if user_api_content is None and run_message != prompt:
            user_api_content = run_message
        # Python repairs adjacent user rows before substituting historical
        # api_content. Work on the request copy to preserve the lease snapshot.
        agent._repair_message_sequence(messages)
        assembled = assemble_api_request(
            agent, messages=messages, current_turn_user_idx=len(messages) - 1,
            _ext_prefetch_cache="", _plugin_user_context=plugin_context,
            moa_config=None, active_system_prompt=agent._cached_system_prompt,
            original_user_message=frame["text"], pending_moa_prepared_request=None,
            request_logger=server.logger)
        if agent.context_compressor.should_compress(assembled.request_pressure_tokens):
            return AdmissionReason.CONTEXT_PRESSURE
        kwargs = build_api_kwargs(agent, assembled.api_messages, assembled.tools_for_api)
        affinity_key = resolve_affinity_key(agent.session_id)
    finally:
        server._clear_session_context(tokens)
    return kwargs, affinity_key, user_api_content


def _stream_read_params(agent, kwargs, stream):
    """The turn host recomputes the read timeout for each model request from this policy."""
    if not stream:
        return {}
    from agent.chat_completion_stream_timeouts import stream_read_limits
    from agent.image_token_cost import current_image_token_cost

    steps = stream_read_limits(agent, kwargs)
    if any(not seconds < 2**64 for _, seconds in steps):
        return AdmissionReason.UNSUPPORTED_REQUEST  # Outside the native Duration range.
    return {"stream_read_timeout": {
        "steps": [list(step) for step in steps], "image_tokens": current_image_token_cost(),
    }}


def _assemble_prepared_plan(session, frame, prepared, surface):
    from agent.gemini_native_adapter import is_native_gemini_base_url
    from agent.turn_api_call import _should_stream
    from tui_gateway import server

    agent, prompt, _, history, version = prepared
    if refusal := _agent_refusal(agent):
        return refusal
    env = _model_environment(agent)
    if env is None:
        return AdmissionReason.UNSUPPORTED_RUNTIME
    key = str(session.get("session_key") or "")
    if not key or str(agent.session_id) != key or frame.get("session_key") != key:
        return AdmissionReason.SESSION_MISMATCH
    if (agent._session_db is None
            or Path(agent._session_db.db_path).resolve().parent != server._session_home(session).resolve()):
        return AdmissionReason.SESSION_MISMATCH
    request = _assemble_local_request(session, frame, prepared, key)
    if isinstance(request, AdmissionReason):
        return request
    kwargs, affinity_key, user_api_content = request
    stream = _should_stream(agent)
    stream_params = _stream_read_params(agent, kwargs, stream)
    if isinstance(stream_params, AdmissionReason):
        return stream_params
    wire = kwargs.pop("messages")
    model = kwargs.pop("model")
    tools = kwargs.pop("tools", [])
    names = admitted_tool_names(tools)
    if names != surface or names != admitted_tool_names(agent.tools) or names != agent.valid_tool_names:
        return AdmissionReason.TOOL_SURFACE_MISMATCH
    if not compatible_tool_pin(agent._session_db.get_session(key), names):
        return AdmissionReason.TOOL_PIN_MISMATCH
    bridge = names != NATIVE_TOOLS
    if bridge and (agent is not session.get("agent")
                   or any(not isinstance(row.get("content"), (str, type(None))) for row in wire)):
        return AdmissionReason.UNSUPPORTED_INPUT
    kwargs.pop("stream", None)
    if (stream and not is_native_gemini_base_url(agent.base_url)
            and not getattr(agent, "_stream_options_unsupported", False)):
        kwargs["stream_options"] = {"include_usage": True}
    headers = kwargs.pop("extra_headers", {})
    session_affinity: dict[ConversationHeader, str] = {
        name: affinity_key for name in _AFFINITY_HEADERS if name in headers
    }
    if (headers != session_affinity or (headers and not affinity_key)
            or "\r" in affinity_key or "\n" in affinity_key
            or (headers and (len(affinity_key) > 128 or not affinity_key.isascii()
                            or not all(c.isalnum() or c in "._:-" for c in affinity_key)))
            or set(kwargs) - _BODY_PARAMS):
        return AdmissionReason.UNSUPPORTED_REQUEST
    if session_affinity:
        kwargs["session_affinity"] = session_affinity
    kwargs.update(stream_params)
    if (not wire or wire[0].get("role") != "system"
            or not isinstance(wire[0].get("content"), str)
            or wire[-1].get("role") != "user"
            or not isinstance(wire[-1].get("content"), str)):
        return AdmissionReason.UNSUPPORTED_REQUEST
    plan = {
        "system": wire[0]["content"], "tools": tools, "model": model,
        "base_url": str(agent.base_url), "params": kwargs, "stream": bool(stream),
        "max_iterations": agent.max_iterations,
        "api_max_retries": min(agent._api_max_retries, sys.maxsize),
        "read_file_hints": agent._subdirectory_hints.enabled,
    }
    if bridge:
        plan["tool_bridge"] = "tool_bridge.v1"
        pad, carriers = agent._reasoning_replay_route()
        plan["reasoning_replay"] = {"content": "reasoning_content" in carriers, "alias": "reasoning" in carriers,
                                    "details": "reasoning_details" in carriers, "pad": pad}
    # Reject non-JSON provider extensions before anything crosses the pipe.
    try:
        encoded = json.dumps(plan, allow_nan=False)
    except (TypeError, ValueError):
        return AdmissionReason.UNSUPPORTED_REQUEST
    if env["OPENAI_API_KEY"] in encoded:
        return AdmissionReason.UNSUPPORTED_REQUEST
    with session["history_lock"]:
        if (session.get("history_version", 0) != version
                or session.get("session_key") != key or session.get("_closing")):
            return AdmissionReason.HISTORY_CHANGED
        session["_rust_turn_stage"] = {
            "session_key": key, "history_version": version, "history": history,
            "compression_count": getattr(agent.context_compressor, "compression_count", None),
            "text": prompt, "api_text": wire[-1]["content"],
            "user_api_content": user_api_content,
            "request_id": frame.get("request_id"), "turn_id": frame.get("turn_id"),
            "display_kind": frame.get("display_kind"),
            "display_metadata": copy.deepcopy(frame.get("display_metadata")),
            "context_system": plan["system"],
            "wire_history": copy.deepcopy(wire[1:-1]),
            "session_affinity": session_affinity,
            "tool_bridge": bridge, "tool_names": names,
        }
        frame["history"] = wire[1:-1]
        frame["history_version"] = version
        frame["text"] = wire[-1]["content"]
        frame["cwd"] = str(server._session_cwd(session))
        frame["terminal_backend"] = "local"
    return plan, env


def _stage_plan_info(sid: str, session: dict, state) -> None:
    from tui_gateway import server

    if session.get("_rust_planner_announced"):
        return
    initial = {**session, "agent": state, "running": False, "inflight_turn": None, "_compute_host_active": False}
    initial.pop("_metadata_mirror", None)
    session["_rust_ready_info"] = server._session_info(state, initial)
    if not session.get("_parent_agent_announced"):
        info = server._session_info(state, {**session, "agent": state, "_compute_host_active": True},
                                    announce_agent_capabilities=True)
        if warning := server._probe_config_health(server._load_cfg()):
            info["config_warning"] = warning
        session["_rust_parent_info"] = info


@contextlib.contextmanager
def rust_turn_lease(session: dict, frame: dict) -> Iterator[None]:
    from tui_gateway import server

    state = session.get("_rust_plan_state")
    if state is None:
        with _durable_lease(session, frame):
            yield
        return
    # A profile handle is borrowed for this dispatch, including settlement on
    # the supervisor thread. No profile ContextVar is carried across the yield.
    with server._session_db(session) as db:
        if db is None:
            raise RustTurnConflict("session store unavailable")
        state._session_db = db
        try:
            with _durable_lease(session, frame):
                yield
        finally:
            state._session_db = None


@contextlib.contextmanager
def _durable_lease(session: dict, frame: dict) -> Iterator[None]:
    """Hold the production durable lease after eligibility, through final commit.

    Enter/exit may happen on different threads. All profile tokens are reset
    BEFORE yielding; the lease's refresh threads carry their own context.
    Parent retains this manager and exits it exactly once on success, dispatch
    failure, cancellation, or process death, before normal completion handling.
    """
    from agent.turn_facade_lease import admit_durable_turn_lease
    from agent.conversation_loop import _persist_system_prompt
    from tui_gateway import server

    agent = rust_plan_state(session)
    with server._session_profile_runtime_scope(session, hydrate_secrets=False):
        if not server._ensure_session_db_row(session):
            raise RustTurnConflict("session store unavailable")
        with server._session_db(session) as db:
            if db is None or db.get_session(session["session_key"]) is None:
                raise RustTurnConflict("Rust turns require a durable session store")
            server._reopen_if_finalized(db, session["session_key"])
        admission = admit_durable_turn_lease(
            agent, session_id=session["session_key"],
            relay_turn_id=str(frame.get("turn_id") or frame["request_id"]),
            task_context={"platform": agent.platform, "session_id": session["session_key"]},
            conversation_history=copy.deepcopy(session.get("history", [])))
    lease = admission.lease
    if lease is None:
        raise RustTurnConflict("durable turn lease unavailable")
    try:
        stage = session.get("_rust_turn_stage")
        if (not stage or admission.conversation_history != stage["history"]
                or agent.session_id != stage["session_key"]):
            raise RustTurnConflict("transcript changed during lease admission")
        with server._session_profile_runtime_scope(session, hydrate_secrets=False):
            # A first prompt can be built while the draft has no row. Publish
            # its frozen prompt/tool pin only after durable ownership.
            planned = session.get("_rust_plan_state") is agent
            pending = None
            names = stage["tool_names"]
            if (not compatible_tool_pin(agent._session_db.get_session(agent.session_id), names)
                    or admitted_tool_names(agent.tools) != names or agent.valid_tool_names != names):
                raise RustTurnConflict("tool set changed during lease admission")
            if planned:
                row = agent._session_db.get_session(agent.session_id)
                if row is None or row.get("tool_names") != stage["saved_tool_pin"]:
                    raise RustTurnConflict("tool pin changed during lease admission")
                pending = stage["pending_tool_pin"]
                if pending != agent.pending_tool_pin or (pending is not None and pending.get("tools") != agent.tools):
                    raise RustTurnConflict("planned tool pin changed during lease admission")
            _persist_system_prompt(
                agent, "Rust turn system prompt persist failed (session=%s): %s",
                persist_tools=not planned)
            if pending is not None:
                agent._session_db.update_session_tool_names(agent.session_id, pending)
                if agent.pending_tool_pin == pending:
                    agent.pending_tool_pin = None
            lease.start()
        with session["history_lock"]:
            user = _accepted_rust_user(session, stage)
            _append_rust_rows(session, stage, [user])
            stage["rows"] = [user]
            if stage.get("tool_bridge"):
                stage["tool_lease"] = lease
            # A send failure can fall back to the Python runner. Its existing
            # adoption path must reuse this committed send rather than append it.
            session["_submit_user_row"] = user
            _adopt_rust_snapshot(session, stage["history"] + [user])
        yield
    finally:
        lease.stop_refresher()
        lease.join_threads()
        lease.release()
        if stage and stage.get("retire_agent"):
            with session["history_lock"]:
                planned = session.get("_rust_plan_state") is agent
                if planned:
                    session.pop("_rust_plan_state")
                    session.pop("_rust_planner_announced", None)
                    session.pop("config_model_seen", None)
                elif session.get("agent") is agent:
                    session["agent"] = None
                    session["agent_ready"] = threading.Event()
                    session.pop("agent_build_started", None)
                    session.pop("agent_error", None)
                    session.pop("config_model_seen", None)
            if not planned:
                agent._end_session_on_close = False
                with server._session_profile_runtime_scope(session, hydrate_secrets=False):
                    agent.close()


def _accepted_rust_user(session: dict, stage: dict) -> dict:
    """Reuse the parent's trusted send row, with its durable identity intact."""
    from agent.context_compressor import _DB_PERSISTED_MARKER
    from tui_gateway import server

    staged = session.get("_submit_user_row")
    if isinstance(staged, dict) and staged.get("content") == stage["text"]:
        if server._submit_row_owner_key(staged, session) != stage["session_key"]:
            raise RustTurnConflict("submitted row belongs to another session")
        user = copy.deepcopy(staged)
    else:
        user = {"role": "user", "content": stage["text"]}
    if stage["user_api_content"] is not None:
        user["api_content"] = stage["user_api_content"]
    if stage["display_kind"]:
        user["display_kind"] = stage["display_kind"]
    if stage["display_metadata"]:
        user["display_metadata"] = stage["display_metadata"]
    if user.get(_DB_PERSISTED_MARKER) and any(
        user.get(key) != staged.get(key)
        for key in ("content", "api_content", "display_kind", "display_metadata")
    ):
        # The public append rewrites the addressed row under the same lease
        # guard and refreshes its canonical snapshot after adding API notes.
        user.pop(_DB_PERSISTED_MARKER)
    return user


def _append_rust_rows(session: dict, stage: dict, rows: list[dict]) -> None:
    """Use the store's public atomic append and canonical identity handoff."""
    from agent.context_compressor import _DB_PERSISTED_MARKER
    from agent.transcript_repair import sync_flushed_message_markers
    from tui_gateway import server

    agent = rust_plan_state(session)
    holder = getattr(agent, "_active_session_turn_lease_holder", None)
    if not holder:
        raise RustTurnConflict("Rust transcript has no durable turn lease")
    pending = [row for row in rows if not row.get(_DB_PERSISTED_MARKER)]
    if not pending:
        return
    with server._session_profile_runtime_scope(session, hydrate_secrets=False):
        with server._session_db(session) as db:
            if db is None or db.get_session(stage["session_key"]) is None:
                raise RustTurnConflict("session row missing at persistence")
            db.append_messages_batch(
                stage["session_key"], pending, turn_lease_holder=holder,
                turn_lease_ttl_seconds=agent._active_session_turn_lease_ttl_seconds)
    sync_flushed_message_markers(pending, pending)


def _adopt_rust_snapshot(session: dict, messages: list[dict]) -> None:
    """Keep teardown's agent snapshot on the same committed rows as the parent."""
    from agent.context_compressor import _DB_PERSISTED_MARKER
    from agent.session_persistence import _persist_lock

    agent = rust_plan_state(session)
    with _persist_lock(agent):
        agent._session_messages = messages
        watermark = next(
            (index for index, row in enumerate(messages) if not row.get(_DB_PERSISTED_MARKER)),
            len(messages))
        agent._last_flushed_db_idx = watermark
        agent._db_flush_scan_prefix = messages[:watermark]
        agent._flushed_db_message_ids = set()


def _rust_suffix(stage: dict, frame: dict) -> list[dict]:
    """Parse the full terminal transcript and retain the admitted user identity."""
    messages = frame.get("messages")
    prefix = stage["wire_history"]
    if messages is None and frame.get("type") == "turn.error":
        return copy.deepcopy(stage["rows"])
    if (not isinstance(messages, list) or messages[:len(prefix)] != prefix
            or len(messages) <= len(prefix)):
        raise RustTurnConflict("completion changed the prepared history prefix")
    wire_rows = copy.deepcopy(messages[len(prefix):])
    if wire_rows[0] != {"role": "user", "content": stage["api_text"]}:
        raise RustTurnConflict("completion must contain only the new turn suffix")
    for row in wire_rows:
        if not isinstance(row, dict) or set(row) - {
            "role", "content", "tool_calls", "tool_call_id", "tool_name",
            "reasoning", "reasoning_content", "reasoning_details", "finish_reason",
        }:
            raise RustTurnConflict("unsupported Rust transcript fields")
        if row.get("role") not in {"user", "assistant", "tool"}:
            raise RustTurnConflict("unsupported Rust transcript role")
    if any(row.get("role") == "user" for row in wire_rows[1:]):
        raise RustTurnConflict("completion contains additional user turns")
    if stage.get("tool_bridge"):
        committed = stage["rows"]
        if len(wire_rows) < len(committed) and not (
            stage.get("bridge_stopped") and frame.get("type") == "turn.end" and frame.get("interrupted") is True
        ):
            raise RustTurnConflict("missing committed tool round")
        for stored, wire in zip(committed[1:], wire_rows[1:]):
            if stored["role"] == "tool":
                expected = {"role": "tool", "tool_name": stored.get("name") or stored.get("tool_name"),
                            "tool_call_id": stored["tool_call_id"], "content": stored["content"]}
            else:
                expected = {"role": "assistant", "content": stored.get("content") or "",
                            "finish_reason": stored["finish_reason"],
                            "tool_calls": [{k: call[k] for k in ("type", "id", "function")}
                                           for call in stored["tool_calls"]]}
                for field in ("reasoning", "reasoning_content", "reasoning_details"):
                    if stored.get(field) is not None:
                        expected[field] = stored[field]
            if expected != wire:
                raise RustTurnConflict("completion changed a committed tool round")
        tail = wire_rows[len(committed):]
        if len(tail) > 1 or any(r["role"] != "assistant" or "tool_calls" in r for r in tail):
            raise RustTurnConflict("unexpected bridge completion tail")
        return copy.deepcopy(committed) + tail
    return copy.deepcopy(stage["rows"]) + wire_rows[1:]


def _rust_terminal_status(frame: dict, rows: list[dict], *, bridge_stopped: bool) -> str:
    """Validate terminal semantics before appending any child-provided rows."""
    status = frame.get("status")
    if frame.get("type") == "turn.error":
        status = "error"
        # SIGKILL cannot run the Python child's finalizer. Its committed send
        # stays open; the bridge must use cold persisted-history recovery on
        # resubmission rather than invent a terminal transcript here.
        if frame.get("reason") == "crash":
            return status
    if frame.get("interrupted"):
        status = "interrupted"
    if status is None:
        status = "complete" if rows[-1].get("role") == "assistant" and not rows[-1].get("tool_calls") else "error"
    if status not in {"complete", "error", "interrupted"}:
        raise RustTurnConflict("invalid Rust terminal status")
    if status == "complete":
        if frame.get("empty_response_exhausted") == "reasoning" and rows[-1].get("role") in {
            "user", "tool",
        }:
            return status
        if rows[-1].get("role") != "assistant" or rows[-1].get("tool_calls"):
            raise RustTurnConflict("successful Rust turn has no final assistant row")
        return status
    if rows[-1].get("tool_calls") and not (bridge_stopped and status == "interrupted"):
        raise RustTurnConflict("terminal transcript is missing actual tool results")
    return status


def _record_context_response_usage(
    agent, stage: dict, sample: ContextResponseUsage, messages: list[JsonObject],
) -> tuple[int, int]:
    """Settle a validated response through the same accounting as an inline turn."""
    from agent.turn_usage import record_response_usage

    api_call_count = stage.get("context_api_calls", 0) + 1
    stage["context_api_calls"] = api_call_count
    stage["context_response_count"] = sample.priced_prefix_count
    record_response_usage(
        agent, SimpleNamespace(usage=sample.usage), messages=messages[:sample.priced_prefix_count],
        api_call_count=api_call_count, api_duration=sample.api_duration_s,
        compression_attempts=0, max_compression_attempts=getattr(agent, "max_compression_attempts", 3),
        deferred_costs=stage.setdefault("pending_usage_costs", []),
    )
    if not sample.usage:
        return 0, 0
    usage = agent._last_turn_usage
    return usage["prompt_tokens"], usage["completion_tokens"]


def prepare_empty_retry(session: dict, check: ContextPreflight) -> float | None:
    """Account for another response on the existing prefix and apply Python's retry guard."""
    from agent.empty_response_guard import deterministic_empty, empty_retry_budget, record_empty_attempt
    from agent.retry_utils import jittered_backoff

    with session["history_lock"]:
        stage = session.get("_rust_turn_stage")
        if not stage or stage["turn_id"] != check.turn_id or "rows" not in stage:
            raise RustTurnConflict("empty response has no admitted turn")
        _rust_suffix(stage, {"messages": check.messages})
        count = stage.get("context_message_count", len(stage["wire_history"]) + 1)
        if (check.summary or check.priced_prefix_count != count or len(check.messages) != count
                or check.response_index != stage.get("context_api_calls", 0) + 1):
            raise RustTurnConflict("empty response has an invalid priced prefix or attempt index")
        agent = rust_plan_state(session)

    _record_context_response_usage(agent, stage, check, check.messages)
    if (attempt := check.empty_attempt) is None:
        return 0.0
    response = SimpleNamespace(usage=check.usage)
    agent._empty_content_retries = attempt.retry_count
    record_empty_attempt(agent, finish_reason=attempt.finish_reason, response=response,
                         observed_generation=attempt.observed_generation)
    if attempt.retry_count < empty_retry_budget(agent, response) and not deterministic_empty(agent):
        return jittered_backoff(attempt.retry_count + 1, base_delay=5.0, max_delay=60.0)
    return None


def prepare_context_preflight(session: dict, check: ContextPreflight) -> Literal["allow", "pressure", "unavailable"]:
    """Apply Python's pressure policy to the native worker's next logical request."""
    from agent.context_compressor import MAX_ITERATIONS_SUMMARY_REQUEST
    from agent.conversation_compression import ensure_compression_feasibility_checked
    from agent.conversation_loop import _midturn_request_pressure_tokens, _pressure_with_real_floor
    from agent.model_metadata import MINIMUM_CONTEXT_LENGTH, estimate_messages_tokens_rough
    from agent.turn_context import _agent_stale_thinking_on_wire
    from agent.usage_anchor import anchored_context_tokens, capture_usage_anchor

    with session["history_lock"]:
        stage = session.get("_rust_turn_stage")
        if not stage or stage["turn_id"] != check.turn_id or "rows" not in stage:
            raise RustTurnConflict("context preflight has no admitted turn")
        if not session.get("running") or session.get("_closing") or session.get("_turn_cancel_requested"):
            return "unavailable"
        _rust_suffix(stage, {"messages": check.messages})
        count = check.priced_prefix_count
        expected_count = stage.get("context_message_count", len(stage["wire_history"]) + 1)
        if ((check.response_index is not None and check.response_index != stage.get("context_api_calls", 0) + 1)
                or count != expected_count or count >= len(check.messages)
                or check.messages[count].get("role") != "assistant"
                or not check.messages[count].get("tool_calls")
                or check.messages[-1].get("role") != "tool"):
            raise RustTurnConflict("context preflight has no completed model and tool round")
        system = stage["context_system"]
        agent = rust_plan_state(session)
        stage["context_message_count"] = len(check.messages)

    # The supervisor serializes this sample with terminal settlement.
    prompt_tokens, completion_tokens = _record_context_response_usage(agent, stage, check, check.messages)
    with session["history_lock"]:
        anchor = (capture_usage_anchor(prompt_tokens, completion_tokens, check.messages[:count])
                  or stage.get("context_anchor"))
        stage["context_anchor"] = anchor

    decision: Literal["allow", "pressure", "unavailable"] = "allow"
    if agent.compression_enabled and getattr(agent, "max_compression_attempts", 3) > 0:
        messages = check.messages
        if check.summary:
            messages = [*messages, {"role": "user", "content": MAX_ITERATIONS_SUMMARY_REQUEST}]
        compressor = agent.context_compressor
        pressure = anchored_context_tokens(messages, anchor or getattr(agent, "_usage_anchor", None))
        anchored = pressure is not None
        if not anchored:
            api_messages = [{"role": "system", "content": system}, *messages]
            rough = estimate_messages_tokens_rough(
                api_messages, charge_stale_thinking=_agent_stale_thinking_on_wire(agent))
            pressure = _pressure_with_real_floor(
                compressor, _midturn_request_pressure_tokens(agent, api_messages, system, rough))
        lightweight = session.get("_rust_plan_state") is agent
        if not lightweight:
            ensure_compression_feasibility_checked(agent, pressure)

        def needs_compression(policy) -> bool:
            defer = not anchored and policy.should_defer_preflight_to_real_usage(pressure)
            return not defer and policy.should_compress(pressure)

        if needs_compression(compressor):
            decision = "pressure"
        elif (lightweight and not getattr(agent, "_compression_feasibility_checked", False)
              and pressure >= MINIMUM_CONTEXT_LENGTH and compressor.threshold_tokens > MINIMUM_CONTEXT_LENGTH):
            # Feasibility can only lower the trigger, down to this minimum. If even that
            # trigger allows the request, every possible auxiliary window agrees.
            lowest = copy.copy(compressor)
            lowest.threshold_tokens = MINIMUM_CONTEXT_LENGTH
            if needs_compression(lowest):
                decision = "unavailable"

    with session["history_lock"]:
        if (session.get("_rust_turn_stage") is not stage or not session.get("running")
                or session.get("_closing") or session.get("_turn_cancel_requested")):
            return "unavailable"
    return decision


def _pending_context_response(stage: dict, frame: dict) -> ContextResponseUsage | None:
    """Validate the terminal sample before persistence and discard a counted response."""
    from tui_gateway.contracts.compute_host import ContextResponseUsage

    if (raw := frame.get("context_response")) is None:
        return None
    response = ContextResponseUsage.model_validate(raw)
    count = response.priced_prefix_count
    if count > len(frame.get("messages") or ()):
        raise RustTurnConflict("terminal context response has an invalid priced prefix")
    if response.response_index is not None:
        recorded = stage.get("context_api_calls", 0)
        if response.response_index == recorded and count == stage.get("context_response_count"):
            return None
        if response.response_index != recorded + 1:
            raise RustTurnConflict("terminal context response has an invalid attempt index")
    elif count == stage.get("context_response_count"):
        return None
    if count != stage.get("context_message_count", len(stage["wire_history"]) + 1):
        raise RustTurnConflict("terminal context response has an invalid priced prefix")
    return response


def _stage_context_recovery(session: dict, stage: dict, history: list[dict]) -> None:
    """Carry the provider's last priced boundary into the next Python turn."""
    from agent.usage_anchor import capture_usage_anchor, set_usage_anchor
    from tui_gateway import server

    session["_rust_context_recovery_pending"] = True
    anchor = stage.get("context_anchor")
    if not anchor:
        return
    appended = anchor["base_count"] - len(stage["wire_history"]) - 1
    if appended < 0:
        return
    priced_count = len(stage["history"]) + 1 + appended
    if priced_count <= len(history):
        rebased = capture_usage_anchor(anchor["prompt_tokens"], anchor["completion_tokens"], history[:priced_count])
        with server._session_profile_runtime_scope(session, hydrate_secrets=False):
            set_usage_anchor(rust_plan_state(session), rebased)


def prepare_iteration_summary(session: dict, frame: dict) -> dict:
    """Build the summary from the original stored history, using the Python send projection."""
    from agent.agent_runtime_helpers import repair_message_sequence
    from agent.chat_completion_helpers import _iteration_summary_api_messages
    from agent.context_compressor import MAX_ITERATIONS_SUMMARY_REQUEST
    from agent.message_sanitization import sanitize_outbound_kwargs
    from tui_gateway import server

    with session["history_lock"]:
        stage = session["_rust_turn_stage"]
        agent = rust_plan_state(session)
        rows = _rust_suffix(stage, frame)
        attempts = stage.get("context_api_calls", 0)
        message_count = len(frame["messages"])
        # An empty retry spends an iteration without appending rows. Its priced
        # prefix covers the whole transcript, even if an earlier tool row ends it.
        if (stage["turn_id"] != frame["turn_id"] or "summary_rows" in stage
                or attempts != agent.max_iterations or rows[-1]["role"] != "tool"
                or message_count != stage.get("context_message_count")
                or message_count == stage.get("context_response_count")):
            raise RustTurnConflict("summary does not follow the admitted iteration budget")
        stage["summary_rows"] = rows
        messages = copy.deepcopy([*stage["history"], *rows])
    with server._session_profile_runtime_scope(session):
        # Python repairs the live transcript before each ordinary request. In
        # particular, folding a model-switch marker into the user turn retires
        # its API sidecar. Preserve the separate durable rows for settlement.
        repair_message_sequence(agent, messages)
        messages.append({"role": "user", "content": MAX_ITERATIONS_SUMMARY_REQUEST})
        agent._emit_diagnostic_status(
            f"⚠️ Iteration budget exhausted ({attempts}/{agent.max_iterations}) — asking model to summarise")
        body = agent._build_api_kwargs(_iteration_summary_api_messages(agent, messages))
        sanitize_outbound_kwargs(agent, body)
        if (body.pop("extra_headers", {}) != stage["session_affinity"] or body.get("model") != agent.model
                or set(body) - _BODY_PARAMS - {"model", "tools", "messages"}
                or agent.api_key in json.dumps(body, allow_nan=False)):
            raise RustTurnConflict("unsupported iteration summary options")
        return body


def _finish_iteration_summary(session: dict, stage: dict, frame: dict, rows: list[dict]) -> None:
    """Only the parent appends the runtime nudge. Child frames cannot introduce user rows."""
    from agent.chat_completion_helpers import _EMPTY_SUMMARY_RESPONSE
    from agent.context_compressor import MAX_ITERATIONS_SUMMARY_REQUEST
    from agent.message_metadata import append_message
    from agent.turn_failure_copy import site_copy
    from agent.turn_finalizer import _explain_abnormal_exit, apply_llm_output_transform
    from tui_gateway import server

    if (frame.get("max_iterations_reached") is not True or rows != stage.get("summary_rows")
            or frame.get("status") != "complete" or frame.get("interrupted")):
        raise RustTurnConflict("invalid iteration summary completion")
    agent = rust_plan_state(session)
    with server._session_profile_runtime_scope(session, hydrate_secrets=False):
        match frame.get("summary_outcome"):
            case "success" if isinstance(frame.get("text"), str) and frame["text"].strip():
                text = frame["text"]
                if "<think>" in text:
                    text = re.sub(r"<think>.*?</think>\s*", "", text, flags=re.DOTALL).strip() or _EMPTY_SUMMARY_RESPONSE
            case "empty":
                text = _EMPTY_SUMMARY_RESPONSE
            case "error":
                text = site_copy("max_iterations_no_summary", limit=agent.max_iterations)
            case _:
                raise RustTurnConflict("unexpected iteration summary outcome")
        text, _, _ = apply_llm_output_transform(agent, text, turn_id=stage["turn_id"], logger=server.logger)
        append_message(rows, {"role": "user", "content": MAX_ITERATIONS_SUMMARY_REQUEST})
        append_message(rows, {"role": "assistant", "content": text})
        limit = agent.max_iterations
        reason = f"max_iterations_reached({limit}/{limit})"
        frame["text"] = _explain_abnormal_exit(agent, text, reason, False, server.logger)
        frame["turn_exit_reason"] = reason


def _close_rust_outcome(session: dict, frame: dict, rows: list[dict], status: str) -> None:
    """Close only after actual rows received their normal per-row identities."""
    from agent.conversation_loop import _failed_turn_display_metadata
    from agent.context_compressor import _DB_PERSISTED_MARKER
    from agent.agent_runtime_helpers_placeholders import hidden_interrupt_placeholder_row
    from agent.message_metadata import append_message
    from agent.message_sanitization import close_interrupted_tool_sequence
    from agent.turn_failure_copy import FAILED_TURN_DISPLAY_KIND, OPEN_TURN_TAIL_ROLES, failed_turn_notice

    if status == "complete" or (
        frame.get("type") == "turn.error" and frame.get("reason") == "crash"
    ):
        return
    if status == "interrupted":
        close_interrupted_tool_sequence(rows, stopped=True)
        if (rows[-1].get("role") == "assistant" and not rows[-1].get("content")
                and not rows[-1].get("tool_calls") and rows[-1].get("display_kind") != "hidden"):
            rows[-1].update(
                hidden_interrupt_placeholder_row(), display_metadata={"interrupted": True})
            rows[-1].pop(_DB_PERSISTED_MARKER, None)
        if rows[-1].get("role") == "assistant" and rows[-1].get("content"):
            metadata = {**(rows[-1].get("display_metadata") or {}), "interrupted": True}
            if rows[-1].get("display_metadata") != metadata:
                rows[-1]["display_metadata"] = metadata
                rows[-1].pop(_DB_PERSISTED_MARKER, None)
    if rows[-1].get("role") in OPEN_TURN_TAIL_ROLES:
        boundary = {
            "role": "assistant", "content": failed_turn_notice(rows),
            "display_kind": FAILED_TURN_DISPLAY_KIND,
        }
        result = {
            "error": frame.get("error") or frame.get("message") or "",
            "failure_reason": frame.get("failure_reason") or "host_error",
            "failure_retryable": frame.get("failure_retryable", False),
        }
        if metadata := _failed_turn_display_metadata(rust_plan_state(session), result):
            boundary["display_metadata"] = metadata
        append_message(rows, boundary)


def persist_rust_turn(session: dict, frame: dict) -> dict | None:
    """Persist validated terminal rows and return their public receipt.

    The bridge calls for ``turn.end`` AND attached
    ``turn.error`` before releasing rust_turn_lease, outside history_lock while
    running is true. A process crash retains the committed user for cold
    rehydration. Other failures close the accepted turn with the shared typed
    failure row; no model text or tool result is reconstructed.
    A terminal receipt never turns an error/interrupt into successful delivery.
    """
    from agent.turn_finalizer import _invoke_hook_safely
    from tui_gateway import server

    with session["history_lock"]:
        stage = session.get("_rust_turn_stage")
        if (not stage or not session.get("running")
                or session.get("session_key") != stage["session_key"]
                or int(session.get("history_version", 0)) != stage["history_version"]
                or session.get("history", []) != stage["history"]
                or frame.get("request_id") != stage["request_id"]
                or frame.get("session_key", stage["session_key"]) != stage["session_key"]
                or frame.get("turn_id", stage["turn_id"]) != stage["turn_id"]):
            raise RustTurnConflict("stale Rust turn completion")
        if "rows" not in stage:
            raise RustTurnConflict("Rust turn was not durably admitted")
        rows = _rust_suffix(stage, frame)
        agent = rust_plan_state(session)
        context_response = _pending_context_response(stage, frame)
        if frame.get("max_iterations_reached") or frame.get("summary_outcome") is not None:
            _finish_iteration_summary(session, stage, frame, rows)
        status = _rust_terminal_status(frame, rows, bridge_stopped=bool(stage.get("bridge_stopped")))
        # An interrupted assistant tail needs its hidden/API or partial
        # presentation before its first insert; settled rows are immutable.
        actual = rows[:-1] if status == "interrupted" and rows[-1].get("role") == "assistant" else rows
        _append_rust_rows(session, stage, actual)
        _close_rust_outcome(session, frame, rows, status)
        _append_rust_rows(session, stage, rows)
        history = [*stage["history"], *rows]
        _adopt_rust_snapshot(session, history)
        receipt_state = server._TurnRun(
            agent=agent, one_turn_restore=None, terminal_callback=None,
            receipt_committed=False)
        receipt_state.history = stage["history"]
        receipt_state.compression_count = stage["compression_count"]
        receipt_state.result = {"messages": history}
        # The agent's real persistence cursor governs eligibility. Never
        # manufacture one merely because the parent appended a known suffix.
        receipt = server._persisted_turn_receipt(
            receipt_state,
            frame.get("text", rows[-1].get("content", "") if status == "complete" else ""),
            status)
        if frame.get("type") == "turn.error" and frame.get("reason") == "crash":
            stage["retire_agent"] = True
            session.pop("_rust_parent_history", None)
        else:
            session["history"] = history
            session["history_version"] = stage["history_version"] + 1
            session["_rust_parent_history"] = True
            if status == "error" and frame.get("context_failure") in {
                "context_pressure", "context_preflight_unavailable",
            }:
                _stage_context_recovery(session, stage, history)
        session.pop("_submit_user_row", None)
        session.pop("_rust_turn_stage", None)
    with server._session_profile_runtime_scope(session, hydrate_secrets=False):
        if context_response is not None:
            _record_context_response_usage(agent, stage, context_response, frame["messages"])
        for settle_cost in stage.pop("pending_usage_costs", ()):
            settle_cost()
    # Python fires this from finalize_turn. Its failed turns return before it, and so does a crash.
    if status != "error":
        with server._session_profile_runtime_scope(session):
            _invoke_hook_safely(
                "on_session_end", server.logger,
                session_id=agent.session_id, task_id=stage["session_key"], turn_id=stage["turn_id"],
                completed=status == "complete" and not frame.get("max_iterations_reached"),
                failed=False, interrupted=status == "interrupted",
                turn_exit_reason=frame.get("turn_exit_reason") or status,
                model=agent.model, platform=getattr(agent, "platform", None) or "",
            )
    return receipt
