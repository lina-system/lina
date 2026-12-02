"""A ``fallback_providers`` entry's ``base_url`` must reach the client (#121359).

``try_activate_fallback`` forwards the entry's ``base_url`` to
``resolve_provider_client(explicit_base_url=...)``.  Every registry API-key provider honours
that override, but the two providers with their own resolver branches — ``anthropic`` and
``openrouter`` — dropped it and built the client on the vendor's canonical host, sending the
fallback turn (and the key) somewhere the user never configured.

These assert the RELATIONSHIP: given an explicit endpoint, the resolved client's base URL is
that endpoint. No live request is made; all hosts here are loopback/``.invalid``.
"""

from __future__ import annotations

from unittest.mock import MagicMock, patch

import pytest


@pytest.fixture(autouse=True)
def _clean_env(monkeypatch):
    for key in ("OPENAI_API_KEY", "OPENAI_BASE_URL", "ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN",
                "ANTHROPIC_BASE_URL", "OPENROUTER_API_KEY", "OPENROUTER_BASE_URL"):
        monkeypatch.delenv(key, raising=False)


_RELAY_ANTHROPIC = "http://127.0.0.1:9002/anthropic"
_RELAY_OPENROUTER = "http://127.0.0.1:9002/openrouter/v1"


def _client_base_url(client) -> str:
    for chain in (("base_url",), ("_real_client", "base_url"), ("_client", "base_url")):
        obj = client
        try:
            for attr in chain:
                obj = getattr(obj, attr)
            return str(obj)
        except AttributeError:
            continue
    return ""
