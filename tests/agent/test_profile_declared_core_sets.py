"""Core sets that used to name one provider now come from the registered provider profiles.

Each contract runs through a fake, non-built-in profile: whatever a profile declares (an ambient
credential, a message-level reasoning carrier, its name) is what core honours, with no provider
named in core.
"""

from __future__ import annotations

from unittest.mock import patch

from providers.base import ProviderProfile

ACME = ProviderProfile(name="acme-cloud", aliases=("acme",), base_url="https://api.acme.test/v1",
                       ambient_credentials=True, message_carrier_opaque="acme_sig",
                       message_carrier_text="acme_thoughts")
PLAIN = ProviderProfile(name="plain-key", base_url="https://api.plain.test/v1")
_PROFILES = {p.name: p for p in (ACME, PLAIN)}


def _catalog_down(_name):
    raise RuntimeError("catalog unavailable")


def test_ambient_credential_profile_keeps_identity_when_catalog_fails():
    import agent.auxiliary_client as ac

    with patch("hermes_cli.providers.get_provider", side_effect=_catalog_down), \
            patch("hermes_cli.runtime_provider._get_named_custom_provider", return_value=None), \
            patch("providers.get_provider_profile", side_effect=_PROFILES.get):
        assert ac._preserve_provider_with_base_url("acme-cloud") is True
        assert ac._preserve_provider_with_base_url("plain-key") is False


def test_declared_message_carriers_are_unpriced():
    from agent.message_metadata import unpriced_replay_fields
    from agent.model_metadata import estimate_messages_tokens_rough

    plain = {"role": "assistant", "content": "ok"}
    carried = {**plain, "acme_sig": "S" * 4000, "acme_thoughts": "T" * 4000}
    with patch("providers.list_providers", return_value=[ACME, PLAIN]):
        assert {"acme_sig", "acme_thoughts"} <= unpriced_replay_fields()
        assert estimate_messages_tokens_rough([carried]) == estimate_messages_tokens_rough([plain])
    with patch("providers.list_providers", return_value=[PLAIN]):
        fresh = {**plain, "acme_sig": "s" * 4000, "acme_thoughts": "t" * 4000}  # new strings: no memo hit
        assert estimate_messages_tokens_rough([fresh]) > estimate_messages_tokens_rough([plain])
