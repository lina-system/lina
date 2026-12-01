"""Picker admission for out-of-tree provider plugins with non-api-key auth types.

Regression: the CANONICAL_PROVIDERS auto-extend skipped every plugin profile whose ``auth_type``
was not ``api_key``, so an out-of-tree OAuth provider loaded, inferred and was invisible to
``/model``, ``hermes model`` and ``list_available_providers()``. Visibility is gated by credentials
downstream, so admission by slug is safe (#102421).
"""

import pytest


@pytest.mark.parametrize("auth_type", ["oauth_external", "oauth_device_code", "api_key"])
def test_plugin_profiles_are_admitted_by_slug_not_auth_type(auth_type):
    from providers.base import ProviderProfile
    from hermes_cli.models_catalog_static import CANONICAL_PROVIDERS, _plugin_provider_enters_picker

    assert _plugin_provider_enters_picker(ProviderProfile(name="acme-plugin", auth_type=auth_type)) is True
    # A plugin re-declaring a built-in slug is deduped, never doubled.
    assert _plugin_provider_enters_picker(ProviderProfile(name="deepseek", auth_type="api_key")) is False
    assert [p.slug for p in CANONICAL_PROVIDERS].count("deepseek") == 1
