"""Behavior contracts for the GPT-5.6 (Sol/Terra/Luna) registration.

Invariant tests only — no list snapshots (per the no-change-detector-tests
policy). Version/tier sorting: the flagship Sol must outrank Terra/Luna and the
whole 5.6 series must outrank 5.5, so `/model gpt` resolves to the flagship
rather than an alphabetical-first cheap tier.
"""

from hermes_cli.model_switch import _model_sort_key


class TestGpt56SortInvariants:
    def test_sol_outranks_terra_and_luna(self):
        models = ["gpt-5.6-luna", "gpt-5.6-terra", "gpt-5.6-sol"]
        models.sort(key=lambda m: _model_sort_key(m, "gpt"))
        assert models[0] == "gpt-5.6-sol"


    def test_base_sol_outranks_sol_pro_for_alias_default(self):
        # "-pro" high-effort variants parse as suffix "sol-pro" (rank 1), so
        # `/model gpt` defaults to base Sol rather than the high-effort mode.
        models = ["gpt-5.6-sol-pro", "gpt-5.6-sol"]
        models.sort(key=lambda m: _model_sort_key(m, "gpt"))
        assert models[0] == "gpt-5.6-sol"
