"""An admitted plugin provider is selectable in `hermes model` (#116408).

Residue after picker admission: `hermes model` had no flow for a plugin profile (selection was a silent
no-op).
"""

import pytest

from providers.base import ProviderProfile


@pytest.fixture
def plugin(monkeypatch):
    """Register *profile* the way plugin discovery does (providers registry + auth mirror), no leaks."""
    import providers
    from hermes_cli import auth
    from hermes_cli.auth_plugin_providers import PLUGIN_MIRRORED_PROVIDERS, register_plugin_provider

    monkeypatch.setattr(providers, "_REGISTRY", dict(providers._REGISTRY))
    monkeypatch.setattr(providers, "_ALIASES", dict(providers._ALIASES))
    monkeypatch.setattr(providers, "_PROVIDER_LIST_CACHE", None, raising=False)
    monkeypatch.setattr(auth, "PROVIDER_REGISTRY", dict(auth.PROVIDER_REGISTRY))
    mirrored = set(PLUGIN_MIRRORED_PROVIDERS)
    monkeypatch.setattr("hermes_cli.auth_plugin_providers.PLUGIN_MIRRORED_PROVIDERS", mirrored)

    def _register(profile: ProviderProfile) -> ProviderProfile:
        providers.register_provider(profile)
        register_plugin_provider(profile)
        return profile

    return _register


def test_hermes_model_routes_registered_plugin_profiles_to_the_generic_flow(plugin, monkeypatch, tmp_path):
    """Selecting an admitted OAuth plugin in `hermes model` persists config.model;
    an api_key profile still takes the api-key flow and an unknown slug stays a no-op."""
    from hermes_cli import main
    from hermes_cli import auth
    from hermes_cli.config import load_config

    plugin(ProviderProfile(name="example-oauth", auth_type="oauth_external",
                           base_url="https://example.invalid/v1", fallback_models=("oauth-a",)))
    plugin(ProviderProfile(name="example-key", auth_type="api_key", env_vars=("EXAMPLE_API_KEY",),
                           base_url="https://example.invalid/v1", fallback_models=("key-a",)))
    real_status = auth.get_auth_status
    monkeypatch.setattr(auth, "get_auth_status",
                        lambda pid: {"logged_in": True} if pid == "example-oauth" else real_status(pid))
    monkeypatch.setattr(main, "_offer_reasoning_after_pick", lambda *a, **k: None)
    monkeypatch.setattr(auth, "_prompt_model_selection", lambda models, **k: models[-1])
    api_key_flow_calls = []
    monkeypatch.setattr(main, "_model_flow_api_key_provider",
                        lambda config, pid, current="": api_key_flow_calls.append(pid))

    for slug, expected in (("example-oauth", ("oauth-a", "https://example.invalid/v1")),):
        monkeypatch.setattr(main, "_pick_provider", lambda *a, _s=slug, **k: _s)
        main.select_provider_and_model(args=None)
        model = load_config()["model"]
        assert (model["provider"], model["default"], model["base_url"]) == (slug, *expected)

    monkeypatch.setattr(main, "_pick_provider", lambda *a, **k: "example-key")
    main.select_provider_and_model(args=None)
    assert api_key_flow_calls == ["example-key"]
    monkeypatch.setattr(main, "_pick_provider", lambda *a, **k: "no-such-provider")
    main.select_provider_and_model(args=None)
    assert load_config()["model"]["provider"] == "example-oauth"
