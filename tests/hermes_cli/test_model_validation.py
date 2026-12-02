"""Tests for provider-aware `/model` validation in hermes_cli.models."""

import pytest
from unittest.mock import MagicMock, patch

from hermes_cli.models import fetch_api_models, parse_model_input, probe_api_models
from hermes_cli.models_validate import validate_requested_model


# -- helpers -----------------------------------------------------------------

FAKE_API_MODELS = [
    "anthropic/claude-opus-4.6",
    "anthropic/claude-sonnet-4.5",
    "openai/gpt-5.4-pro",
    "openai/gpt-5.4",
    "google/gemini-3-pro-preview",
]


def _validate(model, provider="openrouter", api_models=FAKE_API_MODELS, **kw):
    """Shortcut: call validate_requested_model with mocked API."""
    probe_payload = {
        "models": api_models,
        "probed_url": "http://localhost:11434/v1/models",
        "resolved_base_url": kw.get("base_url", "") or "http://localhost:11434/v1",
        "suggested_base_url": None,
        "used_fallback": False,
    }
    with patch("hermes_cli.models.fetch_api_models", return_value=api_models), \
         patch("hermes_cli.models.probe_api_models", return_value=probe_payload):
        return validate_requested_model(model, provider, **kw)


# -- parse_model_input -------------------------------------------------------

class TestParseModelInput:
    def test_plain_model_keeps_current_provider(self):
        provider, model = parse_model_input("anthropic/claude-sonnet-4.5", "openrouter")
        assert provider == "openrouter"
        assert model == "anthropic/claude-sonnet-4.5"


# -- fetch_api_models --------------------------------------------------------

class TestFetchApiModels:
    def test_returns_none_when_no_base_url(self):
        assert fetch_api_models("key", None) is None


    def test_probe_api_models_tries_v1_fallback(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        from threading import Thread

        calls = []

        class Catalog(BaseHTTPRequestHandler):
            def do_GET(self):
                calls.append(self.path)
                if self.path == "/v1/models":
                    body = b'{"data": [{"id": "local-model"}]}'
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                else:
                    self.send_error(404)

            def log_message(self, format, *args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Catalog) as server:
            worker = Thread(target=server.serve_forever)
            worker.start()
            try:
                base = f"http://127.0.0.1:{server.server_port}"
                probe = probe_api_models("key", base)
            finally:
                server.shutdown()
                worker.join()

        assert calls == ["/models", "/v1/models"]
        assert probe["models"] == ["local-model"]
        assert probe["resolved_base_url"] == base + "/v1"
        assert probe["used_fallback"] is True


class TestNormalizeOpencodeBaseUrl:
    """Symmetric /v1 normalization for OpenCode Zen / Go base URLs.

    Regression for the 'only minimax works on opencode-go' bug: switching into
    an anthropic-routed model strips /v1 from the base URL and that stripped
    URL gets persisted to model.base_url; every later chat_completions model
    (glm, deepseek, kimi) then POSTed to https://opencode.ai/zen/go/chat/completions
    — a 404 (the marketing site).  The normalizer must heal a stripped URL.
    """

    def test_non_opencode_provider_untouched(self):
        from hermes_cli.models import normalize_opencode_base_url
        assert normalize_opencode_base_url(
            "openrouter", "chat_completions", "https://openrouter.ai/api"
        ) == "https://openrouter.ai/api"


class TestNormalizeOpencodeBaseUrlFamilyPath:
    """A carried-over base_url is healed on the FAMILY path segment (``/zen`` vs ``/zen/go``), not
    just ``/v1`` (#112600): ``model.base_url`` pinned to the Zen relay survived a switch to
    ``opencode-go`` and every request 401'd ("Model mimo-v2.5 is not supported")."""

    @pytest.mark.parametrize("provider, api_mode, url, expected", [
        ("opencode-go", "chat_completions", "https://opencode.ai/zen/v1", "https://opencode.ai/zen/go/v1"),
        ("opencode-zen", "chat_completions", "https://opencode.ai/zen/go/v1", "https://opencode.ai/zen/v1"),
        # A self-hosted OPENCODE_*_BASE_URL proxy has no family path to rewrite.
        ("opencode-go", "chat_completions", "https://gateway.internal.example/zen/v1", "https://gateway.internal.example/zen/v1"),
        # Non-/zen paths on the real host keep the pre-existing /v1 behaviour.
        ("opencode-go", "chat_completions", "https://opencode.ai/api", "https://opencode.ai/api/v1"),
        # A custom provider merely NAMED after a family declared its relay explicitly: no family
        # heal, but still the family's /v1 handling.
        ("opencode-zen-bridge", "chat_completions", "https://opencode.ai/zen/go/v1", "https://opencode.ai/zen/go/v1"),
        ("opencode-go-bridge", "chat_completions", "https://opencode.ai/zen/go", "https://opencode.ai/zen/go/v1"),
        # The host check is on the hostname, so a port does not defeat the heal; query survives.
        ("opencode-go", "chat_completions", "https://opencode.ai:443/zen/v1", "https://opencode.ai:443/zen/go/v1"),
    ])
    def test_family_path_follows_the_resolved_provider(self, provider, api_mode, url, expected):
        from hermes_cli.models import normalize_opencode_base_url
        assert normalize_opencode_base_url(provider, api_mode, url) == expected


# -- validate — format checks -----------------------------------------------

class TestValidateFormatChecks:
    def test_empty_model_rejected(self):
        result = _validate("")
        assert result["accepted"] is False
        assert "empty" in result["message"]


    def test_no_slash_model_still_probes_api(self):
        result = _validate("gpt-5.4", api_models=["gpt-5.4", "gpt-5.4-pro"])
        assert result["accepted"] is True
        assert result["persist"] is True

    def test_no_slash_model_rejected_if_not_in_api(self):
        result = _validate("gpt-5.4", api_models=["openai/gpt-5.4"])
        assert result["accepted"] is False
        assert result["persist"] is False
        assert "not found" in result["message"]


# -- validate — API found ----------------------------------------------------


# -- validate — API not found ------------------------------------------------

class TestValidateApiNotFound:

    def test_not_listed_rejects_with_suggestions(self):
        """A near-miss on an aggregator listing is rejected with the listed sibling offered, never
        silently swapped in (the user asked for 4.5, not 4.6)."""
        result = _validate("anthropic/claude-opus-4.5")
        assert result["accepted"] is False
        assert "corrected_model" not in result
        assert "anthropic/claude-opus-4.6" in result["message"]


# -- validate — the requested id is never rewritten -----------------------------

class TestRequestedIdIsNeverRewritten:
    """A selected id that is merely CLOSE to a catalog entry is the user's choice (a newer release,
    a dated snapshot, a qualifier), never a typo to "fix": the verdict may warn or reject, but no
    branch may return a different model under the user's label."""

    @pytest.mark.parametrize("requested, listing", [
        ("deepseek-v4.1-flash", ["deepseek-v4-flash-0731", "deepseek-v4-flash"]),   # custom endpoint (#mao)
        ("gemini-3.8-flash", ["gemini-3.6-flash", "gemini-3.6-pro"]),               # version bump (#101975)
        ("gpt5.3-codex", ["gpt-5.4", "gpt-5.3-codex"]),                             # genuine typo
    ])
    def test_live_listing_near_miss_keeps_requested_id(self, requested, listing):
        for provider, base_url in (("custom:hyper", "http://127.0.0.1:1/v1"), ("openrouter", None)):
            result = _validate(requested, provider, api_models=listing, base_url=base_url)
            assert "corrected_model" not in result
            assert result["recognized"] is False
            assert "Similar models" in (result["message"] or "") or listing[-1] in (result["message"] or "")

# -- probe_api_models — Cloudflare UA mitigation --------------------------------

class TestProbeApiModelsUserAgent:
    """Probing custom /v1/models must send a Hermes User-Agent.

    Some custom Claude proxies (e.g. ``packyapi.com``) sit behind Cloudflare with
    Browser Integrity Check enabled. The default ``Python-urllib/3.x`` signature
    is rejected with HTTP 403 ``error code: 1010``, which ``probe_api_models``
    swallowed into ``{"models": None}``, surfacing to users as a misleading
    "Could not reach the ... API to validate ..." error — even though the
    endpoint is reachable and the listing exists.
    """

    def _make_mock_response(self, body: bytes):
        mock_resp = MagicMock()
        mock_resp.__enter__ = MagicMock(return_value=mock_resp)
        mock_resp.__exit__ = MagicMock(return_value=False)
        mock_resp.read = MagicMock(return_value=body)
        return mock_resp

    def test_probe_sends_hermes_user_agent(self):
        from unittest.mock import patch

        body = b'{"data":[{"id":"claude-opus-4.7"}]}'
        with patch(
            "hermes_cli.models._urlopen_model_catalog_request",
            return_value=self._make_mock_response(body),
        ) as mock_urlopen:
            result = probe_api_models("sk-test", "https://example.com/v1")

        assert result["models"] == ["claude-opus-4.7"]
        # The urlopen call receives a Request object as its first positional arg
        req = mock_urlopen.call_args[0][0]
        ua = req.get_header("User-agent")  # urllib title-cases header names
        assert ua, "probe_api_models must send a User-Agent header"
        assert ua.startswith("hermes-cli/"), (
            f"User-Agent must advertise hermes-cli, got {ua!r}"
        )
        # Must not fall back to urllib's default — that's what Cloudflare 1010 blocks.
        assert not ua.startswith("Python-urllib")

    def test_probe_user_agent_sent_without_api_key(self):
        """UA must be present even for endpoints that don't need auth."""
        from unittest.mock import patch

        body = b'{"data":[]}'
        with patch(
            "hermes_cli.models._urlopen_model_catalog_request",
            return_value=self._make_mock_response(body),
        ) as mock_urlopen:
            probe_api_models(None, "https://example.com/v1")

        req = mock_urlopen.call_args[0][0]
        ua = req.get_header("User-agent")
        assert ua and ua.startswith("hermes-cli/")
        # No Authorization was set, but UA must still be present.
        assert req.get_header("Authorization") is None


# -- validate — custom endpoint fallback when /models is unreachable (#12220) --

class TestValidateCustomUnreachableFallback:
    """A custom proxy without GET /models must not brick `/model` switches (#12220)."""

    def _validate(self, model, provider, models, **kw):
        probe = {"models": models, "probed_url": "http://localhost:8000/v1/models",
                 "resolved_base_url": "http://localhost:8000/v1", "suggested_base_url": None, "used_fallback": False}
        with patch("hermes_cli.models.probe_api_models", return_value=probe):
            return validate_requested_model(model, provider, api_key="k", base_url="http://localhost:8000/v1", **kw)

    @pytest.mark.parametrize("provider", ["custom", "custom:myproxy"])
    def test_unreachable_catalog_persists_unverified(self, provider):
        result = self._validate("my-proxy-model", provider, models=None)
        assert (result["accepted"], result["persist"], result["recognized"]) == (True, True, False)
        assert "accepted without verification" in result["message"]

    def test_reachable_catalog_stays_authoritative(self):
        assert self._validate("my-model", "custom", models=["my-model"])["recognized"] is True

# -- validate — profile-owned catalog is authoritative (#116667) ----------------

class TestProfileCatalogAuthoritative:
    """A profile that points ``models_url`` at its own catalog endpoint (relay re-shape,
    #101705) owns validation: the generic ``{base_url}/models`` listing may expose a
    different product line that this deployment cannot serve, so a miss in the
    profile-owned catalog must not be turned into an acceptance by that generic
    listing (#116667). Unavailable/empty profile catalogs keep the generic fallback."""

    @pytest.fixture
    def relay_profile(self, monkeypatch):
        import providers
        from providers.base import ProviderProfile

        profile = ProviderProfile(
            name="relay-owned-catalog", auth_type="api_key",
            env_vars=("RELAY_TEST_KEY",), base_url="https://relay.example.invalid/v1",
            models_url="https://relay.example.invalid/catalog",
        )
        monkeypatch.setitem(providers._REGISTRY, profile.name, profile)
        return profile

    def test_model_only_in_generic_listing_is_rejected(self, relay_profile):
        """Profile catalog: ["plan/model-1"]; generic /models: ["other-vendor/model-a"];
        requested "other-vendor/model-a" — the generic hit must not accept it."""
        with patch("hermes_cli.models.provider_model_ids", return_value=["plan/model-1"]):
            result = _validate(
                "other-vendor/model-a", "relay-owned-catalog", api_models=["other-vendor/model-a"])
        assert result["accepted"] is False
        assert result["persist"] is False
        assert "plan/model-1" in result["message"]

    def test_unavailable_profile_catalog_keeps_generic_fallback(self, relay_profile):
        """The profile's own catalog unreachable/empty (e.g. no credentials yet):
        the generic listing stays the validator, as before (#116667's carve-out)."""
        with patch("hermes_cli.models.fetch_api_models", return_value=["other-vendor/model-a"]), \
             patch("hermes_cli.models.provider_model_ids", return_value=[]):
            result = validate_requested_model(
                "other-vendor/model-a", "relay-owned-catalog", api_key="k")
        assert result["accepted"] is True
        assert result["recognized"] is True

    def test_nebius_relay_base_url_validates_against_relay_listing(self, monkeypatch):
        """A configured relay base URL must decide Nebius Token Factory validation (#121388)."""
        relay_base_url = "https://relay.example.invalid/v1"
        calls = []

        def fetch_relay_models(_api_key, base_url, **_kwargs):
            calls.append(base_url)
            return ["relay-only/model"] if base_url == relay_base_url else ["canonical-only/model"]

        monkeypatch.setattr("hermes_cli.models.provider_model_ids", lambda _provider: ["canonical-only/model"])
        monkeypatch.setattr("hermes_cli.models.fetch_api_models", fetch_relay_models)

        result = validate_requested_model(
            "relay-only/model", "nebius-token-factory", api_key="k", base_url=relay_base_url)

        assert result["accepted"] is True
        assert result["recognized"] is True
        assert calls == [relay_base_url]


# -- validate — whitespace in self-hosted / user-configured ids --------------

def _spaces_message(result) -> bool:
    return "spaces" in (result.get("message") or "")


class TestModelIdWhitespace:
    """Cloud catalogs reject whitespace. Self-hosted providers and a user-configured
    base_url may serve ids that contain it. The picker must not offer an id this
    validator will refuse."""

    def test_cloud_providers_reject_whitespace(self):
        for provider, model in (
            ("anthropic", "claude opus"),
            ("openrouter", "anthropic/claude opus"),
            ("openai", "gpt 5.4"),
        ):
            result = _validate(model, provider=provider)
            assert result["accepted"] is False
            assert result["persist"] is False
            assert result["message"] == "Model names cannot contain spaces."

    def test_cloud_stock_base_url_still_rejects_whitespace(self):
        for provider, base_url in (
            ("anthropic", "https://api.anthropic.com"),
            ("openai", "https://api.openai.com/v1"),
            ("openrouter", "https://openrouter.ai/api/v1"),
        ):
            result = _validate("claude opus", provider=provider, base_url=base_url)
            assert result["accepted"] is False, provider
            assert _spaces_message(result), provider

    def test_custom_provider_accepts_listed_id_with_spaces(self):
        result = _validate(
            "My Custom Model", provider="custom", api_models=["My Custom Model"],
            base_url="http://127.0.0.1:8000/v1")
        assert result["accepted"] is True
        assert result["recognized"] is True
        assert result["persist"] is True

    def test_named_custom_endpoint_accepts_listed_id_with_spaces(self):
        result = _validate(
            "Go reasoning", provider="custom:omniroute", api_models=["Go reasoning"],
            base_url="http://127.0.0.1:20128/v1")
        assert result["accepted"] is True
        assert result["recognized"] is True

    def test_self_hosted_aliases_accept_listed_ids_with_whitespace(self):
        for provider in ("vllm", "local"):
            model = "Meta Llama 3.1 8B"
            result = _validate(
                model, provider=provider, api_models=[model],
                base_url="http://127.0.0.1:8000/v1")
            assert result["accepted"] is True, provider
            assert not _spaces_message(result), provider

    def test_user_configured_base_url_accepts_listed_id_with_spaces(self):
        """A router with its own slug is not ``custom``; the base_url is the exemption."""
        result = _validate(
            "Go reasoning", provider="omniroute", api_models=["Go reasoning"],
            base_url="http://127.0.0.1:20128/v1", api_key="sk-test")
        assert result["accepted"] is True
        assert result["recognized"] is True
        assert not _spaces_message(result)

    def test_tab_in_cloud_id_is_still_rejected(self):
        result = _validate("claude\topus", provider="anthropic")
        assert result["accepted"] is False
        assert result["message"] == "Model names cannot contain spaces."


def test_picker_payload_omits_ids_the_validator_rejects_for_whitespace():
    """Desktop model.options is this payload. A cloud row must not offer a spaced id;
    a self-hosted row and a user-configured base_url row must keep theirs."""
    from hermes_cli.inventory import ConfigContext, build_models_payload

    rows = [
        {
            "slug": "anthropic", "name": "Anthropic", "is_current": False,
            "is_user_defined": False, "models": ["claude-opus-4.6", "claude opus"],
            "total_models": 2, "source": "curated",
        },
        {
            "slug": "omniroute", "name": "OmniRoute", "is_current": False,
            "is_user_defined": True, "models": ["Go reasoning", "plain-id"],
            "total_models": 2, "source": "user-config",
            "api_url": "http://127.0.0.1:20128/v1",
        },
        {
            "slug": "vllm", "name": "vLLM", "is_current": False,
            "is_user_defined": False, "models": ["Meta Llama 3.1 8B"],
            "total_models": 1, "source": "local",
        },
    ]
    ctx = ConfigContext(
        current_provider="anthropic", current_model="claude-opus-4.6",
        current_base_url="", user_providers={}, custom_providers=[])
    with patch("hermes_cli.model_switch.list_authenticated_providers", return_value=rows), \
         patch("hermes_cli.inventory._moa_provider_row", return_value=None):
        payload = build_models_payload(ctx)
    by_slug = {row["slug"]: row["models"] for row in payload["providers"]}
    assert "claude opus" not in by_slug["anthropic"]
    assert "claude-opus-4.6" in by_slug["anthropic"]
    assert "Go reasoning" in by_slug["omniroute"]
    assert "Meta Llama 3.1 8B" in by_slug["vllm"]
