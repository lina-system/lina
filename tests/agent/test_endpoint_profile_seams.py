"""Generic endpoint seams (``hostnames`` via ``providers.profile_for_host`` + the L3 fields/hooks) through a fake relay profile.

The relay is not any shipped provider: the contract is that a profile claiming an endpoint controls its
message-level reasoning carriers, and that nothing leaks onto endpoints it does not claim.
"""

from types import SimpleNamespace

import pytest

from providers.base import ProviderProfile

RELAY = "https://relay.example/v1"
OTHER = "https://other.example/v1"


class _RelayProfile(ProviderProfile):
    def replay_message_carriers(self, values, *, model, base_url):
        return {"blob": values["blob"]} if values.get("blob") else {}


@pytest.fixture
def relay(request):
    import providers

    profile = _RelayProfile(
        name="relay-fake", hostnames=("relay.example",), message_carrier_opaque="blob", message_carrier_text="blob_text",
    )
    providers.list_providers()  # discovery first, so the fixture registration is not shadowed
    providers.register_provider(profile)

    def _cleanup():
        providers._REGISTRY.pop(profile.name, None)
        providers._PROVIDER_LIST_CACHE = None

    request.addfinalizer(_cleanup)
    return profile


def test_declared_carriers_are_captured_and_replayed_only_on_the_claimed_endpoint(relay):
    from agent.reasoning_carriers import CARRIER_TYPE, carrier_record, shape_wire_carriers

    record = carrier_record(SimpleNamespace(blob="B", blob_text="T"))
    assert record == {"type": CARRIER_TYPE, "blob": "B", "blob_text": "T"}
    assistant = {"role": "assistant", "content": "x", "blob": "B", "reasoning_details": [record]}
    on_relay = shape_wire_carriers([assistant], model="m", base_url=RELAY)[0]
    elsewhere = shape_wire_carriers([assistant], model="m", base_url=OTHER)[0]
    assert on_relay["blob"] == "B" and "blob_text" not in on_relay and "reasoning_details" not in on_relay
    assert "blob" not in elsewhere and "reasoning_details" not in elsewhere


def test_persisted_carrier_keys_of_an_uninstalled_plugin_never_reach_the_wire():
    """No registered profile declares ``blob`` (its plugin is gone): the record's own keys are still stripped."""
    from agent.reasoning_carriers import CARRIER_TYPE, shape_wire_carriers

    record = {"type": CARRIER_TYPE, "blob": "B"}
    assistant = {"role": "assistant", "content": "x", "blob": "B", "reasoning_details": [record]}
    wire = shape_wire_carriers([assistant], model="m", base_url=RELAY)[0]
    assert wire == {"role": "assistant", "content": "x"}
    assert assistant["reasoning_details"] == [record]  # history is never mutated
