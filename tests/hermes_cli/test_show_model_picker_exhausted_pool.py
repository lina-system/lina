"""The interactive CLI's main ``/model`` picker (``/model`` with no args) opens on the rows
``build_models_payload`` returns."""

from types import SimpleNamespace
from unittest.mock import MagicMock, patch

from hermes_cli.cli_model_switch_mixin import _show_model_picker


def _run_picker(payload_providers):
    captured: dict = {}

    def _fake_build(_ctx, **kwargs):
        captured.update(kwargs)
        return {"providers": payload_providers}

    cli = SimpleNamespace(model="some-model", provider="", _open_model_picker=MagicMock())
    ctx = SimpleNamespace(user_providers={}, custom_providers=[])
    with patch("hermes_cli.inventory.build_models_payload", side_effect=_fake_build):
        _show_model_picker(cli, ctx, force_refresh=False)
    return captured, cli


def test_show_model_picker_opens_on_payload_rows():
    providers = [{"slug": "deepseek", "models": ["gpt-5.6-sol"]}]
    captured, cli = _run_picker(providers)

    # The reasoning-effort step depends on the capability map.
    assert captured.get("capabilities") is True
    cli._open_model_picker.assert_called_once()
    assert cli._open_model_picker.call_args[0][0] is providers


def test_show_model_picker_usage_fallback_still_works():
    """Empty provider list keeps printing usage instead of opening the picker."""
    _captured, cli = _run_picker([])

    cli._open_model_picker.assert_not_called()
