"""Tests for AIAgent provider=meta api_mode resolution."""


def test_agent_init_meta_base_url_uses_chat_completions():
    from run_agent import AIAgent

    agent = AIAgent(
        provider="meta",
        base_url="https://api.meta.ai/v1",
        api_key="sk-test-meta",
        model="muse-spark-1.2",
        api_mode=None,
        quiet_mode=True,
        skip_context_files=True,
        skip_memory=True,
    )
    assert agent.api_mode == "chat_completions"
    assert agent.provider == "meta"


def test_agent_init_explicit_chat_is_kept():
    from run_agent import AIAgent

    agent = AIAgent(
        provider="meta",
        base_url="https://api.meta.ai/v1",
        api_key="sk-test-meta",
        model="muse-spark-1.2",
        api_mode="chat_completions",
        quiet_mode=True,
        skip_context_files=True,
        skip_memory=True,
    )
    assert agent.api_mode == "chat_completions"
    assert agent.provider == "meta"


def test_agent_init_anthropic_url_preserves_credential_pool():
    """Anthropic-scoped credential pool must survive provider auto-detection.

    Mirrors tests/agent/test_credential_pool_auto_detect.py at the
    public AIAgent surface (provider=None URL detection).
    """
    from types import SimpleNamespace
    from unittest.mock import MagicMock, patch

    from run_agent import AIAgent

    pool = SimpleNamespace(provider="anthropic")

    with patch("agent.anthropic_adapter.build_anthropic_client", return_value=MagicMock()), patch(
        "agent.anthropic_credentials._is_oauth_token", return_value=False
    ):
        agent = AIAgent(
            provider=None,
            base_url="https://api.anthropic.com/v1",
            api_key="sk-test-anthropic",
            model="claude-sonnet-4-5",
            api_mode=None,
            credential_pool=pool,
            quiet_mode=True,
            skip_context_files=True,
            skip_memory=True,
        )
    assert agent.provider == "anthropic"
    assert agent.api_mode == "anthropic_messages"
    assert agent._credential_pool is pool
