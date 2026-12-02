"""Tests for the hermes_cli models module."""

from unittest.mock import patch


class TestCustomEndpointModelSwitch:
    def test_switch_model_on_custom_endpoint_resolves_runtime(self):
        from hermes_cli.model_switch import switch_model

        with patch(
            "hermes_cli.runtime_provider.resolve_runtime_provider",
            return_value={
                "api_key": "new-key",
                "base_url": "https://custom.example/v1",
                "api_mode": "chat_completions",
            },
        ), patch(
            "hermes_cli.models_validate.validate_requested_model",
            return_value={
                "accepted": True,
                "persist": True,
                "recognized": True,
                "message": None,
            },
        ):
            result = switch_model(
                raw_input="my-model",
                current_provider="custom",
                current_model="old-model",
                current_base_url="https://old-custom.example/v1",
                current_api_key="old-key",
                user_providers={},
                custom_providers=[],
            )

        assert result.success is True
        assert result.base_url == "https://custom.example/v1"
        assert result.api_key == "new-key"
