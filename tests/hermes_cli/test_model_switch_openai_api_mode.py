"""Regression test for the api_mode a /model switch to a generic relay reports."""

from unittest.mock import patch

from hermes_cli.model_switch import switch_model

_MOCK_VALIDATION = {
    "accepted": True,
    "persist": True,
    "recognized": True,
    "message": None,
}



def _run_openai_switch(
    raw_input: str,
    current_provider: str = "openrouter",
    current_model: str = "anthropic/claude-opus-4.8",
    explicit_provider: str = "openrouter",
    runtime_api_mode: str = "chat_completions",
    runtime_base_url: str = "https://api.openai.com/v1",
):
    """Run switch_model with OpenAI-direct mocks and return the result."""
    with (
        patch("hermes_cli.model_switch.resolve_alias", return_value=None),
        patch("hermes_cli.models.provider_model_ids", return_value=[]),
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
