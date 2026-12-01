"""Agent-section runtime settings shared by AIAgent and the native plan state.

A setting read here reaches both paths. Session overrides (reasoning, service tier)
stay with the caller: they are per-conversation, not profile config.
"""

from __future__ import annotations

import logging

from agent.iteration_budget import normalize_budget_warning_ratio

logger = logging.getLogger("run_agent")

# Default-on boolean gates. Anti-stall is notice-only. The guidance toggles apply
# to every model. The probe and Bot Mode section are prompt inputs.
_AGENT_FLAGS = (
    "stall_guards",
    "task_completion_guidance",
    "parallel_tool_call_guidance",
    "environment_probe",
    "bot_mode_protocol",
)


def apply_session_runtime(agent, cfg: dict) -> None:
    """Copy profile agent settings onto ``agent``. A constructor run budget wins."""
    from agent.agent_init import _cfg_dict, _normalize_run_budget_seconds

    section = _cfg_dict(cfg, "agent")
    agent.budget_warning_ratio = normalize_budget_warning_ratio(section.get("budget_warning_ratio"))
    # "auto" (model-list match), true, false, or model substrings. Independent gates.
    agent._tool_use_enforcement = section.get("tool_use_enforcement", "auto")
    agent._execution_guidance = section.get("execution_guidance", "auto")
    if getattr(agent, "run_budget_seconds", None) is None:
        agent.run_budget_seconds = _normalize_run_budget_seconds(section.get("run_budget_seconds"))
    agent._intent_ack_continuation = section.get("intent_ack_continuation", "auto")
    verbosity = str(section.get("text_verbosity") or "").strip().lower()
    if verbosity and verbosity not in {"low", "medium", "high"}:
        logger.warning(
            "Unknown agent.text_verbosity %r; expected low, medium or high — ignoring", verbosity)
        verbosity = ""
    agent.text_verbosity = verbosity or None
    for key in _AGENT_FLAGS:
        setattr(agent, f"_{key}", bool(section.get(key, True)))
    agent._platform_hint_overrides = _cfg_dict(cfg, "platform_hints")
    try:
        agent._api_max_retries = max(int(section.get("api_max_retries", 3)), 1)
    except (TypeError, ValueError):
        agent._api_max_retries = 3
    try:
        agent._auto_recovery_cycles = max(int(section.get("auto_recovery_cycles", 5)), 0)
    except (TypeError, ValueError):
        agent._auto_recovery_cycles = 5
