"""A deferred tool called by its own name is a real tool, not a typo (#762).

``kanban_schedule`` lives only in the deferred catalog of a card worker whose config defers it, and
its name is close enough to ``kanban_create`` for fuzzy repair, which used to send the schedule
arguments to the create tool. The tests drive the real validation path with the session's real
deferred catalog (kanban toolset, card-worker env, ``defer: [kanban_schedule]``).
"""
from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

import tools.kanban_tools  # registers the kanban tools
from agent.turn_tool_validation import validate_tool_calls
from run_agent import AIAgent
from tools import tool_search
from tools.tool_search import ToolSearchConfig

SCHEDULE_ARGS = json.dumps({"reason": "waiting for the nightly build", "after": "2026-12-02T06:00:00Z"})


@pytest.fixture(autouse=True)
def _card_worker_deferring_schedule(monkeypatch):
    monkeypatch.setenv("HERMES_KANBAN_TASK", "t_card1")
    deferred = ToolSearchConfig.from_raw({"defer": ["kanban_schedule"]})
    monkeypatch.setattr(tool_search, "load_config_readonly", lambda: deferred)
    import hermes_cli.observability.shared_metrics_model as metrics

    monkeypatch.setattr(metrics, "record_tool_call_quality", lambda *a, **k: None)


def _agent():
    # Real name repair and id handling; printing and transcript serialization stubbed.
    agent = AIAgent.__new__(AIAgent)
    agent.provider, agent.model, agent.session_id, agent.tools = "nous", "m", "s1", []
    agent.valid_tool_names = {"kanban_create", "kanban_complete", "tool_search", "tool_describe", "tool_call"}
    agent.enabled_toolsets, agent.disabled_toolsets = ["kanban"], None
    agent.log_prefix = ""
    agent._invalid_tool_retries = agent._invalid_json_retries = 0
    agent._vprint = agent._buffer_vprint = lambda *a, **k: None
    agent._build_assistant_message = lambda message, finish_reason: {"role": "assistant", "content": ""}
    return agent


def _call(call_id, name, arguments):
    return SimpleNamespace(id=call_id, type="function", function=SimpleNamespace(name=name, arguments=arguments))


def _validate(tool_calls):
    messages: list = []
    verdict = validate_tool_calls(
        _agent(), SimpleNamespace(content="", tool_calls=tool_calls), "tool_calls",
        messages=messages, conversation_history=[], api_call_count=1, effective_task_id="t1",
    )
    return verdict, messages


def test_direct_call_to_deferred_schedule_is_not_sent_to_create():
    call = _call("c1", "kanban_schedule", SCHEDULE_ARGS)
    verdict, messages = _validate([call])

    assert call.function.name == "kanban_schedule"
    assert verdict.action == "continue"
    result = next(m["content"] for m in messages if m.get("role") == "tool")
    assert '"name": "kanban_schedule"' in result and "tool_call" in result, result
    assert "kanban_create" not in result, result


def test_deferred_call_in_a_mixed_batch_keeps_its_name():
    schedule = _call("c1", "kanban_schedule", SCHEDULE_ARGS)
    verdict, _ = _validate([schedule, _call("c2", "kanban_complete", "{}")])

    assert verdict.mixed_invalid_batch and verdict.action == "ok"
    assert schedule.function.name == "kanban_schedule"


def test_misspelled_visible_tool_is_still_repaired():
    call = _call("c1", "Kanban-Create", "{}")
    _validate([call])

    assert call.function.name == "kanban_create"
