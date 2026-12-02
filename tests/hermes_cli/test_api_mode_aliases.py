"""Legacy ``api_mode`` spellings must keep selecting the transport they named.

Regression coverage for the silent api_mode vocabulary break: earlier
releases accepted ``api_mode: openai`` on custom provider entries. The
canonical set consumed by ``agent_init`` is now {chat_completions,
plugin_dialect}, and ``hermes_cli.config._normalize_custom_provider_entry``
passed the raw string through, so ``agent_init``'s accepted-set check
dropped it and fell through to hostname detection.

For a host with a detection rule the provider silently switched transports
after an update and broke. See the #66543 discussion.

The fix canonicalizes known legacy/alias spellings through one shared map
(``_canonical_api_mode``). Unknown values still pass through unchanged so
existing invalid config behavior is untouched.
"""

from __future__ import annotations

import pytest

from hermes_cli.config import _canonical_api_mode, _normalize_custom_provider_entry


class TestCanonicalApiMode:
    """The shared alias map."""

    @pytest.mark.parametrize(
        "alias, canonical",
        [
            ("openai", "chat_completions"),
            ("OpenAI", "chat_completions"),
            (" openai ", "chat_completions"),
            ("openai_chat", "chat_completions"),
            ("chat-completions", "chat_completions"),
        ],
    )
    def test_alias_maps_to_canonical(self, alias, canonical):
        assert _canonical_api_mode(alias) == canonical

    @pytest.mark.parametrize(
        "canonical",
        ["chat_completions"],
    )
    def test_canonical_names_pass_through(self, canonical):
        assert _canonical_api_mode(canonical) == canonical

    def test_unknown_value_passes_through_unchanged(self):
        assert _canonical_api_mode("weird_thing") == "weird_thing"

    def test_every_alias_lands_in_the_valid_set(self):
        """Contract: aliasing must never produce a value the runtime rejects."""
        from hermes_cli.config import _API_MODE_ALIASES

        for target in _API_MODE_ALIASES.values():
            assert target == "chat_completions"


class TestNormalizedEntryCanonicalizes:
    """Config-side consumption: _normalize_custom_provider_entry."""

    def _entry(self, api_mode):
        return {
            "name": "relay",
            "api": "https://relay.example.invalid/v1",
            "api_mode": api_mode,
        }

    def test_legacy_openai_becomes_chat_completions(self):
        normalized = _normalize_custom_provider_entry(
            self._entry("openai"), provider_key="relay"
        )
        assert normalized["api_mode"] == "chat_completions"

    def test_canonical_value_unchanged(self):
        normalized = _normalize_custom_provider_entry(
            self._entry("plugin_dialect"), provider_key="relay"
        )
        assert normalized["api_mode"] == "plugin_dialect"

    def test_transport_key_also_canonicalized(self):
        entry = {
            "name": "relay",
            "api": "https://relay.example.invalid/v1",
            "transport": "openai",
        }
        normalized = _normalize_custom_provider_entry(entry, provider_key="relay")
        assert normalized["api_mode"] == "chat_completions"

