"""Tests for agent/model_metadata.py — token estimation, context lengths,
probing, caching, and error parsing.

Coverage levels:
  Token estimation       — concrete value assertions, edge cases
  Context length lookup  — resolution order, fuzzy match, cache priority
  Probe tiers            — descending, boundaries, extreme inputs
  Error parsing          — OpenAI, Ollama, Anthropic, edge cases
  Persistent cache       — save/load, corruption, update, provider isolation
"""

import time

import pytest
import hermes_yaml as yaml
from unittest.mock import patch, MagicMock

from agent.model_metadata import (
    CONTEXT_PROBE_TIERS,
    DEFAULT_CONTEXT_LENGTHS,
    DEFAULT_FALLBACK_CONTEXT,
    _strip_provider_prefix,
    estimate_tokens_rough,
    estimate_messages_tokens_rough,
    estimate_request_tokens_rough,
    get_model_context_length,
    get_next_probe_tier,
    get_cached_context_length,
    parse_context_limit_from_error,
    save_context_length,
)


# =========================================================================
# Token estimation
# =========================================================================

class TestEstimateTokensRough:
    def test_empty_string(self):
        assert estimate_tokens_rough("") == 0


class TestEstimateMessagesTokensRough:


    def test_tool_call_message(self):
        """Tool call messages with no 'content' key still contribute tokens."""
        msg = {"role": "assistant", "content": None,
               "tool_calls": [{"id": "1", "function": {"name": "terminal", "arguments": "{}"}}]}
        result = estimate_messages_tokens_rough([msg])
        assert result > 0

    def test_persistence_timestamp_does_not_change_estimate(self):
        """Durability metadata must not create artificial context pressure."""
        msg = {
            "role": "assistant",
            "content": "done",
            "tool_calls": [
                {
                    "id": "call-1",
                    "function": {"name": "terminal", "arguments": "{}"},
                }
            ],
        }
        stamped = {**msg, "timestamp": 1_781_976_577.123456}

        assert estimate_messages_tokens_rough([stamped]) == (
            estimate_messages_tokens_rough([msg])
        )

    def test_display_only_fields_do_not_change_estimate(self):
        """An edit row's inline_diff rides display_metadata, which the request builder strips;
        pricing it would compact early and break the prompt cache."""
        wire = {"role": "tool", "tool_call_id": "call-1", "name": "write_file",
                "content": '{"bytes_written": 18000}'}
        rich = {**wire, "_row_id": 42, "display_kind": "tool_result",
                "display_metadata": {"tool_result_metadata": {"inline_diff": "\x1b[32m+ line\x1b[0m\n" * 600}}}

        assert estimate_messages_tokens_rough([rich]) == estimate_messages_tokens_rough([wire])
        assert estimate_request_tokens_rough([rich]) == estimate_request_tokens_rough([wire])

    def test_message_with_list_content(self):
        """Vision messages with multimodal content arrays.

        Image parts are counted at a flat ~1500-token rate per image
        rather than counting the base64 char length, so a tiny stub
        payload still registers as full image cost.
        """
        msg = {"role": "user", "content": [
            {"type": "text", "text": "describe"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ]}
        result = estimate_messages_tokens_rough([msg])
        # Flat cost = 1500 per image plus the small text overhead. Allow
        # a small band so this isn't a change-detector for the exact
        # string representation.
        assert 1500 <= result < 2000

    def test_api_content_substitutes_for_content_not_added_to_it(self):
        """``api_content`` replaces ``content`` on the wire, so count one.

        ``turn_context.substitute_api_content()`` pops the sidecar and
        overwrites ``content`` at every API-bound build site. Counting both
        doubled the estimate for any message carrying a sidecar.
        """
        body = "cached prompt bytes " * 2000
        wire_shape = {"role": "user", "content": body}
        persisted_shape = {"role": "user", "content": body, "api_content": body}

        assert estimate_messages_tokens_rough([persisted_shape]) == \
            estimate_messages_tokens_rough([wire_shape])

    def test_api_content_is_counted_when_it_differs_from_content(self):
        """The sidecar is what's sent, so its size is the one that matters."""
        big_sidecar = "cached prompt bytes " * 2000
        msg = {"role": "user", "content": "short", "api_content": big_sidecar}

        result = estimate_messages_tokens_rough([msg])

        # Lower bound: fails if the sidecar were dropped rather than
        # substituted (which would undercount the real request).
        assert result >= (len(big_sidecar) // 4) * 0.9

    def test_non_string_api_content_does_not_displace_content(self):
        """Only a sidecar shape the wire actually substitutes may displace content.

        ``substitute_api_content()`` overwrites ``content`` only for a
        non-empty STRING sidecar on a user/assistant row; every other shape
        is popped and discarded, leaving the clean ``content`` on the wire.
        The shadow must mirror that guard — substituting unconditionally
        would drop the real content from the estimate and UNDERcount, which
        is the dangerous direction (compaction fires too late and the turn
        dies on a hard context error).
        """
        body = "clean stored content " * 2000
        baseline = estimate_messages_tokens_rough([{"role": "user", "content": body}])

        for bad_sidecar in (None, "", 42, ["not", "a", "string"]):
            msg = {"role": "user", "content": body, "api_content": bad_sidecar}
            assert estimate_messages_tokens_rough([msg]) >= baseline, bad_sidecar

        # Same for a role the substitution never applies to.
        tool_row = {"role": "tool", "content": body, "api_content": "ignored"}
        assert estimate_messages_tokens_rough([tool_row]) >= baseline

    def test_image_stripping_survives_shadow_extraction(self):
        """Non-regression for the ``_wire_message_shadow()`` extraction.

        Both estimator helpers now share one shadow builder; this pins the
        flat per-image accounting that the extraction moved, independent of
        the ``api_content`` fix (a valid sidecar is a string, so it cannot
        carry an image list).
        """
        import base64
        import os

        payload = "data:image/png;base64," + base64.b64encode(os.urandom(300_000)).decode()
        msg = {"role": "user",
               "content": [{"type": "image_url", "image_url": {"url": payload}}]}

        # Raw base64 would be ~100K tokens; the flat per-image model is ~1.5K.
        assert estimate_messages_tokens_rough([msg]) < 5_000


class TestResponsesItemImageAccounting:
    """Responses ``function_call_output`` items carry tool-result images under
    ``output`` (the converter moves chat ``content`` there); the estimator must
    price them with the flat per-image model, never as base64 text (#108320)."""

    def test_function_call_output_image_matches_chat_estimate(self):
        """The carrier key alone (``content`` vs ``output``) must not change the
        accounting for the same image."""
        import base64
        import os

        payload = (
            "data:image/png;base64," + base64.b64encode(os.urandom(100_000)).decode()
        )
        chat = {
            "role": "user",
            "content": [{"type": "image_url", "image_url": {"url": payload}}],
        }
        responses_item = {
            "type": "function_call_output",
            "call_id": "call_1",
            "output": [{"type": "input_image", "image_url": payload}],
        }

        chat_est = estimate_messages_tokens_rough([chat])
        responses_est = estimate_messages_tokens_rough([responses_item])

        assert abs(chat_est - responses_est) < 200

    def test_function_call_output_text_output_still_counted(self):
        """Plain-string ``output`` (the common tool-result shape) is unaffected."""
        item = {
            "type": "function_call_output",
            "call_id": "call_1",
            "output": "plain tool result " * 100,
        }
        est = estimate_messages_tokens_rough([item])
        assert est >= (len(item["output"]) // 4) * 0.9


class TestEstimateRequestTokensRough:

    def test_tools_cache_is_bounded(self):
        # A long-lived process builds many transient tool lists; the cache must
        # not grow without bound. Feed more distinct lists than the cap and
        # confirm the cache never exceeds it.
        import agent.model_metadata as mm

        mm._TOOLS_TOKENS_CACHE.clear()
        cap = mm._TOOLS_TOKENS_CACHE_MAX
        # Keep references so ids are not recycled mid-loop, forcing distinct keys.
        held = []
        for i in range(cap + 50):
            tools = [
                {
                    "type": "function",
                    "function": {
                        "name": f"tool_{i}",
                        "description": "d",
                        "parameters": {"type": "object"},
                    },
                }
            ]
            held.append(tools)
            mm._estimate_tools_tokens_rough(tools)
            assert len(mm._TOOLS_TOKENS_CACHE) <= cap
        assert len(mm._TOOLS_TOKENS_CACHE) == cap


# =========================================================================
# Default context lengths
# =========================================================================

class TestDefaultContextLengths:
    def test_nvidia_deepseek_v4_pro_context_is_endpoint_scoped(self):
        """NVIDIA's 262K NIM window must not lower DeepSeek V4 globally."""
        with patch("agent.model_metadata.get_cached_context_length", return_value=None), \
             patch("agent.model_metadata.fetch_endpoint_model_metadata", return_value={}), \
             patch("agent.model_metadata._query_ollama_api_show", return_value=None):
            accepted_urls = (
                "https://integrate.api.nvidia.com/v1",
                "https://INTEGRATE.API.NVIDIA.COM/v1/",
                "https://integrate.api.nvidia.com:443/v1",
            )
            rejected_urls = (
                "http://integrate.api.nvidia.com/v1",
                "https://integrate.api.nvidia.com:8443/v1",
                "https://integrate.api.nvidia.com/v1/other",
                "https://integrate.api.nvidia.com/v1?route=other",
                "https://example.invalid/v1",
                "https://api.deepseek.com/v1",
                "https://openrouter.ai/api/v1",
            )

            for base_url in accepted_urls:
                assert get_model_context_length(
                    "deepseek-ai/deepseek-v4-pro",
                    provider="nvidia",
                    base_url=base_url,
                ) == 262_144

            for base_url in rejected_urls:
                assert get_model_context_length(
                    "deepseek-ai/deepseek-v4-pro",
                    provider="nvidia",
                    base_url=base_url,
                ) == 1_000_000

    def test_k3_context_is_scoped_to_confirmed_coding_endpoint(self):
        """The bare ``k3`` slug's 1 Mi context must not leak to unverified endpoints.

        The named ``kimi-k3`` / ``kimi-k3-cot`` slugs resolve to 1 Mi
        EVERYWHERE via DEFAULT_CONTEXT_LENGTHS — the window is a property of
        the model, served at 1M on api.moonshot.ai and api.moonshot.cn alike
        (verified against models.dev + OpenRouter live metadata). Only the
        bare ``k3`` slug, which exists solely on the Kimi Coding Plan
        endpoint, stays endpoint-scoped.
        """
        with patch("agent.model_metadata.get_cached_context_length", return_value=None), \
             patch("agent.model_metadata.fetch_endpoint_model_metadata", return_value={}), \
             patch("agent.model_metadata._query_ollama_api_show", return_value=None):
            accepted_urls = (
                "https://api.kimi.com/coding",
                "https://API.KIMI.COM/coding/",
                "https://api.kimi.com:443/coding",
                "https://api.kimi.com/coding/v1",
            )
            rejected_urls = (
                "http://api.kimi.com/coding",
                "https://api.kimi.com:8443/coding",
                "https://api.kimi.com/coding/../other",
                "https://api.kimi.com/codingevil",
                "https://example.invalid/coding",
                "https://[api.kimi.com/coding",
                "https://api.moonshot.ai/v1",
                "https://api.moonshot.cn/v1",
            )

            for base_url in accepted_urls:
                for model in ("k3", "kimi-k3", "kimi-k3-cot"):
                    assert get_model_context_length(
                        model, provider="kimi-coding", base_url=base_url
                    ) == 1_048_576

            for base_url in rejected_urls:
                # Bare slug: endpoint-scoped, must NOT leak off-endpoint.
                assert get_model_context_length(
                    "k3", provider="kimi-coding", base_url=base_url
                ) != 1_048_576
                # Named slugs: global DEFAULT_CONTEXT_LENGTHS entry applies
                # everywhere the model is actually named kimi-k3.
                for model in ("kimi-k3", "kimi-k3-cot"):
                    assert get_model_context_length(
                        model, provider="kimi-coding", base_url=base_url
                    ) == 1_048_576


    @staticmethod
    def _upstage_ctx(model):
        with patch("agent.model_metadata.get_cached_context_length", return_value=None), \
             patch("agent.model_metadata._query_ollama_api_show", return_value=None), \
             patch("agent.model_metadata.fetch_endpoint_model_metadata", return_value={}):
            return get_model_context_length(model, provider="upstage", base_url="https://api.upstage.ai/v1")

    def test_upstage_solar_ids_match_legacy_keys_only_on_an_id_boundary(self):
        """Upstage /v1/models has no context field, so the table decides. ``solar-mini`` must not
        claim ``solar-mini4`` (its 32K is below MINIMUM_CONTEXT_LENGTH, so the agent refused to
        start); Solar ids without a legacy key get the Solar family window, not the 256K fallback."""
        from agent.model_metadata import MINIMUM_CONTEXT_LENGTH, _longest_key_match

        family = DEFAULT_CONTEXT_LENGTHS["solar-"]
        assert family > DEFAULT_FALLBACK_CONTEXT
        for model in ("solar-mini4", "solar-mini4-preview", "upstage/solar-mini4", "solar-pro4",
                      "solar-pro4-260806", "solar-pro4-quant", "solar-mini12", "solar-foo"):
            assert self._upstage_ctx(model) == family, model
            # The gateway labels a table miss as "default"; it must agree with the resolver.
            assert _longest_key_match(DEFAULT_CONTEXT_LENGTHS, model.lower())[1] == family, model

        # Legacy ids keep their own (smaller) windows: dated, org-prefixed, aggregator-hyphenated
        # (``solar-pro-3``) and quant/variant-suffixed ids included.
        for variant, bare in (("solar-mini-250422", "solar-mini"), ("upstage/solar-mini", "solar-mini"),
                              ("solar-pro2-251215", "solar-pro2"), ("solar-pro3-260323", "solar-pro3"),
                              ("upstage/solar-pro-3", "solar-pro3"), ("solar-pro3.1", "solar-pro3"),
                              ("solar-open2@q4_k_m", "solar-open2")):
            assert self._upstage_ctx(variant) == self._upstage_ctx(bare), variant
        assert self._upstage_ctx("solar-mini") < MINIMUM_CONTEXT_LENGTH
        assert self._upstage_ctx("solar-pro3") < family

        # Ids merely containing "solar", and open-weight Solar ids, are not Solar API lineups.
        for model in ("ft:solar-news-correction", "acme-solar-foo", "upstage/solar-10.7b-instruct"):
            assert self._upstage_ctx(model) != family, model

    def test_explicit_solar_key_beats_the_family_default(self):
        with patch.dict(DEFAULT_CONTEXT_LENGTHS, {"solar-foo": 300_000}):
            assert self._upstage_ctx("solar-foo") == 300_000
            assert self._upstage_ctx("solar-foo-260101") == 300_000
            assert self._upstage_ctx("solar-foo2") == DEFAULT_CONTEXT_LENGTHS["solar-"]

    def test_empty_model_uses_fallback_context(self):
        assert get_model_context_length("") == DEFAULT_FALLBACK_CONTEXT
        assert get_model_context_length(None) == DEFAULT_FALLBACK_CONTEXT  # type: ignore[arg-type]


# =========================================================================
# Custom endpoint model metadata
# =========================================================================

def _streamed(response):
    """A ``model_metadata_http.stream`` result: a context manager yielding *response*."""
    ctx = MagicMock()
    ctx.__enter__.return_value = response
    return ctx


class TestFetchEndpointModelMetadata:
    def setup_method(self):
        import agent.model_metadata as mm
        mm._endpoint_model_metadata_cache.clear()
        mm._endpoint_model_metadata_cache_time.clear()

    @pytest.mark.parametrize("status_code", [401, 403])
    def test_auth_failure_stops_after_first_candidate(self, status_code):
        import agent.model_metadata as mm

        response = MagicMock()
        response.status_code = status_code
        response.raise_for_status.side_effect = RuntimeError(str(status_code))
        ctx = _streamed(response)

        with patch("agent.model_metadata.model_metadata_http.stream", return_value=ctx) as mock_stream:
            result = mm.fetch_endpoint_model_metadata("https://custom.example/v1")

        assert result == {}
        mock_stream.assert_called_once()
        response.raise_for_status.assert_not_called()
        response.json.assert_not_called()
        ctx.__exit__.assert_called_once()

    def test_auth_failure_empty_result_is_cached(self):
        import agent.model_metadata as mm

        response = MagicMock()
        response.status_code = 401
        response.raise_for_status.side_effect = RuntimeError("401")
        ctx = _streamed(response)

        with patch("agent.model_metadata.model_metadata_http.stream", return_value=ctx) as mock_stream:
            first = mm.fetch_endpoint_model_metadata("https://custom.example/v1")
            second = mm.fetch_endpoint_model_metadata("https://custom.example/v1")

        assert first == second == {}
        mock_stream.assert_called_once()
        ctx.__exit__.assert_called_once()

    def test_not_found_still_tries_alternate_candidate(self):
        import agent.model_metadata as mm

        not_found = MagicMock()
        not_found.status_code = 404
        not_found.raise_for_status.side_effect = RuntimeError("404")
        success = MagicMock()
        success.status_code = 200
        success.json.return_value = {
            "data": [{"id": "test/model", "context_length": 32768}]
        }
        not_found_ctx, success_ctx = _streamed(not_found), _streamed(success)

        with patch(
            "agent.model_metadata.model_metadata_http.stream",
            side_effect=[not_found_ctx, success_ctx],
        ) as mock_stream:
            result = mm.fetch_endpoint_model_metadata("https://custom.example/v1")

        assert result["test/model"]["context_length"] == 32768
        assert [call.args[0] for call in mock_stream.call_args_list] == [
            "https://custom.example/v1/models",
            "https://custom.example/models",
        ]
        not_found.json.assert_not_called()
        not_found_ctx.__exit__.assert_called_once()
        success_ctx.__exit__.assert_called_once()

    def test_remote_probe_is_memoized_on_disk_across_processes(self, tmp_path, monkeypatch):
        """A fresh process (cleared in-memory cache) must answer from the disk
        memo within the TTL instead of re-probing the endpoint — the cost every
        one-shot Bot Mode DM hop paid on startup. Expired memos re-probe."""
        import agent.model_metadata as mm

        monkeypatch.setattr(
            mm, "_get_endpoint_metadata_cache_path", lambda: tmp_path / "endpoint_model_metadata.json"
        )
        success = MagicMock()
        success.status_code = 200
        success.json.return_value = {"data": [{"id": "test/model", "context_length": 32768}]}

        with patch("agent.model_metadata.model_metadata_http.stream", return_value=_streamed(success)) as mock_stream:
            assert mm.fetch_endpoint_model_metadata("https://custom.example/v1")["test/model"]["context_length"] == 32768
            # "New process": drop the in-memory cache only.
            mm._endpoint_model_metadata_cache.clear()
            mm._endpoint_model_metadata_cache_time.clear()
            assert mm.fetch_endpoint_model_metadata("https://custom.example/v1")["test/model"]["context_length"] == 32768
        mock_stream.assert_called_once()

        # Past the TTL the memo is stale and the endpoint is probed again.
        mm._endpoint_model_metadata_cache.clear()
        mm._endpoint_model_metadata_cache_time.clear()
        with patch("agent.model_metadata.time.time", return_value=time.time() + mm._ENDPOINT_MODEL_CACHE_TTL + 1), patch(
            "agent.model_metadata.model_metadata_http.stream", return_value=_streamed(success)
        ) as mock_stream:
            mm.fetch_endpoint_model_metadata("https://custom.example/v1")
        mock_stream.assert_called_once()


# =========================================================================
# Endpoint /v1/models context-window resolution
# =========================================================================

class TestEndpointContextResolution:
    """Context window read from an endpoint's own ``/v1/models`` listing."""

    def setup_method(self):
        import agent.model_metadata as mm
        mm._endpoint_model_metadata_cache.clear()
        mm._endpoint_model_metadata_cache_time.clear()


    @patch("agent.model_metadata.fetch_endpoint_model_metadata")
    def test_empty_model_never_fuzzy_matches_endpoint_catalog(self, mock_fetch):
        """An empty model name must not substring-match arbitrary catalog
        entries — '' is a substring of every key, so pre-fix it "matched"
        whatever the endpoint listed first (e.g. a 32K embedding model on
        the Nous portal) and poisoned the resolved context length."""
        import agent.model_metadata as mm
        mock_fetch.return_value = {
            "voyageai/voyage-code-4": {"context_length": 32_000},
            "x-ai/grok-4.6": {"context_length": 500_000},
        }
        assert mm._resolve_endpoint_context_length(
            "", "https://inference-api.nousresearch.com/v1"
        ) is None
        # Non-empty names still fuzzy-match.
        assert mm._resolve_endpoint_context_length(
            "grok-4.6", "https://inference-api.nousresearch.com/v1"
        ) == 500_000
        # Single-model endpoints still resolve even with an empty name.
        mock_fetch.return_value = {"only-model": {"context_length": 131_072}}
        assert mm._resolve_endpoint_context_length(
            "", "http://localhost:8080/v1"
        ) == 131_072

# =========================================================================
# get_model_context_length — resolution order
# =========================================================================

class TestGetModelContextLength:
    def test_no_base_url_skips_cache(self, tmp_path):
        """Without base_url, cache lookup is skipped."""
        cache_file = tmp_path / "cache.yaml"
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            save_context_length("custom/model", "http://local", 32768)
            # No base_url → cache skipped → falls to probe tier
            result = get_model_context_length("custom/model")
            assert result == CONTEXT_PROBE_TIERS[0]

    @patch("agent.model_metadata.fetch_endpoint_model_metadata")
    def test_custom_endpoint_metadata_beats_fuzzy_default(self, mock_endpoint_fetch):
        mock_endpoint_fetch.return_value = {
            "zai-org/GLM-5-TEE": {"context_length": 65536}
        }

        result = get_model_context_length(
            "zai-org/GLM-5-TEE",
            base_url="https://llm.chutes.ai/v1",
            api_key="test-key",
        )

        assert result == 65536

    @patch("agent.model_metadata.fetch_endpoint_model_metadata")
    def test_custom_endpoint_without_metadata_falls_back_to_catalog(self, mock_endpoint_fetch):
        """Custom endpoint with no metadata should fall back to the hardcoded
        catalog (not 256K) when the model name matches a known entry.

        Previously this returned CONTEXT_PROBE_TIERS[0] (256K) because the
        custom-endpoint branch short-circuited before the catalog lookup.
        See #38865.
        """
        mock_endpoint_fetch.return_value = {}

        # GLM-5-TEE resolves through DEFAULT_CONTEXT_LENGTHS (longest matching GLM key), not the generic default.
        result = get_model_context_length(
            "zai-org/GLM-5-TEE",
            base_url="https://llm.chutes.ai/v1",
            api_key="test-key",
        )
        from agent.model_metadata import DEFAULT_CONTEXT_LENGTHS, _longest_key_match
        assert result == _longest_key_match(DEFAULT_CONTEXT_LENGTHS, "zai-org/glm-5-tee")[1]


    # ── Local vs non-local Ollama context resolution (#63122) ──────────

    @patch("agent.model_metadata.get_cached_context_length", return_value=None)
    @patch("agent.model_metadata._resolve_endpoint_context_length", return_value=None)
    @patch("agent.model_metadata._query_ollama_api_show", return_value=131072)
    @patch("agent.model_metadata._query_local_context_length", return_value=32768)
    @patch("agent.model_metadata.is_local_endpoint", return_value=True)
    @patch("agent.model_metadata.save_context_length")
    @patch("agent.model_metadata._maybe_cache_local_context_length")
    def test_local_ollama_prefers_num_ctx_over_gguf(
        self,
        mock_maybe_cache, mock_save,
        mock_is_local, mock_local_ctx,
        mock_ollama_show, mock_resolve_ep,
        mock_cache,
    ):
        """Local Ollama: _query_local_context_length (num_ctx-first) must
        win over _query_ollama_api_show (GGUF-first).  The configured
        Modelfile num_ctx is the context value the local probe prefers;
        the GGUF training max can be larger and would create a false-safe
        window for compression (#63122)."""
        result = get_model_context_length(
            "my-model",
            base_url="http://localhost:11434",
        )
        assert result == 32768, (
            f"Expected configured Modelfile num_ctx (32768), got {result}. "
            "Local Ollama must prefer num_ctx over GGUF training max."
        )
        # The non-local-oriented probe must NOT fire when local probe succeeds
        mock_ollama_show.assert_not_called()
        # The local probe MUST be called exactly once
        mock_local_ctx.assert_called_once()

    def test_proxy_route_explicit_context_length_override_still_wins(self):
        """providers.<name>.models[].context_length beats the built-in tables on a custom route (#102644)."""
        custom = [{
            "name": "proxy", "base_url": "http://127.0.0.1:8317/v1", "api_mode": "chat_completions",
            "models": {"gpt-6-astra": {"context_length": 321_000}},
        }]
        ctx = get_model_context_length(
            "gpt-6-astra", base_url="http://127.0.0.1:8317/v1", provider="custom:proxy", custom_providers=custom,
        )
        assert ctx == 321_000


# =========================================================================
# _strip_provider_prefix — Ollama model:tag vs provider:model
# =========================================================================

class TestStripProviderPrefix:
    def test_known_provider_prefix_is_stripped(self):
        assert _strip_provider_prefix("magpie:my-model") == "my-model"
        assert _strip_provider_prefix("magpie:anthropic/claude-sonnet-4") == "anthropic/claude-sonnet-4"


    def test_http_urls_preserved(self):
        assert _strip_provider_prefix("http://example.com") == "http://example.com"
        assert _strip_provider_prefix("https://example.com") == "https://example.com"

    def test_registered_profile_name_and_alias_are_stripped(self, monkeypatch):
        import providers
        from providers.base import ProviderProfile

        monkeypatch.setattr(providers, "_REGISTRY", {})
        monkeypatch.setattr(providers, "_ALIASES", {})
        monkeypatch.setattr(providers, "_PROVIDER_LIST_CACHE", None)
        monkeypatch.setattr(providers, "_discovered", True)
        providers.register_provider(
            ProviderProfile(name="fake-provider", aliases=("fake-alias",))
        )

        assert _strip_provider_prefix("fake-provider:org/model") == "org/model"
        assert _strip_provider_prefix("fake-alias:org/model") == "org/model"

    def test_bundled_plugin_provider_prefix_is_stripped(self):
        assert _strip_provider_prefix("magpie:accounts/fireworks/models/foo") == (
            "accounts/fireworks/models/foo"
        )

    def test_unknown_provider_prefix_is_unchanged(self):
        assert _strip_provider_prefix("not-a-provider:org/model") == (
            "not-a-provider:org/model"
        )

    def test_ollama_model_tag_is_unchanged(self):
        assert _strip_provider_prefix("qwen3.5:27b") == "qwen3.5:27b"

    def test_ollama_model_tag_not_mangled_in_context_lookup(self):
        """Ensure 'qwen3.5:27b' is NOT reduced to '27b' during context length lookup.

        We mock a custom endpoint that knows 'qwen3.5:27b' — the full name
        must reach the endpoint metadata lookup intact.
        """
        with patch("agent.model_metadata.fetch_endpoint_model_metadata") as mock_ep, \
             patch("agent.model_metadata._is_custom_endpoint", return_value=True):
            mock_ep.return_value = {"qwen3.5:27b": {"context_length": 32768}}
            result = get_model_context_length(
                "qwen3.5:27b",
                base_url="http://localhost:11434/v1",
            )
        assert result == 32768


# =========================================================================
# Context probe tiers
# =========================================================================

class TestContextProbeTiers:
    def test_tiers_descending(self):
        for i in range(len(CONTEXT_PROBE_TIERS) - 1):
            assert CONTEXT_PROBE_TIERS[i] > CONTEXT_PROBE_TIERS[i + 1]


class TestGetNextProbeTier:
    def test_from_256k(self):
        assert get_next_probe_tier(CONTEXT_PROBE_TIERS[0]) == CONTEXT_PROBE_TIERS[1]


    def test_from_8k_returns_none(self):
        assert get_next_probe_tier(CONTEXT_PROBE_TIERS[-1]) is None


# =========================================================================
# Error message parsing
# =========================================================================

class TestParseContextLimitFromError:


    @pytest.mark.parametrize("msg,expected", [
        ("max_model_len 32768", 32768),
        ("max_model_len: 32768", 32768),
        ("max_model_len=32768", 32768),
        ("max_model_len (32768)", 32768),
        ("max_model_len is 32768", 32768),
        ("maximum model length 131072", 131072),
        ("maximum model length is 131072", 131072),
        ("maximum model length: 131072", 131072),
    ])
    def test_vllm_delimiter_variants(self, msg, expected):
        """vLLM emits the limit with various delimiters (space/colon/equals/
        paren/'is'). The parser must catch all of them — the original
        space-only patterns silently missed ':', '=', '(' and 'is' forms and
        fell through to None."""
        assert parse_context_limit_from_error(msg) == expected

    @pytest.mark.parametrize("msg,expected", [
        # Google Gemini/Gemma overflow phrasing (#57275): the limit follows
        # "supports up to"; the larger input count before it must NOT win.
        ("Unable to submit request because the input token count is 32825 "
         "but model only supports up to 32768. Reduce the input token count "
         "and try again.", 32768),
        ("input token count is 140000 but model only supports up to 131072", 131072),
        ("model supports up to 65536 tokens", 65536),
    ])
    def test_google_supports_up_to_variants(self, msg, expected):
        """Google's overflow error was previously unparseable — recovery kept
        the wrong window and burned its attempts (#57275, residual claim 5)."""
        assert parse_context_limit_from_error(msg) == expected

    def test_google_supports_up_to_recalibrates_window(self):
        from agent.model_metadata import get_context_length_from_provider_error

        msg = ("Unable to submit request because the input token count is "
               "32825 but model only supports up to 32768.")
        assert get_context_length_from_provider_error(msg, 131072) == 32768
        # Parsed limit not below current window → no recalibration.
        assert get_context_length_from_provider_error(msg, 32768) is None


    def test_output_cap_message_is_not_a_context_limit(self):
        """An output-cap error must never be cached as the context window (salvage #106769):
        the generic "limit ... of N" pattern matched Switchyard's message and clamped a
        >117K-context model to 16K on every later request."""
        from agent.model_metadata import (
            is_output_cap_error,
            parse_available_output_tokens_from_error,
        )

        msg = "max_tokens cannot exceed the configured model output limit of 16384"
        assert parse_context_limit_from_error(msg) is None
        assert parse_available_output_tokens_from_error(msg) == 16384
        assert is_output_cap_error(msg)
        # Genuine context messages still parse.
        assert parse_context_limit_from_error(
            "This model's maximum context length is 32768 tokens"
        ) == 32768


# =========================================================================
# Persistent context length cache
# =========================================================================

class TestContextLengthCache:


    def test_non_positive_lengths_never_persisted(self, tmp_path):
        """save_context_length must refuse 0/negative values — a persisted 0
        short-circuits step 1 (``0 is not None``) and poisons the whole
        resolution chain downstream (#25812)."""
        cache_file = tmp_path / "cache.yaml"
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            save_context_length("test/model", "http://x", 0)
            save_context_length("test/model", "http://x", -1)
            assert get_cached_context_length("test/model", "http://x") is None

    def test_non_positive_cached_entry_dropped_and_reresolved(self, tmp_path):
        """A pre-existing 0 entry (corrupted cache / manual edit) must be
        invalidated at step 1 and re-resolved instead of returned."""
        cache_file = tmp_path / "cache.yaml"
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            # Write the poison entry directly — save_context_length now refuses it.
            cache_file.write_text(
                "context_lengths:\n  test/model@http://x: 0\n", encoding="utf-8"
            )
            assert get_cached_context_length("test/model", "http://x") == 0
            result = get_model_context_length("test/model", base_url="http://x")
            assert result > 0
            assert get_cached_context_length("test/model", "http://x") != 0


    def test_null_context_lengths_key_returns_empty(self, tmp_path):
        """``context_lengths:`` with no value parses as None — must behave
        like an empty cache instead of crashing every caller (#47135)."""
        cache_file = tmp_path / "cache.yaml"
        cache_file.write_text("context_lengths:\n", encoding="utf-8")
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            assert get_cached_context_length("test/model", "http://x") is None
            # save must also survive the null key and repair the file
            save_context_length("test/model", "http://x", 32768)
            assert get_cached_context_length("test/model", "http://x") == 32768


    def test_idempotent_save(self, tmp_path):
        cache_file = tmp_path / "cache.yaml"
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            save_context_length("model", "http://x", 32768)
            save_context_length("model", "http://x", 32768)
            with open(cache_file, encoding="utf-8") as f:
                data = yaml.safe_load(f)
            assert len(data["context_lengths"]) == 1


    def test_cached_value_takes_priority(self, tmp_path):
        cache_file = tmp_path / "cache.yaml"
        with patch("agent.model_metadata._get_context_cache_path", return_value=cache_file):
            save_context_length("unknown/model", "http://local", 65536)
            assert get_model_context_length("unknown/model", base_url="http://local") == 65536


    def test_write_failure_leaves_existing_cache_intact(self, tmp_path, monkeypatch):
        """An interrupted write must not corrupt or wipe the existing cache.

        The old non-atomic ``open(path, "w")`` truncated the file before
        dumping, so a crash/kill mid-write left empty or partial YAML — and
        the next load swallowed the error and returned ``{}``, silently
        wiping EVERY persisted context length. The atomic temp-file +
        ``os.replace`` write leaves the previous file byte-for-byte intact
        when the swap fails.
        """
        import utils
        import agent.model_metadata as mm

        cache_file = tmp_path / "cache.yaml"
        monkeypatch.setattr(mm, "_get_context_cache_path", lambda: cache_file)

        # Seed a valid, populated cache.
        save_context_length("model-a", "http://a", 64000)
        original_bytes = cache_file.read_bytes()

        # Simulate a crash during the atomic swap step.
        def _boom(*_args, **_kwargs):
            raise OSError("simulated crash during atomic replace")

        monkeypatch.setattr(utils, "atomic_replace", _boom)

        # save_context_length is best-effort and swallows the error.
        save_context_length("model-b", "http://b", 128000)

        # Original file survives untouched — not truncated or emptied.
        assert cache_file.read_bytes() == original_bytes
        assert get_cached_context_length("model-a", "http://a") == 64000
        # The failed write must not leave a stray temp file behind.
        assert list(cache_file.parent.glob(".cache_*.tmp")) == []


class TestMoAContextLength:
    """MoA virtual provider resolves context from the aggregator slot, not 256K default."""

    def _write_moa_config(
        self, home, aggregator, custom_providers=None, providers=None
    ):
        import os
        os.makedirs(home, exist_ok=True)
        payload = {
            "moa": {
                "default_preset": "p",
                "presets": {
                    "p": {
                        "enabled": True,
                        "reference_models": [
                            {"provider": "magpie", "model": "gpt-5.5"}
                        ],
                        "aggregator": aggregator,
                    }
                },
            }
        }
        if custom_providers is not None:
            payload["custom_providers"] = custom_providers
        if providers is not None:
            payload["providers"] = providers
        with open(os.path.join(home, "config.yaml"), "w", encoding="utf-8") as f:
            yaml.safe_dump(payload, f)

    def test_moa_resolves_from_aggregator(self, tmp_path, monkeypatch):
        home = str(tmp_path / ".hermes")
        monkeypatch.setenv("HERMES_HOME", home)
        monkeypatch.setenv("MAGPIE_API_KEY", "sk-magpie")
        monkeypatch.setenv("MAGPIE_BASE_URL", "http://127.0.0.1:9/v1")  # closed port: no live listing
        self._write_moa_config(home, {"provider": "magpie", "model": "claude-opus-4.8"})

        # The MoA preset name + virtual base_url would otherwise fall through to
        # the 256K default; instead it mirrors the aggregator's real window.
        from hermes_cli.runtime_provider import resolve_runtime_provider
        agg_base = resolve_runtime_provider(requested="magpie")["base_url"]
        agg_ctx = get_model_context_length("claude-opus-4.8", base_url=agg_base, provider="magpie")
        moa_ctx = get_model_context_length("p", base_url="http://127.0.0.1/v1", provider="moa")
        assert moa_ctx == agg_ctx


    def test_moa_custom_context_configures_compressor_threshold(
        self, tmp_path, monkeypatch
    ):
        from agent.context_compressor import ContextCompressor

        configured_context = 600_000
        home = str(tmp_path / ".hermes")
        monkeypatch.setenv("HERMES_HOME", home)
        self._write_moa_config(
            home,
            {"provider": "custom:example", "model": "example-model"},
            providers={
                "example": {
                    "api": "http://127.0.0.1:1/v1",
                    "default_model": "example-model",
                    "models": {
                        "example-model": {
                            "context_length": configured_context,
                        },
                    },
                }
            },
        )

        with patch(
            "agent.model_metadata._resolve_endpoint_context_length",
            return_value=None,
        ) as endpoint_probe:
            compressor = ContextCompressor(
                model="p",
                base_url="http://127.0.0.1/v1",
                provider="moa",
                threshold_percent=0.50,
                quiet_mode=True,
            )

        assert compressor.context_length == configured_context
        assert compressor.threshold_tokens == configured_context // 2
        endpoint_probe.assert_not_called()


# =========================================================================
# Fallback diagnostic logging
# =========================================================================

class TestFallbackWarning:
    """When all 9 detection methods fail, the 10th fallback should log a
    warning so users with small-context models (8K, 32K) don't silently get
    256K and hit hard-to-debug API context-length errors.

    The warning is deduped per (model, base_url) — the fallback result is
    deliberately never cached, so without dedup it would repeat on every
    resolution (e.g. once per gateway message via session hygiene).
    """

    @pytest.fixture(autouse=True)
    def _reset_warned_set(self):
        from agent import model_metadata as mm
        mm._FALLBACK_WARNED.clear()
        yield
        mm._FALLBACK_WARNED.clear()

    @staticmethod
    def _patch_all_lookups():
        from contextlib import ExitStack
        stack = ExitStack()
        for target, value in [
            ("agent.model_metadata.get_cached_context_length", None),
            ("agent.model_metadata.fetch_endpoint_model_metadata", {}),
            ("agent.model_metadata._query_ollama_api_show", None),
            ("agent.model_metadata._endpoint_scoped_context_length", None),
            ("agent.model_metadata._resolve_endpoint_context_length", None),
        ]:
            stack.enter_context(patch(target, return_value=value))
        return stack

    def test_warning_emitted_on_fallback(self, caplog):
        import logging

        with self._patch_all_lookups():
            with caplog.at_level(logging.WARNING, logger="agent.model_metadata"):
                result = get_model_context_length(
                    "totally-unknown-model-xyz",
                )

        assert result == DEFAULT_FALLBACK_CONTEXT
        # The warning must mention the model name and the config override hint.
        warning_msgs = [r for r in caplog.records if r.levelno == logging.WARNING]
        assert any("totally-unknown-model-xyz" in r.getMessage() for r in warning_msgs)
        assert any("model.context_length" in r.getMessage() for r in warning_msgs)

    def test_warning_fires_once_per_model(self, caplog):
        """Repeated resolutions of the same unknown model warn only once."""
        import logging

        with self._patch_all_lookups():
            with caplog.at_level(logging.WARNING, logger="agent.model_metadata"):
                for _ in range(3):
                    get_model_context_length("totally-unknown-model-xyz")

        fallback_warnings = [
            r for r in caplog.records
            if r.levelno == logging.WARNING and "falling back" in r.getMessage()
        ]
        assert len(fallback_warnings) == 1

    def test_warning_emitted_on_custom_endpoint_fallback(self, caplog):
        """The sibling step-3b fallback (custom/local endpoint, probes down,
        no catalog match) is the same silent-256K bug class and must warn too."""
        import logging

        with self._patch_all_lookups(), \
             patch("agent.model_metadata._query_local_context_length", return_value=None):
            with caplog.at_level(logging.WARNING, logger="agent.model_metadata"):
                result = get_model_context_length(
                    "totally-unknown-model-xyz",
                    base_url="http://192.168.1.50:8080/v1",
                )

        assert result == DEFAULT_FALLBACK_CONTEXT
        warning_msgs = [r for r in caplog.records if r.levelno == logging.WARNING]
        assert any("totally-unknown-model-xyz" in r.getMessage() for r in warning_msgs)
        assert any("model.context_length" in r.getMessage() for r in warning_msgs)

    def test_no_warning_when_cached(self, caplog):
        """No fallback warning when the context length is found in the cache."""
        import logging

        with patch(
            "agent.model_metadata.get_cached_context_length",
            return_value=32_000,
        ):
            with caplog.at_level(logging.WARNING, logger="agent.model_metadata"):
                result = get_model_context_length(
                    "some-model",
                    base_url="http://127.0.0.1:1/v1",
                )

        assert result == 32_000
        fallback_warnings = [
            r for r in caplog.records
            if r.levelno == logging.WARNING and "falling back" in r.getMessage()
        ]
        assert len(fallback_warnings) == 0
