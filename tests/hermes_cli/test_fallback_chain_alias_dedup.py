"""Test that fallback-chain identity dedup normalizes provider aliases.

A provider can appear under two ids that are the same backend: the canonical
id (`custom`) and an alias (`vllm`, a local OpenAI-compatible server name).
`_entry_identity` must collapse these to one identity so the fallback chain
does not keep two routes to the same backend (which shifts the chain by one
slot and lets an alias slip past the same-backend skip).
"""

from hermes_cli.fallback_config import get_fallback_chain


def _entry(provider, model, base_url=""):
    entry = {"provider": provider, "model": model}
    if base_url:
        entry["base_url"] = base_url
    return entry


def test_fallback_chain_dedups_canonical_id_and_alias():
    config = {
        "fallback_providers": [
            _entry("custom", "local-model", "http://127.0.0.1:9/v1"),
            # ``vllm`` is an alias of ``custom`` (same backend). It must not add a
            # second slot in the chain.
            _entry("vllm", "local-model", "http://127.0.0.1:9/v1"),
            _entry("magpie", "claude-sonnet-4"),
        ]
    }

    chain = get_fallback_chain(config)

    # The two custom ids describe the same backend; expect a single slot.
    providers = [e["provider"] for e in chain]
    assert providers == ["custom", "magpie"], providers
