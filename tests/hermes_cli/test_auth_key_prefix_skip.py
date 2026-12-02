"""Regression tests for #93593: a malformed provider key in .env must not
be sent as the credential.

Before the fix, ``_resolve_api_key_provider_secret`` returned the FIRST env
value that passed ``has_usable_secret`` (length + placeholder check only), so
an obviously malformed OPENROUTER_API_KEY (e.g. a truncated paste or another
provider's key) in ~/.hermes/.env produced opaque
``401 Missing Authentication header`` errors.

The fix:
- providers with a declared key prefix (KNOWN_PROVIDER_KEY_PREFIXES) skip
  env values that don't match, with a WARNING naming the env var, and fall
  through to the next env var;
- providers WITHOUT a declared prefix are fail-open (unchanged behavior).
"""

import logging
from pathlib import Path

import pytest


def _make_pconfig(provider_id, env_vars=None):
    from hermes_cli.auth import ProviderConfig
    return ProviderConfig(
        id=provider_id,
        name=provider_id.title(),
        auth_type="api_key",
        api_key_env_vars=tuple(env_vars or [f"{provider_id.upper()}_API_KEY"]),
    )


@pytest.fixture
def isolated_hermes_home(tmp_path, monkeypatch):
    home = tmp_path / ".hermes"
    home.mkdir()
    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    monkeypatch.setenv("HERMES_HOME", str(home))
    for key in ["OPENROUTER_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY"]:
        monkeypatch.delenv(key, raising=False)
    return home


def _write_env_file(home: Path, **kwargs) -> None:
    lines = [f"{k}={v}" for k, v in kwargs.items()]
    (home / ".env").write_text("\n".join(lines) + "\n")


class TestMalformedEnvKeySkipped:
    """Declared-prefix mismatch in .env → warn + fall through."""

    def test_malformed_env_key_returns_empty(
        self, isolated_hermes_home, caplog
    ):
        """Malformed env key → empty result, never the bad key."""
        _write_env_file(isolated_hermes_home, OPENROUTER_API_KEY="sk-proj-wrong-provider-key")

        from hermes_cli.auth import _resolve_api_key_provider_secret
        with caplog.at_level(logging.WARNING):
            key, source = _resolve_api_key_provider_secret(
                provider_id="openrouter",
                pconfig=_make_pconfig("openrouter"),
            )
        assert key == ""
        assert source == ""


class TestNoDeclaredPrefixUnaffected:
    """Providers without a declared prefix keep today's fail-open behavior."""

    def test_undeclared_provider_env_key_returned_verbatim(self, isolated_hermes_home):
        _write_env_file(isolated_hermes_home, DEEPSEEK_API_KEY="totally-unknown-format-key")

        from hermes_cli.auth import _resolve_api_key_provider_secret
        key, source = _resolve_api_key_provider_secret(
            provider_id="deepseek",
            pconfig=_make_pconfig("deepseek"),
        )
        assert key == "totally-unknown-format-key"
        assert source == "DEEPSEEK_API_KEY"


class TestValidEnvKeyStillWins:
    """A valid env key resolves."""

    def test_valid_openrouter_env_key_wins(self, isolated_hermes_home):
        _write_env_file(isolated_hermes_home, OPENROUTER_API_KEY="sk-or-v1-env-key-wins")

        from hermes_cli.auth import _resolve_api_key_provider_secret
        key, source = _resolve_api_key_provider_secret(
            provider_id="openrouter",
            pconfig=_make_pconfig("openrouter"),
        )
        assert key == "sk-or-v1-env-key-wins"
        assert source == "OPENROUTER_API_KEY"

    def test_second_env_var_wins_when_first_is_malformed(self, isolated_hermes_home):
        """Malformed first env var falls through to a valid SECOND env var."""
        _write_env_file(
            isolated_hermes_home,
            OPENROUTER_API_KEY="malformed-first-var",
            OPENROUTER_KEY="sk-or-v1-second-var-good",
        )

        from hermes_cli.auth import _resolve_api_key_provider_secret
        key, source = _resolve_api_key_provider_secret(
            provider_id="openrouter",
            pconfig=_make_pconfig(
                "openrouter", env_vars=["OPENROUTER_API_KEY", "OPENROUTER_KEY"]
            ),
        )
        assert key == "sk-or-v1-second-var-good"
        assert source == "OPENROUTER_KEY"
