"""Behavior contracts for the GPT-6 Sol/Terra/Luna registration (the 5.6 tier successors).

Invariant tests only, no list snapshots. They pin what would silently regress:

1. `/model gpt` still lands on the flagship: Astra outranks Sol, Sol outranks
   Terra/Luna, and every GPT-6 tier outranks its 5.6 predecessor.
2. gpt-6.1-sol resolves context and pricing like its tier.
"""

from hermes_cli.model_switch import _model_sort_key


def test_model_gpt_resolves_flagship_across_gpt6_tiers():
    models = ["gpt-6-luna", "gpt-5.6-sol", "gpt-6-sol", "gpt-6-astra"]
    models.sort(key=lambda m: _model_sort_key(m, "gpt"))
    assert models[:2] == ["gpt-6-astra", "gpt-6-sol"]
    assert models.index("gpt-6-luna") < models.index("gpt-5.6-sol")


def test_gpt61_sol_resolves_context_and_pricing_like_its_tier():
    from agent.model_metadata import DEFAULT_CONTEXT_LENGTHS
    from agent.usage_pricing import _OFFICIAL_DOCS_PRICING

    assert DEFAULT_CONTEXT_LENGTHS["gpt-6.1-sol"] == DEFAULT_CONTEXT_LENGTHS["gpt-6-sol"]
    base = _OFFICIAL_DOCS_PRICING[("openai", "gpt-6.1-sol")]
    assert _OFFICIAL_DOCS_PRICING[("openai", "gpt-6.1-sol-pro")] is base
    assert base.cache_read_cost_per_million == base.input_cost_per_million / 20  # 5%, not 6 Sol's 10%
