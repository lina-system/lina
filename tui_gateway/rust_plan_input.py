"""Prepare a Rust turn's input in the owning TUI session."""

from __future__ import annotations

import copy
import json
from collections.abc import Callable
from enum import StrEnum, auto
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from tui_gateway.rust_plan_runtime import RustPlanState


NATIVE_TOOLS = frozenset({"read_file"})
BRIDGE_TOOLS = frozenset({"read_file", "search_files", "write_file", "patch"})


class AdmissionReason(StrEnum):
    """Closed local diagnostic values. Only NATIVE and BRIDGED admit Rust."""

    NATIVE = auto()
    BRIDGED = auto()
    CONTEXT_RECOVERY = auto()
    BUILD_UNKNOWN = auto()
    BUILD_MISMATCH = auto()
    MISSING_CAPABILITY = auto()
    HISTORY_UNAVAILABLE = auto()
    UNSUPPORTED_PLATFORM = auto()
    TURN_UNAVAILABLE = auto()
    UNSUPPORTED_INPUT = auto()
    ACTIVE_GOAL = auto()
    RUNTIME_UNAVAILABLE = auto()
    UNSUPPORTED_RUNTIME = auto()
    PYTHON_HOOK = auto()
    PYTHON_MIDDLEWARE = auto()
    FALLBACK_CHAIN = auto()
    BOT_MODE = auto()
    COMPRESSION_POLICY = auto()
    UNSUPPORTED_TOOL = auto()
    TOOL_PIN_MISMATCH = auto()
    TOOL_SURFACE_MISMATCH = auto()
    BRIDGE_TRANSPORT = auto()
    VOICE_TURN = auto()
    STORE_UNAVAILABLE = auto()
    SESSION_MISMATCH = auto()
    MODEL_SWITCH = auto()
    UNSUPPORTED_BACKEND = auto()
    CONTEXT_PRESSURE = auto()
    UNSUPPORTED_REQUEST = auto()
    HISTORY_CHANGED = auto()
    SELECTION_ERROR = auto()


def bridge_websocket(session: dict) -> bool:
    from tui_gateway.transport import FanoutTransport
    from tui_gateway.ws import WSTransport

    transport = session.get("transport")
    peers = transport.transports() if isinstance(transport, FanoutTransport) else [transport]
    return any(isinstance(peer, WSTransport) for peer in peers)


def bridge_agent_refusal(session: dict, agent, names: frozenset[str]) -> AdmissionReason | None:
    from tui_gateway import server

    if agent is not session.get("agent") or not bridge_websocket(session):
        return AdmissionReason.BRIDGE_TRANSPORT
    if agent.valid_tool_names != names:
        return AdmissionReason.TOOL_SURFACE_MISMATCH
    if session.get("voice_turn") or server._voice_mode_enabled() or server._voice_tts_enabled():
        return AdmissionReason.VOICE_TURN
    if (agent._session_db is None or str(agent.session_id) != session.get("session_key")
            or Path(agent._session_db.db_path).resolve().parent != server._session_home(session).resolve()):
        return AdmissionReason.SESSION_MISMATCH
    if not compatible_tool_pin(agent._session_db.get_session(agent.session_id), names):
        return AdmissionReason.TOOL_PIN_MISMATCH
    return None


def admitted_tool_names(tools: list, *, legacy_pin: bool = False) -> frozenset[str]:
    names = set()
    for entry in tools:
        if legacy_pin and isinstance(entry, str):
            name = entry
        elif (isinstance(entry, dict) and entry.get("type") == "function"
              and isinstance(fn := entry.get("function"), dict)):
            name = fn.get("name")
        else:
            return frozenset()
        if not isinstance(name, str) or name in names:
            return frozenset()
        names.add(name)
    return frozenset(names) if names <= BRIDGE_TOOLS else frozenset()


def pinned_tool_names(row: dict | None) -> frozenset[str] | None:
    """Return None for an absent pin and an empty set for an invalid pin."""
    saved = (row or {}).get("tool_names")
    if not saved:
        return None
    try:
        pin = json.loads(saved)
    except (ValueError, TypeError):
        return frozenset()
    entries = pin.get("tools") if isinstance(pin, dict) else pin
    return admitted_tool_names(entries, legacy_pin=True) if isinstance(entries, list) else frozenset()


def compatible_tool_pin(row: dict | None, expected: frozenset[str] | None = None) -> bool:
    """Inspect the stored prefix before restore can narrow and rewrite a wider pin."""
    names = pinned_tool_names(row)
    return names is None or (bool(names) and (expected is None or names == expected))


def _pin_matches(state: RustPlanState, pin: dict | str, cfg: dict) -> bool:
    """A pin installed between turns must already be reflected in the cached runtime."""
    from hermes_cli.runtime_provider_custom import session_provider_identity

    if isinstance(pin, str):
        return pin == state.model
    for field in ("model", "base_url", "api_mode", "api_key"):
        if pin.get(field) and pin[field] != getattr(state, field):
            return False
    provider = pin.get("provider")
    return not provider or provider == state.provider or provider == session_provider_identity(
        state.provider, state.requested_provider, state.base_url, state.model, config=cfg)


def _same_transport_provider(state: RustPlanState, target: tuple[str, str], cfg: dict) -> str | None:
    """Recover the configured identity of the already-resolved custom chat route."""
    from hermes_cli.providers import custom_provider_slug
    from hermes_cli.runtime_provider_custom import _get_named_custom_provider, session_provider_identity

    model, provider = target
    if model != state.model or not provider:
        return None
    entry = _get_named_custom_provider(provider, config=cfg, resolve_credentials=False)
    if (not entry or entry["base_url"].rstrip("/") != state.base_url.rstrip("/")
            or entry.get("api_mode") not in (None, state.api_mode) or entry.get("extra_headers")
            or entry.get("key_cmd") or (entry.get("api_key") and entry["api_key"] != state.api_key)):
        return None
    canonical = custom_provider_slug(entry["name"], entry.get("provider_key", ""))
    active = session_provider_identity(state.provider, state.requested_provider, state.base_url, model, config=cfg)
    return canonical if active in (provider, canonical) else None


def _adopt_provider_identity(session: dict, state: RustPlanState, provider: str) -> None:
    from agent.agent_runtime_helpers import _apply_switched_provider_request_overrides, _persist_switch_billing_route
    from agent.native_compaction import resolve_native_compaction_capabilities
    from tui_gateway import server

    state.provider = state.requested_provider = provider
    state.runtime_capabilities = resolve_native_compaction_capabilities(
        model=state.model, provider=provider, base_url=state.base_url)
    _apply_switched_provider_request_overrides(state, state.provider)
    state.context_compressor.update_model(
        model=state.model, context_length=state.context_compressor.context_length,
        base_url=state.base_url, api_key=state.api_key, provider=state.provider, api_mode=state.api_mode,
    )
    state._cached_system_prompt = None
    _persist_switch_billing_route(state)
    server._persist_live_session_runtime(session, runtime=state)
    state.pin_tools_for_model_sync()
    server._persist_live_session_system_prompt(session, runtime=state)
    server._append_model_switch_marker(session, model=state.model, provider=state.provider)
    # The supervisor publishes this snapshot immediately after the child's message.start.
    display_session = {**session, "_compute_host_active": False}
    display_session.pop("_metadata_mirror", None)
    info = server._session_info(state, display_session)
    info["usage"] = server._get_usage(state)
    session["_rust_pre_model_info"] = info


def prepare_plan_input(
    sid: str, session: dict, state: RustPlanState, text: str, *, before_prepare: Callable[[], None] | None = None,
) -> tuple[RustPlanState, str, str, list[dict], int] | AdmissionReason:
    """Return the prepared state and input, or the reason to defer to Python.

    ``before_prepare`` snapshots readiness after eligibility and before a model marker or note.
    The caller owns the running slot and the state's profile DB handle.
    """
    from hermes_cli.fallback_config import get_fallback_chain
    from tui_gateway import server

    if not isinstance(text, str) or "@" in text or session.get("attached_images"):
        return AdmissionReason.UNSUPPORTED_INPUT
    if session.get("pending_model_switch") or session.get("one_turn_model_restore"):
        return AdmissionReason.MODEL_SWITCH
    if session.get("voice_turn") or server._voice_mode_enabled() or server._voice_tts_enabled():
        return AdmissionReason.VOICE_TURN
    run = server._TurnRun(state, None, None, receipt_committed=False)
    try:
        server._bind_turn_input_scopes(sid, session, run.scopes)
        cfg = server._load_cfg() or {}
        if not compatible_tool_pin(state._session_db.get_session(state.session_id), NATIVE_TOOLS):
            return AdmissionReason.TOOL_PIN_MISMATCH
        if get_fallback_chain(cfg):
            return AdmissionReason.FALLBACK_CHAIN
        if server._is_bot_mode_session(session, runtime=state) or "setup_beat" in state.valid_tool_names:
            return AdmissionReason.BOT_MODE
        target = server._config_model_target()
        sync = server._config_model_sync_due(session, target)
        canonical = None
        if sync:
            model, provider = target
            if model != state.model or (provider and provider != state.provider):
                if session.get("slash_worker") is not None:
                    return AdmissionReason.MODEL_SWITCH
                canonical = _same_transport_provider(state, target, cfg)
                if canonical is None:
                    return AdmissionReason.MODEL_SWITCH
        elif not _pin_matches(state, session.get("model_override") or {}, cfg):
            return AdmissionReason.MODEL_SWITCH

        if before_prepare is not None:
            before_prepare()
        cwd = session.get("cwd") or None
        if state.session_cwd != cwd:
            state.session_cwd = cwd
            if cwd:
                state._subdirectory_hints.rebind_working_dir(cwd)
        if sync:
            superseded_pin = server._record_config_model_target(session, target)
            if canonical is not None:
                _adopt_provider_identity(session, state, canonical)
            elif superseded_pin:
                server._persist_live_session_runtime(session, runtime=state)
        signature = server._tui_compression_config_signature(cfg)
        if signature != session.get("config_compression_seen"):
            server._apply_live_compression_config(state, cfg)
            session["config_compression_seen"] = signature
        server._adopt_out_of_band_turns(session)
        prepared = server._prepare_turn_message(sid, session, run, text, [])
        prompt, run_message, _, _ = prepared
        return state, prompt, run_message, copy.deepcopy(run.history), run.history_version
    finally:
        try:
            server._release_turn_scopes(sid, session, run)
        finally:
            if run.scopes.home is not None:
                server.reset_hermes_home_override(run.scopes.home)
