"""Regression test for the api_mode a /model switch to a generic relay reports."""

from unittest.mock import patch

from hermes_cli.model_switch import switch_model

_MOCK_VALIDATION = {
    "accepted": True,
    "persist": True,
    "recognized": True,
    "message": None,
}

# models.dev as the live catalog serves it: Meta's Model API is keyed ``meta``, the id the
# bundled ``meta-ai`` plugin also claims as an alias. Tests seed the registry instead of
# fetching it, so provider resolution never depends on the network or today's catalog.
_MODELS_DEV_WITH_META = {
    "meta": {"id": "meta", "name": "Meta", "env": ["META_MODEL_API_KEY"],
             "api": "https://api.meta.ai/v1", "models": {}},
}


def _run_openai_switch(
    raw_input: str,
    current_provider: str = "openrouter",
    current_model: str = "anthropic/claude-opus-4.8",
    explicit_provider: str = "openrouter",
    runtime_api_mode: str = "chat_completions",
    runtime_base_url: str = "https://api.openai.com/v1",
    models_dev_registry: dict | None = None,
):
    """Run switch_model with OpenAI-direct mocks and return the result."""
    registry = _MODELS_DEV_WITH_META if models_dev_registry is None else models_dev_registry
    with (
        patch("agent.models_dev.fetch_models_dev", lambda *a, **k: registry),
        patch("hermes_cli.model_switch.resolve_alias", return_value=None),
        patch("hermes_cli.model_switch.list_provider_models", return_value=[]),
        patch(
            "hermes_cli.runtime_provider.resolve_runtime_provider",
            return_value={
                "api_key": "sk-test",
                "base_url": runtime_base_url,
                "api_mode": runtime_api_mode,
            },
        ),
        patch(
            "hermes_cli.models_validate.validate_requested_model",
            return_value=_MOCK_VALIDATION,
        ),
        patch("hermes_cli.model_switch.get_model_info", return_value=None),
        patch("hermes_cli.model_switch.get_model_capabilities", return_value=None),
        patch("hermes_cli.models.detect_provider_for_model", return_value=None),
    ):
        return switch_model(
            raw_input=raw_input,
            current_provider=current_provider,
            current_model=current_model,
            explicit_provider=explicit_provider,
        )


def test_generic_relay_not_clobbered_on_meta_switch():
    """A generic relay switch reports chat_completions."""
    result = _run_openai_switch(
        raw_input="some-model",
        current_provider="meta",
        current_model="muse-spark-1.2",
        explicit_provider="openrouter",
        runtime_api_mode="chat_completions",
        runtime_base_url="https://generic.example.com/v1",
    )
    assert result.success
    assert result.api_mode == "chat_completions"
