"""Tests for user-defined providers (providers: dict) in /model.

These tests ensure that providers defined in the config.yaml ``providers:`` section
are properly resolved for model switching.
"""

import pytest
from hermes_cli.model_switch import switch_model
from hermes_cli import runtime_provider as rp


@pytest.fixture(autouse=True)
def _no_live_builtin_provider_probes(monkeypatch):
    """Keep picker tests offline: builtin-provider catalog fetches hit the network."""
    monkeypatch.setattr("hermes_cli.models.fetch_api_models", lambda *_a, **_kw: None)
    monkeypatch.setattr(
        "hermes_cli.models.cached_provider_model_ids", lambda *_a, **_kw: []
    )
    monkeypatch.setattr(
        "hermes_cli.models.provider_model_ids", lambda *_a, **_kw: []
    )


# =============================================================================
# Tests for _get_named_custom_provider with providers: dict
# =============================================================================


# =============================================================================
# Integration test for switch_model with user providers
# =============================================================================

def test_switch_model_resolves_user_provider_credentials(monkeypatch, tmp_path):
    """/model switch should resolve credentials for providers: dict providers."""
    import hermes_yaml as yaml
    
    config = {
        "providers": {
            "local-ollama": {
                "api": "http://localhost:11434/v1",
                "name": "Local Ollama",
                "default_model": "minimax-m2.7:cloud",
            }
        }
    }
    
    config_file = tmp_path / "config.yaml"
    config_file.write_text(yaml.safe_dump(config))
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    
    # Mock validation to pass
    monkeypatch.setattr(
        "hermes_cli.models_validate.validate_requested_model",
        lambda *a, **k: {"accepted": True, "persist": True, "recognized": True, "message": None}
    )
    
    result = switch_model(
        raw_input="kimi-k2.5:cloud",
        current_provider="local-ollama",
        current_model="minimax-m2.7:cloud",
        current_base_url="http://localhost:11434/v1",
        is_global=False,
        user_providers=config["providers"],
    )

    assert result.success is True
    assert result.error_message == ""


# =============================================================================
# Regression: providers: dict ``transport`` field must be honored
# =============================================================================


# =============================================================================
# Regression: user_providers override for private models not listed by /v1/models
# =============================================================================

_REJECTED_VALIDATION = {
    "accepted": False,
    "persist": False,
    "recognized": False,
    "message": "not found",
}


def _run_user_provider_override_case(
    *,
    slug,
    name,
    base_url,
    models,
    raw_input,
):
    """Run ``switch_model`` with a private user provider and a rejected API check.

    The bug in PR #17964 was that ``user_providers`` was treated like a list,
    so private models listed in ``models:`` never triggered the override path.
    These tests keep the validation failure in place and prove the config list
    still wins for both dict- and list-shaped ``models`` entries.
    """
    from unittest.mock import patch

    user_providers = {
        slug: {
            "name": name,
            "api": base_url,
            "discover_models": False,
            "models": models,
        }
    }

    with patch("hermes_cli.model_switch.resolve_alias", return_value=None), \
         patch("hermes_cli.model_switch.list_provider_models", return_value=[]), \
         patch("hermes_cli.model_switch.normalize_model_for_provider", side_effect=lambda model, provider: model), \
         patch("hermes_cli.models_validate.validate_requested_model", return_value=_REJECTED_VALIDATION), \
         patch("hermes_cli.models.detect_provider_for_model", return_value=None), \
         patch("hermes_cli.model_switch.get_model_info", return_value=None), \
         patch("hermes_cli.model_switch.get_model_capabilities", return_value=None), \
         patch("hermes_cli.runtime_provider.resolve_runtime_provider", return_value={"api_key": "***", "base_url": base_url, "api_mode": "plugin_dialect"}):
        return switch_model(
            raw_input=raw_input,
            current_provider=slug,
            current_model="old-model",
            current_base_url=base_url,
            user_providers=user_providers,
            custom_providers=[],
        )


# =============================================================================
# Section 3 no-auth live discovery (PR #29575)
# =============================================================================

def test_cli_picker_provider_select_reads_the_disk_cached_catalog(monkeypatch):
    """Selecting a provider row with no curated models in the classic CLI picker must read the
    disk-cached live catalog (like the gateway pickers), not the blocking ``provider_model_ids``
    probe, which can walk several slow fallbacks (#27989)."""
    from types import SimpleNamespace
    import cli as cli_mod

    seen = []
    monkeypatch.setattr("hermes_cli.models.cached_provider_model_ids",
                        lambda slug, *_a, **_k: seen.append(slug) or ["gpt-5.4"])
    monkeypatch.setattr("hermes_cli.models.provider_model_ids",
                        lambda *_a, **_k: pytest.fail("provider select must not run the live probe inline"))
    self_ = SimpleNamespace(
        _model_picker_state={"stage": "provider", "selected": 0,
                             "providers": [{"slug": "example", "name": "Example", "models": []}]},
        _invalidate=lambda **_k: None,
        _close_model_picker=lambda: pytest.fail("picker closed"),
    )
    cli_mod.HermesCLI._handle_model_picker_selection.__get__(self_, SimpleNamespace)(persist_global=True)

    assert seen == ["example"]
    assert self_._model_picker_state["stage"] == "model"
    assert self_._model_picker_state["model_list"] == ["gpt-5.4"]
