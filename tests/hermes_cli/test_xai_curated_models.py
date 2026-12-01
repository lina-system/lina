"""Regression tests for xAI curated + models.dev picker-time merge."""

from unittest.mock import patch

from hermes_cli.models import (
    _PROVIDER_MODELS,
    provider_model_ids,
)






def test_xai_api_key_picker_merges_models_dev_when_live_unavailable():
    """Without a live /v1/models hit, xai uses the models.dev preferred path."""
    top = _PROVIDER_MODELS["xai"][0]
    mdev = ["grok-build-0.1", "grok-new-from-models-dev", top]
    with (
        patch(
            "hermes_cli.auth.resolve_api_key_provider_credentials",
            side_effect=Exception("no key"),
        ),
        patch("agent.models_dev.list_agentic_models", return_value=mdev) as mocked,
    ):
        models = provider_model_ids("xai")

    mocked.assert_called()
    assert "grok-new-from-models-dev" in models
    assert models[0] == top
