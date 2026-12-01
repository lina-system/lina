"""Tests for AIAgent._anthropic_prompt_cache_policy().

The policy returns ``should_cache`` (envelope-layout markers) per endpoint
class. The test matrix pins the decision for each so a regression (e.g.
silently dropping caching on OpenRouter Claude) surfaces loudly.
"""

from __future__ import annotations

from unittest.mock import MagicMock

import pytest

from run_agent import AIAgent


def _make_agent(
    *,
    provider: str = "openrouter",
    base_url: str = "https://openrouter.ai/api/v1",
    api_mode: str = "chat_completions",
    model: str = "anthropic/claude-sonnet-4.6",
) -> AIAgent:
    agent = AIAgent.__new__(AIAgent)
    agent.provider = provider
    agent.base_url = base_url
    agent.api_mode = api_mode
    agent.model = model
    agent._base_url_lower = (base_url or "").lower()
    # Post-init reality for agents without custom providers: an attached
    # empty list. Keeps built-in-route tests hermetic — the policy's
    # None-branch would otherwise consult the models.dev catalog and, on a
    # miss, fall back to reading the developer's real config.yaml.
    agent._custom_providers = []
    agent.client = MagicMock()
    agent.quiet_mode = True
    return agent


class TestOpenRouter:
    def test_claude_on_openrouter_caches_with_envelope_layout(self):
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="anthropic/claude-sonnet-4.6",
        )
        should = agent._anthropic_prompt_cache_policy()
        assert should is True

    def test_non_claude_on_openrouter_does_not_cache(self):
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="openai/gpt-5.4",
        )
        assert agent._anthropic_prompt_cache_policy() is False


class TestKimiMoonshotOnOpenRouter:
    """Kimi/Moonshot on OpenRouter honour envelope-layout cache_control (#25970)."""

    def test_kimi_k26_on_openrouter_caches_with_envelope_layout(self):
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="moonshotai/kimi-k2.6",
        )
        assert agent._anthropic_prompt_cache_policy() is True


    def test_kimi_bare_release_slug_on_openrouter_caches(self):
        """Bare release slugs (k2-thinking) lack the 'kimi'/'moonshot' substring;
        the canonical family matcher must still catch them."""
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="k2-thinking",
        )
        assert agent._anthropic_prompt_cache_policy() is True

    def test_kimi_on_non_openrouter_host_does_not_cache(self):
        agent = _make_agent(
            provider="custom",
            base_url="https://api.moonshot.cn/v1",
            api_mode="chat_completions",
            model="moonshotai/kimi-k2.6",
        )
        assert agent._anthropic_prompt_cache_policy() is False


class TestCustomProviderOpenAIWireCapability:
    """Explicit model capability works without provider, host, or family guesses."""

    @staticmethod
    def _configured_agent(*, enabled: bool, api_mode: str = "chat_completions"):
        agent = _make_agent(
            provider="custom:edge-router",
            base_url="https://models.example.net/v1",
            api_mode=api_mode,
            model="vendor-agnostic-model",
        )
        agent._custom_providers = [
            {
                "name": "edge-router",
                "base_url": "https://models.example.net/v1",
                "models": {
                    "vendor-agnostic-model": {"prompt_caching": enabled},
                },
            }
        ]
        return agent

    def test_explicit_true_enables_envelope_layout_on_chat_completions(self):
        agent = self._configured_agent(enabled=True)

        assert agent._anthropic_prompt_cache_policy() is True

    def test_explicit_false_disables_markers_on_chat_completions(self):
        agent = self._configured_agent(enabled=False)

        assert agent._anthropic_prompt_cache_policy() is False

    def test_equivalent_base_url_spelling_reaches_capability_lookup(self):
        agent = self._configured_agent(enabled=True)
        agent.provider = "unrelated-runtime-alias"
        agent._custom_providers[0]["base_url"] = "HTTPS://models.example.net/v1/"

        assert agent._anthropic_prompt_cache_policy() is True

    def test_undeclared_chat_completions_route_stays_conservative(self):
        agent = self._configured_agent(enabled=True)
        agent._custom_providers[0]["models"]["vendor-agnostic-model"] = {
            "context_length": 131072,
        }

        assert agent._anthropic_prompt_cache_policy() is False

    def test_unrelated_custom_route_skips_capability_lookup(self, monkeypatch):
        agent = self._configured_agent(enabled=True)
        agent.provider = "openrouter"
        agent.base_url = "https://openrouter.ai/api/v1"
        agent.model = "openai/gpt-5.4"

        def unexpected_lookup(**_kwargs):
            pytest.fail("unrelated built-in route performed custom capability lookup")

        monkeypatch.setattr(
            "hermes_cli.config.get_custom_provider_model_capability",
            unexpected_lookup,
        )

        assert agent._anthropic_prompt_cache_policy() is False


    def test_gate_matches_declaration_despite_url_spelling_drift(self):
        """The pre-gate must use the same URL identity semantics as the
        authoritative capability matcher (normalize_route_base_url): a
        declaration whose config spelling differs only by host case or
        trailing slash must still be honored, even when the provider name
        gives the gate no help."""
        agent = self._configured_agent(enabled=True)
        agent.provider = "some-unrelated-alias"
        agent.base_url = "https://Models.Example.NET/v1/"
        agent._base_url_lower = agent.base_url.lower()

        assert agent._anthropic_prompt_cache_policy() is True

    def test_gate_matches_declaration_via_spaced_legacy_name(self):
        """Legacy entries with spaced display names ('My Gateway') must match
        the runtime 'custom:my-gateway' identity (custom_provider_aliases
        semantics). Combined with URL spelling drift, the raw pre-gate
        dropped this declaration on both legs."""
        agent = _make_agent(
            provider="custom:my-gateway",
            base_url="https://GW.example.net/v1/",
            api_mode="chat_completions",
            model="alias-model",
        )
        agent._custom_providers = [
            {
                "name": "My Gateway",
                "base_url": "https://gw.example.net/v1",
                "models": {"alias-model": {"prompt_caching": True}},
            }
        ]

        assert agent._anthropic_prompt_cache_policy() is True

    def test_early_init_probe_never_fetches_catalog_from_network(
        self, monkeypatch
    ):
        """The None-branch provider probe runs per request destination and
        must stay off the network: get_provider must be called with
        allow_network=False so a cold models.dev cache cannot trigger a
        foreground registry download from the send path."""
        import hermes_cli.providers as _providers

        seen: list = []
        real_get_provider = _providers.get_provider

        def recording_get_provider(name, **kwargs):
            seen.append(kwargs.get("allow_network"))
            return real_get_provider(name, **kwargs)

        monkeypatch.setattr(_providers, "get_provider", recording_get_provider)
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="anthropic/claude-sonnet-4.6",
        )
        del agent._custom_providers  # early-init shape: attr not attached yet

        assert agent._anthropic_prompt_cache_policy() is True
        assert seen, "None-branch did not consult the provider catalog"
        assert all(v is False for v in seen)

    def test_modern_providers_yaml_is_honored_during_early_init(
        self, tmp_path, monkeypatch
    ):
        import textwrap

        hermes_home = tmp_path / ".hermes"
        hermes_home.mkdir()
        (hermes_home / "config.yaml").write_text(
            textwrap.dedent(
                """
                providers:
                  edge-router:
                    api: https://models.example.net/v1
                    transport: openai_chat
                    models:
                      vendor-agnostic-model:
                        prompt_caching: true
                """
            )
        )
        monkeypatch.setenv("HERMES_HOME", str(hermes_home))
        agent = _make_agent(
            provider="edge-router",
            base_url="https://models.example.net/v1",
            api_mode="chat_completions",
            model="vendor-agnostic-model",
        )
        # Early init: the normalized custom-provider list is not attached
        # yet, so the policy must recognize the route from config itself.
        del agent._custom_providers

        assert agent._anthropic_prompt_cache_policy() is True


class TestOpenAIWireFormatOnCustomProvider:
    """A custom provider using chat_completions (OpenAI wire) should NOT get caching."""

    def test_custom_openai_wire_does_not_cache_even_with_claude_name(self):
        # This is the blocklist risk #9621 failed to avoid: sending
        # cache_control fields in OpenAI-wire JSON can trip strict providers
        # that reject unknown keys.  Stay off unless the aggregator is OpenRouter.
        agent = _make_agent(
            provider="custom",
            base_url="https://api.fireworks.ai/inference/v1",
            api_mode="chat_completions",
            model="claude-sonnet-4",
        )
        assert agent._anthropic_prompt_cache_policy() is False


class TestQwenAlibabaFamily:
    """Qwen on OpenCode/OpenCode-Go/Alibaba — needs cache_control even on OpenAI-wire.

    Upstream pi-mono #3392 / #3393 documented that these providers serve
    zero cache hits without Anthropic-style markers. Regression reported
    by community user (Qwen3.6 on opencode-go burning through
    subscription with no cache). Envelope layout, not native, because the
    wire format is OpenAI chat.completions.
    """

    def test_qwen_on_opencode_go_caches_with_envelope_layout(self):
        agent = _make_agent(
            provider="opencode-go",
            base_url="https://opencode.ai/v1",
            api_mode="chat_completions",
            model="qwen3.6-plus",
        )
        should = agent._anthropic_prompt_cache_policy()
        assert should is True, "Qwen on opencode-go must cache"


    def test_qwen_on_opencode_zen_caches(self):
        agent = _make_agent(
            provider="opencode",
            base_url="https://opencode.ai/v1",
            api_mode="chat_completions",
            model="qwen3-coder-plus",
        )
        assert agent._anthropic_prompt_cache_policy() is True


    def test_qwen_on_nous_portal_caches_with_envelope_layout(self):
        # Nous Portal Qwen takes the same envelope-layout cache_control
        # path as Portal Claude. Without this, Portal-routed qwen3.6-plus
        # falls through to the alibaba-family check (which only matches
        # provider=opencode/alibaba) and serves 0% cache hits.
        agent = _make_agent(
            provider="nous",
            base_url="https://inference-api.nousresearch.com/v1",
            api_mode="chat_completions",
            model="qwen3.6-plus",
        )
        assert agent._anthropic_prompt_cache_policy() is True


    def test_non_qwen_non_claude_on_nous_portal_does_not_cache(self):
        # Portal scope is narrow: Claude OR Qwen only. Other models
        # routed through Portal keep their existing fall-through behavior.
        agent = _make_agent(
            provider="nous",
            base_url="https://inference-api.nousresearch.com/v1",
            api_mode="chat_completions",
            model="openai/gpt-5.4",
        )
        assert agent._anthropic_prompt_cache_policy() is False


class TestDeepSeekOpenCode:
    """DeepSeek on OpenCode does NOT use cache markers (#77217).

    OpenCode Zen's relay rejects the Anthropic-style content block format
    that cache markers produce (content becomes a block array instead of a
    plain string), causing HTTP 400.  DeepSeek is intentionally excluded
    from the caching path.
    """

    @pytest.mark.parametrize(
        "provider",
        ["opencode", "opencode-zen", "opencode-go"],
    )
    def test_deepseek_on_opencode_does_not_cache(self, provider):
        agent = _make_agent(
            provider=provider,
            base_url="https://opencode.ai/v1",
            api_mode="chat_completions",
            model="deepseek-v4-pro",
        )

        assert agent._anthropic_prompt_cache_policy() is False

    def test_deepseek_on_direct_alibaba_does_not_cache(self):
        agent = _make_agent(
            provider="alibaba",
            base_url="https://dashscope.aliyuncs.com/compatible-mode/v1",
            api_mode="chat_completions",
            model="deepseek-v4-pro",
        )

        assert agent._anthropic_prompt_cache_policy() is False

    def test_deepseek_on_openrouter_does_not_cache(self):
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="deepseek/deepseek-chat",
        )

        assert agent._anthropic_prompt_cache_policy() is False


class TestLiteLLMOpenAIWire:
    """LiteLLM fronting a Claude model on the OpenAI-compatible wire (#84506).

    A LiteLLM proxy exposing /v1/chat/completions (api_mode ==
    "chat_completions", /v1/messages returns 404) previously matched no
    grant branch and fell through to (False, False): zero cache hits, the
    full prompt re-billed every turn. The endpoint accepts Anthropic-style
    cache_control fine — only the provider detection missed it. Claude gets
    the grant with the envelope layout (the only layout honored on this
    wire); non-Claude models routed through the same proxy get nothing
    (they may not tolerate the marker block format).
    """

    @pytest.mark.parametrize(
        "provider,base_url",
        [
            # Provider-string signal: names vary per install.
            ("litellm", "https://my-litellm-host.example.com/v1"),
            ("custom:litellm", "https://my-litellm-host.example.com/v1"),
            # Host signal: bare `custom` alias pointed at a LiteLLM host.
            ("custom", "https://litellm.internal.example.com/v1"),
            # Host signal, hyphen-delimited label (self-hosted naming).
            ("custom", "https://my-litellm-gw.internal.example.com/v1"),
        ],
    )
    def test_claude_on_litellm_openai_wire_caches_with_envelope_layout(
        self, provider, base_url
    ):
        agent = _make_agent(
            provider=provider,
            base_url=base_url,
            api_mode="chat_completions",
            model="anthropic/claude-sonnet-4.6",
        )
        assert agent._anthropic_prompt_cache_policy() is True

    @pytest.mark.parametrize(
        "model",
        [
            "openai/gpt-5.4",
            "gemini-2.5-pro",
            "qwen3.6-plus",
            "deepseek-v4-pro",
        ],
    )
    def test_non_claude_on_litellm_openai_wire_does_not_cache(self, model):
        # No over-reach: a Gemini/GPT/Qwen/DeepSeek route through the same
        # LiteLLM proxy must not receive Anthropic cache_control markers.
        agent = _make_agent(
            provider="litellm",
            base_url="https://litellm.internal.example.com/v1",
            api_mode="chat_completions",
            model=model,
        )
        assert agent._anthropic_prompt_cache_policy() is False

    def test_litellm_claude_operator_disable_still_wins(self):
        # prompt_caching.cache_ttl: false — the _cache_disabled early return
        # must survive the new branch.
        agent = _make_agent(
            provider="litellm",
            base_url="https://litellm.internal.example.com/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        agent._cache_disabled = True
        assert agent._anthropic_prompt_cache_policy() is False

    @pytest.mark.parametrize(
        "base_url",
        [
            # "litellm" as a substring of a longer label is NOT a LiteLLM host.
            "https://notlitellm.attacker.example/v1",
            "https://foolitellmbar.example/v1",
            # A "litellm" PATH segment on an unrelated host must not qualify.
            "https://gateway.attacker.example/litellm/v1",
        ],
    )
    def test_litellm_lookalike_hosts_do_not_cache(self, base_url):
        # Host matching is label-token-wise, not substring: a Claude-named
        # model on an unrelated strict OpenAI-wire relay must not receive
        # Anthropic markers (it may reject the block format, cf. #77217).
        agent = _make_agent(
            provider="custom",
            base_url=base_url,
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        assert agent._anthropic_prompt_cache_policy() is False

    @pytest.mark.parametrize(
        "provider", ["custom:notlitellm", "notlitellm", "mylitellmthing"]
    )
    def test_litellm_lookalike_provider_names_do_not_cache(self, provider):
        # The provider signal is token-wise for the same reason as the host:
        # a user-named provider that merely contains "litellm" is not a
        # LiteLLM route and must not be handed Anthropic markers.
        agent = _make_agent(
            provider=provider,
            base_url="https://gateway.attacker.example/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        assert agent._anthropic_prompt_cache_policy() is False

    @pytest.mark.parametrize(
        "provider", ["litellm", "custom:litellm", "litellm-router", "LiteLLM"]
    )
    def test_litellm_provider_spellings_still_cache(self, provider):
        # ...while every real spelling of a LiteLLM provider id still matches.
        agent = _make_agent(
            provider=provider,
            base_url="https://gateway.internal.example/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        assert agent._anthropic_prompt_cache_policy() is True


    def test_operator_capability_declaration_overrides_litellm_inference(self):
        # The LiteLLM grant is inferred from the provider/host name, so an
        # explicit per-model declaration must still win — otherwise an
        # operator who turned caching off for a known-broken route on this
        # proxy is silently overridden.
        agent = _make_agent(
            provider="custom:litellm",
            base_url="https://litellm.internal.example.com/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        agent._custom_providers = [
            {
                "name": "litellm",
                "base_url": "https://litellm.internal.example.com/v1",
                "models": {"claude-opus-4.8": {"prompt_caching": False}},
            }
        ]
        assert agent._anthropic_prompt_cache_policy() is False

    def test_capability_declared_true_keeps_envelope_layout_on_openai_wire(self):
        # An explicit prompt_caching: true enables markers on chat_completions.
        agent = _make_agent(
            provider="custom:litellm",
            base_url="https://litellm.internal.example.com/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        agent._custom_providers = [
            {
                "name": "litellm",
                "base_url": "https://litellm.internal.example.com/v1",
                "models": {"claude-opus-4.8": {"prompt_caching": True}},
            }
        ]
        assert agent._anthropic_prompt_cache_policy() is True

    def test_capability_declared_false_wins_over_openrouter_grant(self):
        # A litellm-named provider pointed at OpenRouter previously took the
        # OpenRouter branch and ignored an explicit per-model opt-out, because
        # the capability lookup was gated on the Anthropic wire. The operator's
        # declaration now wins on this wire too.
        agent = _make_agent(
            provider="custom:litellm",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        agent._custom_providers = [
            {
                "name": "litellm",
                "base_url": "https://openrouter.ai/api/v1",
                "models": {"claude-opus-4.8": {"prompt_caching": False}},
            }
        ]
        assert agent._anthropic_prompt_cache_policy() is False

    def test_litellm_provider_on_lookalike_host_still_grants(self):
        # Precedence is intentional and pinned: the provider id is an
        # independent signal, so an explicitly litellm-named provider grants
        # even when the HOST is a lookalike. Only the host-derived signal is
        # token-gated (see test_litellm_lookalike_hosts_do_not_cache, which
        # uses provider="custom").
        agent = _make_agent(
            provider="custom:litellm",
            base_url="https://notlitellm.attacker.example/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
        )
        assert agent._anthropic_prompt_cache_policy() is True

    def test_litellm_openai_wire_emits_no_top_level_marker(self):
        # Wire-shape contract, not just the policy tuple: on chat_completions
        # every breakpoint must land INSIDE a content part. A top-level
        # msg["cache_control"] is never relocated on this transport, so it is
        # both a lost breakpoint and (once a relay relocates it onto an empty
        # assistant turn) the HTTP 400 empty-text-block shape (#69512).
        from agent.agent_runtime_helpers import plan_cache_sections_for_destination

        messages = [
            {"role": "system", "content": "SYSTEM " * 200},
            {"role": "user", "content": "go"},
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    {
                        "id": "c0",
                        "type": "function",
                        "function": {"name": "terminal", "arguments": "{}"},
                    }
                ],
            },
            {"role": "tool", "tool_call_id": "c0", "content": "output " * 100},
            {"role": "assistant", "content": "done"},
        ]
        planned, _tools = plan_cache_sections_for_destination(
            messages,
            None,
            provider="custom:litellm",
            base_url="https://litellm.internal.example.com/v1",
            api_mode="chat_completions",
            model="claude-opus-4.8",
            cache_disabled=False,
            cache_ttl="5m",
        )
        assert not [m for m in planned if "cache_control" in m], (
            "no breakpoint may sit on the message envelope on the OpenAI wire"
        )
        inner = [
            m
            for m in planned
            if isinstance(m.get("content"), list)
            for part in m["content"]
            if isinstance(part, dict) and "cache_control" in part
        ]
        assert inner, "the OpenAI-wire grant must still place real breakpoints"


class TestNousPortalAnthropicWire:

    def test_portal_claude_on_chat_completions_keeps_the_envelope_layout(self):
        """The wire, not the provider, picks the layout — Portal models still on
        /chat/completions must not be flipped to inner-block markers."""
        agent = _make_agent(
            provider="nous",
            base_url="https://inference-api.nousresearch.com/v1",
            api_mode="chat_completions",
            model="anthropic/claude-opus-4.8",
        )
        assert agent._anthropic_prompt_cache_policy() is True


class TestExplicitOverrides:
    """Policy accepts keyword overrides for switch_model / fallback activation."""

    def test_overrides_take_precedence_over_self(self):
        agent = _make_agent(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="openai/gpt-5.4",
        )
        # Simulate switch_model evaluating cache policy for a Claude target
        # before self.model is mutated.
        should = agent._anthropic_prompt_cache_policy(
            model="anthropic/claude-sonnet-4.6",
        )
        assert should is True

    def test_fallback_target_evaluated_independently(self):
        # Starting on a non-caching custom route but falling back to OpenRouter.
        agent = _make_agent(
            provider="custom",
            base_url="https://api.fireworks.ai/inference/v1",
            api_mode="chat_completions",
            model="claude-opus-4.6",
        )
        should = agent._anthropic_prompt_cache_policy(
            provider="openrouter",
            base_url="https://openrouter.ai/api/v1",
            api_mode="chat_completions",
            model="anthropic/claude-sonnet-4.6",
        )
        assert should is True


# ─────────────────────────────────────────────────────────────────────
# Long-lived prefix cache policy (cross-session 1h tier)
# ─────────────────────────────────────────────────────────────────────
