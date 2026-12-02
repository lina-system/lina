"""Regression tests for issue #81952 — aux free default.

The auxiliary lane's BUILT-IN OpenRouter fallback model (used only when the
user never set ``auxiliary.openrouter_model``) must be a ``:free`` SKU — the
paid ``google/gemini-3.6-flash`` default meant silent real spend on a lane the
user never opted into.
"""


class TestAuxiliaryOpenrouterDefaultIsFree:
    def test_builtin_openrouter_default_is_free_sku(self):
        from agent import auxiliary_client as ac

        assert ac._is_free_model(ac._OPENROUTER_MODEL), (
            "the built-in auxiliary OpenRouter fallback model must be a :free "
            "SKU — a paid built-in default is silent real spend (#81952)"
        )


    def test_user_configured_model_still_honored(self, monkeypatch):
        """auxiliary.openrouter_model from config wins over the built-in default."""
        from agent import auxiliary_client as ac

        monkeypatch.setattr(
            "hermes_cli.config.load_config_readonly",
            lambda: {"auxiliary": {"openrouter_model": "google/gemini-3.6-flash"}},
        )
        _free_only, model = ac._aux_openrouter_settings()
        assert model == "google/gemini-3.6-flash"
