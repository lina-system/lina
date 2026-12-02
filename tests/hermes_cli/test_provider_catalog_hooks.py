"""A provider profile's ``probe_models`` hook answers ``/models`` probes of its own endpoint, exercised
through a fake profile."""

from __future__ import annotations

import pytest

import providers
from hermes_cli import models
from providers.base import ProviderProfile


class _AcmeProfile(ProviderProfile):
    """Answers ``/models`` probes of its ``/inference`` route from its own catalog."""

    def probe_models(self, *, base_url, api_key=None, timeout=5.0):
        if "/inference" not in base_url:
            return None
        return ["acme-owned"], "https://catalog.acme.test/models", "https://catalog.acme.test"


def _acme(**fields) -> _AcmeProfile:
    return _AcmeProfile(name="acme-cat", auth_type="oauth_external", hostnames=("acme.test",), **fields)


@pytest.fixture()
def only_acme(monkeypatch):
    """Make *profile* the only registered provider for the catalog lookups core performs."""
    def install(profile):
        monkeypatch.setattr(providers, "get_provider_profile", lambda name: profile if name == profile.name else None)
        monkeypatch.setattr(providers, "list_providers", lambda: [profile])
        monkeypatch.setattr(providers, "profile_for_host", lambda url, metadata=False: profile if "acme.test" in url else None)
        return profile
    return install


def test_probe_models_hook_answers_its_endpoint_and_declines_others(only_acme, monkeypatch):
    only_acme(_acme())
    fetched = []

    def fake_get_json(url, *, timeout, headers=None, **kw):
        fetched.append(url)
        return {"data": [{"id": "generic-model"}]}

    monkeypatch.setattr(models, "_get_json", fake_get_json)

    owned = models.probe_api_models("k", "https://api.acme.test/inference")
    assert (owned["models"], owned["probed_url"], owned["resolved_base_url"]) == (
        ["acme-owned"], "https://catalog.acme.test/models", "https://catalog.acme.test")
    assert fetched == []

    generic = models.probe_api_models("k", "https://api.acme.test/v1")
    assert generic["models"] == ["generic-model"]
    assert fetched == ["https://api.acme.test/v1/models"]
