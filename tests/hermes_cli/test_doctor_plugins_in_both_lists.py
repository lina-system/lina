"""`hermes doctor` reports a plugin listed in both plugins.enabled and plugins.disabled.

Such a plugin loads nowhere because the disable wins. Older updates left plugins in that state when
they had to turn them off (#131216), and nothing else said so.
"""
from __future__ import annotations

from hermes_cli.doctor_state import _check_plugins_in_both_lists


def test_plugin_in_both_lists_is_an_issue_with_the_command_that_settles_it(tmp_path, monkeypatch):
    """Doctor sees what the loader skips, under any spelling the loader matches."""
    home = tmp_path / ".hermes"
    home.mkdir()
    for rel, name in (("obs/intake", "intake-probe"), ("kept", "kept"), ("parked", "parked")):
        plugin = tmp_path / "bundled" / rel
        plugin.mkdir(parents=True)
        (plugin / "plugin.yaml").write_text(f"name: {name}\nversion: '1.0'\n", encoding="utf-8")
        (plugin / "__init__.py").write_text("def register(ctx):\n    pass\n", encoding="utf-8")
    (home / "config.yaml").write_text(
        "plugins:\n  enabled: [kept, intake-probe]\n  disabled: [obs/intake, parked]\n", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(home))
    monkeypatch.setenv("HERMES_BUNDLED_PLUGINS", str(tmp_path / "bundled"))

    finding = _check_plugins_in_both_lists(False)

    assert len(finding.manual_issues) == 1
    assert "Plugin 'obs/intake' is in both plugins.enabled and plugins.disabled" in finding.manual_issues[0]
