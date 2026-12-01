"""Agent-section settings reach both AIAgent init and the native plan state."""

from types import SimpleNamespace

from agent.agent_init import _apply_agent_section
from tui_gateway.rust_plan_runtime import _project_request_policy


def test_agent_setting_reaches_plan_and_agent():
    cfg = {
        "agent": {
            "stall_guards": False,
            "text_verbosity": "low",
            "environment_probe": False,
            "api_max_retries": 4,
        },
        "skills": {},
        "display": {},
        "model": {},
        "platform_hints": {},
    }
    agent = SimpleNamespace(run_budget_seconds=None)
    _apply_agent_section(agent, cfg)

    state = SimpleNamespace(model="gpt-4.1", platform="tui", service_tier=None)
    server = SimpleNamespace(
        _load_reasoning_config=lambda model="": {"effort": "medium"},
        _load_service_tier=lambda: None,
        _load_provider_routing=dict,
    )
    assert _project_request_policy(state, server, {}, cfg) is True

    assert agent._stall_guards is False
    assert agent.text_verbosity == "low"
    assert agent._api_max_retries == 4
    assert state._stall_guards is False
    assert state.text_verbosity == "low"
    assert state._api_max_retries == 4
