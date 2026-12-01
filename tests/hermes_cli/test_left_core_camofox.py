"""Camofox left core: the in-use predicate reads which browser backend core selected for a home, and
core keeps Camofox's env out of children.

Real config/.env files under temp homes.
"""

from __future__ import annotations

from pathlib import Path

import pytest

import hermes_cli.left_core_migration as lcm
import hermes_yaml as yaml


@pytest.fixture(autouse=True)
def _fresh(monkeypatch, tmp_path):
    for name in ("CAMOFOX_URL", "BROWSER_CDP_URL"):
        monkeypatch.delenv(name, raising=False)
    managed = tmp_path / "managed"
    managed.mkdir()
    monkeypatch.setenv("HERMES_MANAGED_DIR", str(managed))


def _home(tmp_path: Path, name: str = "home", *, env: str = "", config: dict | None = None) -> Path:
    home = tmp_path / name
    home.mkdir(parents=True)
    if env:
        (home / ".env").write_text(env, encoding="utf-8")
    if config is not None:
        (home / "config.yaml").write_text(yaml.safe_dump(config), encoding="utf-8")
    return home


@pytest.mark.parametrize(("env", "config", "in_use"), [
    ("CAMOFOX_URL=http://localhost:9377\n", None, True),                       # A: the address alone selected it
    ("", None, False),                                                          # B
    ("", {"browser": {"cloud_provider": "camofox"}}, True),
    # browser.camofox settings never selected Camofox: without an address core ran browser_exec.
    ("", {"browser": {"camofox": {"managed_persistence": True, "user_id": "me"}}}, False),
    ("CAMOFOX_URL=http://localhost:9377\n", {"browser": {"camofox": {"managed_persistence": True}}}, True),
    # A stored selection decides alone; a CDP endpoint won over Camofox.
    ("CAMOFOX_URL=http://localhost:9377\n", {"browser": {"cloud_provider": "browserbase"}}, False),
    ("CAMOFOX_URL=http://localhost:9377\n", {"browser": {"use_gateway": True}}, False),
    ("CAMOFOX_URL=http://localhost:9377\n", {"browser": {"cdp_url": "ws://127.0.0.1:9222"}}, False),
    ("CAMOFOX_URL=http://localhost:9377\nBROWSER_CDP_URL=ws://127.0.0.1:9222\n", None, False),
])
def test_camofox_in_use_reads_core_selection(tmp_path, env, config, in_use):
    assert lcm.camofox_in_use(_home(tmp_path, env=env, config=config)) is in_use


def test_managed_env_url_counts(tmp_path):
    (tmp_path / "managed" / ".env").write_text("CAMOFOX_URL=http://camofox:9377\n", encoding="utf-8")
    assert lcm.camofox_in_use(_home(tmp_path)) is True


def test_process_env_url_counts_only_for_the_launch_home(tmp_path, monkeypatch):
    launch = _home(tmp_path, "launch")
    secondary = _home(tmp_path, "profiles/work")
    monkeypatch.setenv("HERMES_HOME", str(launch))
    monkeypatch.setenv("CAMOFOX_URL", "http://localhost:9377")
    assert lcm.camofox_in_use(launch) is False
    assert lcm.camofox_in_use(launch, process_env=True) is True
    assert lcm.camofox_in_use(secondary, process_env=True) is False


def test_camofox_env_stays_out_of_children():
    """With the plugin absent no manifest declares CAMOFOX_*: core keeps stripping them."""
    from tools.environments import local_env_policy as policy
    assert "CAMOFOX_URL" in policy._build_provider_env_blocklist()
    assert "CAMOFOX_API_KEY" in policy._ALWAYS_STRIP_KEYS
