"""A plugin profile's mirrored ``hermes auth`` registry row: shape and place.

A provider that leaves core keeps its registry row by declaring it on its profile
(``registry_auth_type``, ``base_url_env_var``, ``registry_after``), and the alias keys the mirror
adds for it never count as separate providers.
"""

import pytest

from providers.base import ProviderProfile


@pytest.fixture
def plugin(monkeypatch):
    """Register a profile the way discovery does (providers layer + auth mirror) on registry copies."""
    import providers
    from hermes_cli import auth

    monkeypatch.setattr(providers, "_REGISTRY", dict(providers._REGISTRY))
    monkeypatch.setattr(providers, "_ALIASES", dict(providers._ALIASES))
    monkeypatch.setattr(providers, "_PROVIDER_LIST_CACHE", None, raising=False)
    monkeypatch.setattr("hermes_cli.auth_plugin_providers.PLUGIN_MIRRORED_PROVIDERS", set())
    # Restored in place: modules hold the dict itself (``from hermes_cli.auth import PROVIDER_REGISTRY``).
    saved = dict(auth.PROVIDER_REGISTRY)

    def _register(profile: ProviderProfile) -> ProviderProfile:
        from hermes_cli.auth_plugin_providers import register_plugin_provider

        providers.register_provider(profile)
        register_plugin_provider(profile)
        return profile

    yield _register
    auth.PROVIDER_REGISTRY.clear()
    auth.PROVIDER_REGISTRY.update(saved)


def test_profile_declares_its_registry_row_shape_and_place(plugin, monkeypatch):
    """registry_auth_type / base_url_env_var / registry_after produce the row a built-in would have
    had."""
    from hermes_cli import auth

    plugin(ProviderProfile(
        name="acme", display_name="Acme Cloud", aliases=("acme-alias",), env_vars=("ACME_TOKEN", "ACME_KEY"),
        base_url="https://acme.example/v1", auth_type="acme_flow", registry_auth_type="api_key",
        base_url_env_var="ACME_ENDPOINT", registry_after="nous"))

    row = auth.PROVIDER_REGISTRY["acme"]
    assert (row.id, row.name, row.auth_type, row.inference_base_url) == (
        "acme", "Acme Cloud", "api_key", "https://acme.example/v1")
    assert (row.api_key_env_vars, row.base_url_env_var) == (("ACME_TOKEN", "ACME_KEY"), "ACME_ENDPOINT")
    ids = list(auth.PROVIDER_REGISTRY)
    assert ids[ids.index("nous") + 1] == "acme"
