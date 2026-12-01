"""``hermes_cli.left_core_migration``: the in-use predicates that say whether a home used a feature
that left core.

Real config/.env files under a temp home.
"""

from __future__ import annotations

from pathlib import Path

import pytest

import hermes_cli.left_core_migration as lcm


@pytest.fixture(autouse=True)
def _fresh(monkeypatch):
    monkeypatch.delenv("HASS_TOKEN", raising=False)


def _home(tmp_path: Path, name: str = "home", *, env: str = "", config: str = "") -> Path:
    home = tmp_path / name
    home.mkdir(parents=True)
    if env:
        (home / ".env").write_text(env, encoding="utf-8")
    if config:
        (home / "config.yaml").write_text(config, encoding="utf-8")
    return home


# The uncommented platform_toolsets block cli-config.yaml.example carried (the homeassistant row from
# 1aa7badb3c until fb9fc8a3dd). The installers (install.sh, install.ps1, the Docker hook) and
# `hermes doctor` seed config.yaml from that file, so the block alone says nothing about use.
_EXAMPLE_PLATFORM_TOOLSETS = (
    "platform_toolsets:\n"
    "  cli: [hermes-cli]\n"
    "  telegram: [hermes-telegram]\n"
    "  discord: [hermes-discord]\n"
    "  whatsapp: [hermes-whatsapp]\n"
    "  slack: [hermes-slack]\n"
    "  signal: [hermes-signal]\n"
    "  homeassistant: [hermes-homeassistant]\n"
    "  qqbot: [hermes-qqbot]\n"
    "  yuanbao: [hermes-yuanbao]\n"
    "  teams: [hermes-teams]\n"
    "  google_chat: [hermes-google_chat]\n"
)


@pytest.mark.parametrize(("env", "config"), [
    ("HASS_TOKEN=abc\n", ""),
    ("", "platforms:\n  homeassistant:\n    enabled: true\n"),
    ("", "gateway:\n  platforms:\n    homeassistant:\n      enabled: true\n"),
    ("", "platforms:\n  homeassistant:\n    token: inline-token\n"),
    ("", "platform_toolsets:\n  cli: [hermes-cli, homeassistant]\n"),
    ("", "toolsets: [hermes-cli, homeassistant]\n"),
    # The Home Assistant row counts once the platform itself is on.
    ("", "platforms:\n  homeassistant:\n    enabled: true\n"
         "platform_toolsets:\n  homeassistant: [hermes-homeassistant]\n"),
])
def test_homeassistant_in_use_matches_what_core_activated(tmp_path, env, config):
    assert lcm.homeassistant_in_use(_home(tmp_path, env=env, config=config)) is True


@pytest.mark.parametrize(("env", "config"), [
    ("", ""),
    ("HASS_TOKEN=\n", ""),
    ("", "platforms:\n  homeassistant:\n    enabled: false\n    token: t\n"),
    ("", "platform_toolsets:\n  cli: [hermes-cli]\n"),
    ("OPENAI_API_KEY=sk\n", "platforms:\n  telegram:\n    enabled: true\n"),
    # The platform's own row only scoped Home Assistant's own sessions, which need the platform on.
    ("", "platform_toolsets:\n  homeassistant: [hermes-homeassistant]\n"),
    ("", _EXAMPLE_PLATFORM_TOOLSETS),
])
def test_homeassistant_not_in_use(tmp_path, env, config):
    assert lcm.homeassistant_in_use(_home(tmp_path, env=env, config=config)) is False


_JSON_ON = '{"platforms": {"homeassistant": {"enabled": true, "token": "t"}}}'


@pytest.mark.parametrize(("gateway_json", "config", "in_use"), [
    (_JSON_ON, "", True),
    ("", "gateway:\n  homeassistant:\n    enabled: true\n    token: t\n", True),
    ("", "gateway:\n  platforms:\n    homeassistant:\n      enabled: true\n      token: t\n"
         "platforms:\n  homeassistant:\n    extra:\n      url: http://ha.local\n", True),
    (_JSON_ON, "platforms:\n  homeassistant:\n    enabled: false\n", False),
])
def test_in_use_reads_the_platform_config_the_gateway_loader_merged(tmp_path, gateway_json, config, in_use):
    """legacy gateway.json, gateway.<platform> shorthand and nested+top-level blocks enabled core's
    adapter; the last explicit ``enabled`` (here config.yaml over gateway.json) still wins."""
    home = _home(tmp_path, config=config)
    if gateway_json:
        (home / "gateway.json").write_text(gateway_json, encoding="utf-8")
    assert lcm.homeassistant_in_use(home) is in_use


def test_process_env_token_counts_only_for_the_active_home(tmp_path, monkeypatch):
    home = _home(tmp_path)
    monkeypatch.setenv("HASS_TOKEN", "from-systemd")
    assert lcm.homeassistant_in_use(home) is False
    assert lcm.homeassistant_in_use(home, process_env=True) is True


@pytest.mark.parametrize(("auth_json", "config", "in_use"), [
    ('{"providers": {"spotify": {"refresh_token": "r"}}}', "", True),
    ('{"providers": {"spotify": {"access_token": "a"}}}', "", True),
    ("", "platform_toolsets:\n  cli: [hermes-cli, spotify]\n", True),
    ('{"providers": {"spotify": {"client_id": "only-the-app"}}}', "", False),
    ('{"providers": {"nous": {"access_token": "a"}}}', "platform_toolsets:\n  cli: [hermes-cli]\n", False),
])
def test_spotify_in_use_is_a_stored_login_or_the_toolset(tmp_path, auth_json, config, in_use):
    """Core's Spotify tools were opt-in and login-gated: a login in auth.json or the toolset selected is
    use; an app client id alone (or another provider's login) is not."""
    home = _home(tmp_path, config=config)
    if auth_json:
        (home / "auth.json").write_text(auth_json, encoding="utf-8")
    assert lcm.spotify_in_use(home) is in_use


_LANGFUSE_KEYS_ENV = "HERMES_LANGFUSE_PUBLIC_KEY=pk-lf-x\nHERMES_LANGFUSE_SECRET_KEY=sk-lf-x\n"


@pytest.mark.parametrize(("config", "managed", "in_use"), [
    ("plugins:\n  enabled: [observability/langfuse]\n", "", True),
    ("plugins:\n  enabled: [langfuse]\n", "", True),                   # legacy bare name the loader accepted
    ("plugins:\n  enabled: [observability/langfuse]\n  disabled: [langfuse]\n", "", False),  # disabled wins
    ("plugins:\n  enabled: [other]\n", "", False),
    ("", "", False),                                                   # keys alone: it was opt-in
    ("", "plugins:\n  enabled: [observability/langfuse]\n", True),     # an administrator's pinned list
])
def test_langfuse_in_use_is_the_bundled_plugin_enabled(tmp_path, monkeypatch, config, managed, in_use):
    home = _home(tmp_path, env=_LANGFUSE_KEYS_ENV, config=config)
    managed_dir = tmp_path / "managed"
    managed_dir.mkdir()
    if managed:
        (managed_dir / "config.yaml").write_text(managed, encoding="utf-8")
    monkeypatch.setenv("HERMES_MANAGED_DIR", str(managed_dir))
    assert lcm.langfuse_in_use(home) is in_use
