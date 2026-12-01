"""Tests for is_provider_explicitly_configured()."""

import json
import pytest


def _write_config(tmp_path, config: dict) -> None:
    hermes_home = tmp_path / "hermes"
    hermes_home.mkdir(parents=True, exist_ok=True)
    import hermes_yaml as yaml
    (hermes_home / "config.yaml").write_text(yaml.safe_dump(config))


def _write_auth_store(tmp_path, payload: dict) -> None:
    hermes_home = tmp_path / "hermes"
    hermes_home.mkdir(parents=True, exist_ok=True)
    (hermes_home / "auth.json").write_text(json.dumps(payload, indent=2))


@pytest.fixture(autouse=True)
def _clean_anthropic_env(monkeypatch):
    """Strip Anthropic env vars so CI secrets don't leak into tests."""
    for key in ("ANTHROPIC_API_KEY", "ANTHROPIC_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"):
        monkeypatch.delenv(key, raising=False)


def test_ambient_pool_source_does_not_count_as_explicit(tmp_path, monkeypatch):
    """gh_cli-seeded Copilot pool entries are ambient, not explicit config (#56974)."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path / "hermes"))
    monkeypatch.delenv("COPILOT_GITHUB_TOKEN", raising=False)
    monkeypatch.delenv("GH_TOKEN", raising=False)
    monkeypatch.delenv("GITHUB_TOKEN", raising=False)
    _write_auth_store(tmp_path, {
        "version": 1,
        "providers": {},
        "active_provider": None,
        "credential_pool": {
            "copilot": [{
                "id": "abc123",
                "source": "gh_cli",
                "auth_type": "api_key",
                "access_token": "ghu_sometoken",
            }],
        },
    })

    from hermes_cli.auth import is_provider_explicitly_configured
    assert is_provider_explicitly_configured("copilot") is False


def test_returns_true_when_moa_reference_slot_uses_provider(tmp_path, monkeypatch):
    """MoA advisor slots are explicit provider selections for auth gating."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path / "hermes"))
    _write_config(tmp_path, {
        "model": {"provider": "nous", "default": "hermes-4-405b"},
        "moa": {
            "presets": {
                "default": {
                    "reference_models": [
                        {"provider": "anthropic", "model": "claude-opus-4-8"},
                        {"provider": "opencode-go", "model": "glm-5.2"},
                    ],
                    "aggregator": {"provider": "nous", "model": "hermes-4-405b"},
                }
            }
        },
    })
    _write_auth_store(tmp_path, {"version": 1, "providers": {}, "active_provider": "nous"})

    from hermes_cli.auth import is_provider_explicitly_configured
    assert is_provider_explicitly_configured("anthropic") is True


def test_stale_env_pool_entry_does_not_count_when_var_unset(tmp_path, monkeypatch):
    """An env-seeded pool entry left in auth.json after the env var was removed
    must not mark the provider configured (#55790): the picker showed removed
    providers forever because the record existed even though no secret resolves."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path / "hermes"))
    monkeypatch.delenv("DEEPSEEK_API_KEY", raising=False)
    _write_auth_store(tmp_path, {
        "version": 1,
        "providers": {},
        "active_provider": None,
        "credential_pool": {
            "deepseek": [{
                "id": "aaa111",
                "source": "env:DEEPSEEK_API_KEY",
                "auth_type": "api_key",
            }],
        },
    })

    from hermes_cli.auth import is_provider_explicitly_configured
    assert is_provider_explicitly_configured("deepseek") is False


def test_profile_dotenv_key_counts_as_explicit_when_process_env_lacks_it(tmp_path, monkeypatch):
    """A DeepSeek key in a named profile's .env must count under that profile's
    secret scope even when os.environ (the launch profile) has no DeepSeek var.

    Desktop Settings → Model uses explicit_only, which filters through
    is_provider_explicitly_configured. os.getenv hid the keyed provider until
    Refresh models ran against the bot's own backend.
    """
    root = tmp_path / "hermes"
    studio = root / "profiles" / "content-studio"
    studio.mkdir(parents=True)
    (root / "config.yaml").write_text("model: {}\n")
    (studio / "config.yaml").write_text("model: {}\n")
    (studio / ".env").write_text("DEEPSEEK_API_KEY=sk-studio-deepseek-key\n")
    monkeypatch.setenv("HERMES_HOME", str(root))
    monkeypatch.delenv("DEEPSEEK_API_KEY", raising=False)

    from agent import secret_scope
    from tui_gateway import launch_profile_policy as lpp
    monkeypatch.setattr(secret_scope, "_MULTIPLEX_ACTIVE", False)
    monkeypatch.setattr(lpp, "_snapshot", None)

    from hermes_cli.auth import is_provider_explicitly_configured
    from hermes_cli.web_server_profiles import _config_profile_scope

    assert is_provider_explicitly_configured("deepseek") is False
    with _config_profile_scope("content-studio"):
        assert is_provider_explicitly_configured("deepseek") is True
    with _config_profile_scope(None):
        assert is_provider_explicitly_configured("deepseek") is False


def test_dotenv_key_counts_when_shell_exports_the_var_empty(tmp_path, monkeypatch):
    """The gate resolves through the same reader as the credential resolver
    (get_env_value_prefer_dotenv), so it agrees with the key that authenticates:
    an empty ``DEEPSEEK_API_KEY=`` inherited from the parent shell must not hide
    a real key in .env (#77007) — the resolver would use that key, so the picker
    must list the provider."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path / "hermes"))
    monkeypatch.setenv("DEEPSEEK_API_KEY", "")
    _write_config(tmp_path, {"model": {}})
    (tmp_path / "hermes" / ".env").write_text("DEEPSEEK_API_KEY=sk-dotenv-only-secret\n")

    from hermes_cli.auth import is_provider_explicitly_configured, resolve_api_key_provider_credentials
    assert resolve_api_key_provider_credentials("deepseek").get("api_key") == "sk-dotenv-only-secret"
    assert is_provider_explicitly_configured("deepseek") is True
