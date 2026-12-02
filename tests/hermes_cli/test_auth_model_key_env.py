"""Regression tests for #106336: Desktop-saved registry-provider credentials.

The Desktop settings UI persists a registry provider's API key as a credential
pointer — ``model.key_env`` in config.yaml → the env var in ``$HERMES_HOME/.env``
(e.g. ``HERMES_CUSTOM_DEEPSEEK_API_KEY``) — while keeping ``model.provider`` on
the registry id. Before the fix, ``_resolve_api_key_provider_secret`` consulted
only ``PROVIDER_REGISTRY[...].api_key_env_vars`` and silently ignored the
UI-saved key.
"""

from pathlib import Path

import pytest


@pytest.fixture
def hermes_home(tmp_path, monkeypatch):
    home = tmp_path / ".hermes"
    home.mkdir()
    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.delenv("DEEPSEEK_API_KEY", raising=False)
    monkeypatch.delenv("HERMES_CUSTOM_DEEPSEEK_API_KEY", raising=False)
    return home


def _write(home: Path, config: str, env: str) -> None:
    (home / "config.yaml").write_text(config, encoding="utf-8")
    (home / ".env").write_text(env, encoding="utf-8")


def test_model_key_env_pointer_is_honored_for_registry_provider(hermes_home):
    _write(
        hermes_home,
        "model:\n  default: some-model\n  provider: deepseek\n"
        "  key_env: HERMES_CUSTOM_DEEPSEEK_API_KEY\n",
        "HERMES_CUSTOM_DEEPSEEK_API_KEY=sk-desktop-saved\n",
    )
    from hermes_cli.auth import resolve_api_key_provider_credentials

    creds = resolve_api_key_provider_credentials("deepseek")
    assert creds["api_key"] == "sk-desktop-saved"
    assert creds["source"] == "HERMES_CUSTOM_DEEPSEEK_API_KEY"


def test_model_key_env_does_not_leak_across_providers(hermes_home):
    # model targets a DIFFERENT provider: its key_env must not be consulted for deepseek.
    _write(
        hermes_home,
        "model:\n  default: gpt-x\n  provider: openai\n"
        "  key_env: HERMES_CUSTOM_DEEPSEEK_API_KEY\n",
        "HERMES_CUSTOM_DEEPSEEK_API_KEY=sk-should-not-leak\n",
    )
    from hermes_cli.auth import resolve_api_key_provider_credentials

    creds = resolve_api_key_provider_credentials("deepseek")
    assert creds["api_key"] != "sk-should-not-leak"
