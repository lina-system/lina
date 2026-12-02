"""The GUI model picker probes the current custom endpoint with the full timeout."""

from hermes_cli.inventory import build_model_options_payload, load_picker_context


def test_picker_visibility_keeps_the_full_custom_probe_budget(monkeypatch):
    """The picker build keeps the full live-probe budget for the current custom endpoint."""
    monkeypatch.setattr("hermes_cli.models.cached_provider_model_ids", lambda *_a, **_kw: [])
    monkeypatch.setattr("hermes_cli.models.provider_model_ids", lambda *_a, **_kw: [])
    monkeypatch.setattr("hermes_cli.models.fetch_api_models", lambda *_a, **_kw: None)
    monkeypatch.setattr("hermes_cli.models_local.fetch_ollama_local_models", lambda *_a, **_kw: None)

    def answers_after_1_5s(_api_key, _api_url, _native, _preserve, headers=None, timeout=5.0,
                           api_mode=None, **_kw):
        return ["slow-discovered-model"] if timeout >= 5.0 else None

    monkeypatch.setattr("hermes_cli.model_switch_providers._fetch_picker_live_models", answers_after_1_5s)
    ctx = load_picker_context().with_overrides(
        current_provider="custom", current_base_url="http://127.0.0.1:9999/v1", current_model="kept-model")

    rows = build_model_options_payload(ctx)["providers"]

    custom = next(r for r in rows if r["slug"] == "custom")
    assert "slow-discovered-model" in custom["models"]
