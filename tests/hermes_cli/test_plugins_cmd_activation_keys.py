"""Plugin activation reads the SAME key on every surface (#27548, #73131, #82898).

Runs the real ``hermes_cli.plugins_cmd`` status helpers against a temp HERMES_HOME and checks the
verdict through the loader's own gate (``plugins_discovery.gate_manifest``).
"""

from __future__ import annotations

import pytest

from hermes_cli import plugins_cmd
from hermes_cli.config import load_config, save_config
from hermes_cli.plugins_discovery import collect_directory_manifests, gate_manifest


def _write_plugin(root, rel, name, extra=""):
    d = root / rel
    d.mkdir(parents=True)
    (d / "plugin.yaml").write_text(f"name: {name}\nversion: '1.0'\n{extra}", encoding="utf-8")
    (d / "__init__.py").write_text("def register(ctx):\n    pass\n", encoding="utf-8")
    return d


@pytest.fixture
def home(tmp_path, monkeypatch):
    hermes_home = tmp_path / "hermes-home"
    hermes_home.mkdir()
    (hermes_home / "config.yaml").write_text("plugins:\n  enabled: []\n  disabled: []\n", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(hermes_home))
    return hermes_home


@pytest.fixture
def bundled(tmp_path, monkeypatch):
    root = tmp_path / "bundled"
    root.mkdir()
    monkeypatch.setenv("HERMES_BUNDLED_PLUGINS", str(root))
    return root


def test_plugin_in_both_lists_warns_instead_of_silent_debug_skip(home, bundled):
    """A plugin listed in both plugins.enabled and plugins.disabled loads nowhere silently (#131980):
    the disable still wins, but the gate must surface the contradiction at WARNING with both config
    keys named, instead of the DEBUG skip that is invisible during normal operation."""
    import logging

    _write_plugin(bundled, "obs/intake", "intake-probe")
    manifest = next(m for m in collect_directory_manifests() if m.name == "intake-probe")

    conflicting = gate_manifest(manifest, {"obs/intake"}, {"obs/intake"})
    assert conflicting.action == "placeholder"
    assert conflicting.error == "listed in both plugins.enabled and plugins.disabled — disabled wins"
    assert conflicting.log[0] == logging.WARNING
    assert "plugins.enabled" in conflicting.log[1] and "plugins.disabled" in conflicting.log[1]

    # Cross-form contradiction (path key in one list, manifest name in the other) is caught too —
    # the gate matches either identifier, so the warning must not depend on identical spelling.
    cross = gate_manifest(manifest, {"obs/intake"}, {"intake-probe"})
    assert cross.log[0] == logging.WARNING

    # A plain disable with no overlap stays a quiet DEBUG skip — no behavior change.
    plain = gate_manifest(manifest, {"obs/intake"}, {"other/plugin"})
    assert plain.error == "disabled via config" and plain.log[0] == logging.DEBUG


def test_status_reports_bundled_defaults_and_the_live_memory_provider(home, bundled):
    """Bundled backends (auto-load) and the plugin selected by ``memory.provider`` run without a
    ``plugins.enabled`` entry; status must not call them "not enabled" (#73131, #82898)."""
    _write_plugin(bundled, "web/firecrawl", "firecrawl", "kind: backend\n")
    _write_plugin(bundled, "fakemem", "fakemem", "kind: exclusive\n")
    cfg = load_config()
    cfg["memory"] = {"provider": "fakemem"}
    save_config(cfg)
    enabled, disabled = plugins_cmd._get_enabled_set(), plugins_cmd._get_disabled_set()
    active = plugins_cmd._category_active_names()

    by_key = {e[5]: e for e in plugins_cmd._discover_all_plugins()}
    for key in ("web/firecrawl", "fakemem"):
        name, _v, _d, _source, dir_path, _k = by_key[key]
        status = plugins_cmd._plugin_status(name, enabled, disabled, key=key, dir_path=dir_path, active=active)
        assert status == "enabled", key
    # An explicit disable still wins over both defaults.
    assert plugins_cmd._plugin_status("fakemem", enabled, {"fakemem"}, key="fakemem",
                                      active=active) == "disabled"
