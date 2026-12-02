"""Binding a route entry onto a live agent (``agent.route_binding.bind_route_entry``)."""

from unittest.mock import MagicMock, patch

from agent.route_binding import bind_route_entry
from run_agent import AIAgent


def _make_agent():
    """Create a minimal AIAgent."""
    with (
        patch("model_tools.get_tool_definitions", return_value=[]),
        patch("model_tools.check_toolset_requirements", return_value={}),
        patch("agent.process_bootstrap.OpenAI"),
    ):
        agent = AIAgent(
            api_key="test-key",
            base_url="https://openrouter.ai/api/v1",
            quiet_mode=True,
            skip_context_files=True,
            skip_memory=True,
        )
        agent.client = MagicMock()
        return agent


def _mock_client(base_url="https://openrouter.ai/api/v1", api_key="fb-key"):
    mock = MagicMock()
    mock.base_url = base_url
    mock.api_key = api_key
    return mock


class TestRouteBindExtraBodyReResolution:
    """A route bind must re-resolve extra_body key-scoped.

    The old provider's custom_providers-contributed extra_body keys are
    stale on the new backend and must be dropped; caller-provided
    request_overrides keys must survive; the bound provider's own
    extra_body must be merged in (salvage of #75139).
    """

    OLD_URL = "https://old-llm.example.com/v1"
    FB_URL = "https://fb-llm.example.com/v1"

    def _agent_with_custom_providers(self, caller_extra_body=None):
        agent = _make_agent()
        agent.provider = "custom"
        agent.model = "old-model"
        agent.base_url = self.OLD_URL
        agent._custom_providers = [
            {
                "name": "oldprov",
                "base_url": self.OLD_URL,
                "extra_body": {"enable_thinking": True, "old_only": 1},
            },
            {
                "provider_key": "fbprov",
                "base_url": self.FB_URL,
                "extra_body": {"top_k": 20},
            },
        ]
        # Simulate the init-time merge: provider extra_body + caller keys
        # (caller wins on conflict — agent_init._merge_custom_provider_extra_body).
        merged = {"enable_thinking": True, "old_only": 1}
        merged.update(caller_extra_body or {})
        agent.request_overrides = {"extra_body": merged}
        return agent

    def _activate(self, agent):
        with patch(
            "agent.auxiliary_client.resolve_provider_client",
            return_value=(_mock_client(base_url=self.FB_URL), "fb-model"),
        ), patch(
            "agent.model_metadata.get_model_context_length",
            return_value=128_000,
        ):
            entry = {"provider": "custom:fbprov", "model": "fb-model", "base_url": self.FB_URL}
            assert bind_route_entry(agent, entry, entry["provider"], entry["model"]) is not None

    def test_stale_provider_keys_removed_and_new_provider_merged(self):
        agent = self._agent_with_custom_providers()
        self._activate(agent)
        eb = agent.request_overrides.get("extra_body") or {}
        # Old provider's contributed keys are gone.
        assert "enable_thinking" not in eb
        assert "old_only" not in eb
        # The bound provider's own extra_body is applied.
        assert eb.get("top_k") == 20

    def test_caller_override_keys_survive_the_bind(self):
        agent = self._agent_with_custom_providers(
            caller_extra_body={"reasoning": {"effort": "high"}, "enable_thinking": False},
        )
        self._activate(agent)
        eb = agent.request_overrides.get("extra_body") or {}
        # Pure caller key survives untouched.
        assert eb.get("reasoning") == {"effort": "high"}
        # Caller redefined a key the old provider also set (caller won at
        # init: False != True) — the caller's value must survive key-scoped
        # removal.
        assert eb.get("enable_thinking") is False
        # But the key the old provider alone contributed is dropped.
        assert "old_only" not in eb
        assert eb.get("top_k") == 20

    def test_non_extra_body_overrides_untouched(self):
        agent = self._agent_with_custom_providers()
        agent.request_overrides["temperature"] = 0.2
        self._activate(agent)
        assert agent.request_overrides.get("temperature") == 0.2


# ── MoA preset as a route entry (#112525, #112623) ─────────────────────


def _write_moa_home(tmp_path, monkeypatch):
    """Real config.yaml with a MoA preset under a temp HERMES_HOME (genuine preset resolution)."""
    import hermes_yaml as yaml

    home = tmp_path / ".hermes"
    home.mkdir(exist_ok=True)
    (home / "config.yaml").write_text(yaml.safe_dump({
        "moa": {"default_preset": "default", "presets": {"default": {
            "enabled": True,
            "reference_models": [{"provider": "xai", "model": "grok-4-fast"}],
            "aggregator": {"provider": "xai", "model": "grok-4.6"},
        }}},
    }))
    monkeypatch.setenv("HERMES_HOME", str(home))
    return home


def _assert_bound_to_moa_preset(agent, preset="default"):
    from agent.conversation_loop import _moa_client_consumes_prepared_request

    assert (agent.provider, agent.requested_provider, agent.model) == ("moa", "moa", preset)
    assert (agent.base_url, agent.api_mode) == ("moa://local", "chat_completions")
    assert agent._client_kwargs == {}
    assert _moa_client_consumes_prepared_request(agent.client)


class TestMoaPresetRouteBind:
    def test_moa_preset_entry_binds_the_facade(self, tmp_path, monkeypatch):
        """#112525 / #112623: a ``{provider: moa, model: <preset>}`` route entry activates the
        preset (facade, ``moa://local``), never the aggregator's HTTP client wearing the virtual
        identity (preset name on the aggregator wire → 404; ``provider == "moa"`` guards misfire)."""
        _write_moa_home(tmp_path, monkeypatch)
        agent = _make_agent()
        aggregator_client = _mock_client(base_url="https://api.x.ai/v1/", api_key="xai-key")
        with patch("agent.auxiliary_client.resolve_provider_client",
                   return_value=(aggregator_client, "grok-4.6")):
            assert bind_route_entry(agent, {"provider": "moa", "model": "default"}, "moa", "default") is not None
        _assert_bound_to_moa_preset(agent)
        assert agent.client is not aggregator_client
