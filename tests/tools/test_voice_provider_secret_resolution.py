"""Tests for ``resolve_provider_secret`` — the single owner of STT/TTS
provider key resolution (#68003).

An explicit config.yaml value wins over env; env / ``.env`` resolve the key;
under a multiplexed gateway turn the profile secret scope stays authoritative.
"""

import pytest

from tools.tool_backend_helpers import resolve_provider_secret

@pytest.fixture(autouse=True)
def _clean_env(monkeypatch):
    for var in (
        "GROQ_API_KEY", "MISTRAL_API_KEY", "ELEVENLABS_API_KEY",
        "DEEPINFRA_API_KEY", "MINIMAX_API_KEY", "GEMINI_API_KEY",
        "GOOGLE_API_KEY", "XAI_API_KEY", "OPENAI_API_KEY",
        "VOICE_TOOLS_OPENAI_KEY",
    ):
        monkeypatch.delenv(var, raising=False)
    yield


@pytest.fixture(autouse=True)
def _no_dotenv(monkeypatch):
    """Keep the developer's real ~/.hermes/.env out of these tests."""
    import hermes_cli.config as config_mod

    monkeypatch.setattr(config_mod, "load_env", dict)
    yield


class TestEnvPrecedence:
    def test_env_resolves(self, monkeypatch):
        monkeypatch.setenv("ELEVENLABS_API_KEY", "env-key")
        assert resolve_provider_secret("ELEVENLABS_API_KEY", "elevenlabs") == "env-key"

    def test_env_getter_is_consulted(self):
        """Callers can pass their module-level get_env_value wrapper."""
        assert (
            resolve_provider_secret(
                "GROQ_API_KEY",
                "groq",
                env_getter=lambda name: "dotenv-key",
            )
            == "dotenv-key"
        )


class TestConfigPrecedence:
    def test_config_value_wins_over_env(self, monkeypatch):
        monkeypatch.setenv("MISTRAL_API_KEY", "env-key")
        assert (
            resolve_provider_secret(
                "MISTRAL_API_KEY", "mistral", config_value="cfg-key"
            )
            == "cfg-key"
        )


class TestMultiplexScope:
    """Under multiplexing the profile scope is authoritative."""

    @pytest.fixture(autouse=True)
    def _reset_multiplex(self):
        from agent import secret_scope as ss

        ss.set_multiplex_active(False)
        yield
        ss.set_multiplex_active(False)

    def test_scope_value_wins(self, monkeypatch):
        from agent import secret_scope as ss

        monkeypatch.setenv("MISTRAL_API_KEY", "sk-other-profile")
        ss.set_multiplex_active(True)
        token = ss.set_secret_scope({"MISTRAL_API_KEY": "sk-this-profile"})
        try:
            assert (
                resolve_provider_secret("MISTRAL_API_KEY", "mistral")
                == "sk-this-profile"
            )
        finally:
            ss.reset_secret_scope(token)

    def test_scope_miss_does_not_fall_through_to_env(self, monkeypatch):
        from agent import secret_scope as ss

        monkeypatch.setenv("MISTRAL_API_KEY", "sk-other-profile")
        ss.set_multiplex_active(True)
        token = ss.set_secret_scope({"UNRELATED": "x"})
        try:
            assert resolve_provider_secret("MISTRAL_API_KEY", "mistral") == ""
        finally:
            ss.reset_secret_scope(token)


class TestToolWiring:
    """The tools' module-level helpers delegate to the shared resolver."""

    def test_transcription_tools_delegates(self, monkeypatch):
        from tools import transcription_tools as tt

        monkeypatch.setenv("GROQ_API_KEY", "stt-key")
        assert tt._resolve_provider_key("GROQ_API_KEY", "groq") == "stt-key"
