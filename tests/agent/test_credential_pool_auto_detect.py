"""Reproduction test for issue #63425: Provider auto-detection discards credential pools.

When AIAgent is constructed with provider=None and a recognized endpoint URL,
the provider auto-detection works but the credential pool is discarded because
pool validation runs before URL-based provider inference.
"""
from types import SimpleNamespace
from unittest.mock import patch, MagicMock

import pytest


def _mock_client(api_key="test-key", base_url="https://api.anthropic.com"):
    c = MagicMock()
    c.api_key = api_key
    c.base_url = base_url
    c._default_headers = None
    return c


class TestCredentialPoolPreservedOnAutoDetect:
    """Issue #63425: credential pool should survive provider auto-detection."""
