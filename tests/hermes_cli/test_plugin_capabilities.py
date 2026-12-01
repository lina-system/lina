"""Tests for the plugin capability model (#64228).

Covers: declaration parsing, reading recorded grants, fail-closed behavior on
missing/corrupt consent state, and backward compatibility with the legacy
``allow_*`` gates.
"""

from __future__ import annotations

import pytest

from hermes_cli.plugin_capabilities import (
    CAPABILITY_REGISTRY,
    granted_capabilities,
    parse_declared_capabilities,
    plugin_capability_granted,
)


@pytest.fixture()
def hermes_home(tmp_path, monkeypatch):
    """Point HERMES_HOME at a tmp dir with an empty config.yaml."""
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    (tmp_path / "config.yaml").write_text("{}\n", encoding="utf-8")
    return tmp_path


# ── Registry sanity ──────────────────────────────────────────────────────────


class TestRegistry:
    def test_every_capability_has_legacy_gate(self):
        # llm.side_question postdates the consent flow: declare + consent is its only gate.
        for spec in CAPABILITY_REGISTRY.values():
            assert bool(spec.legacy_path) is (spec.id != "llm.side_question"), spec.id
            assert spec.description



# ── Declaration parsing ──────────────────────────────────────────────────────


class TestDeclarationParsing:

    def test_drops_unknown_ids(self):
        got = parse_declared_capabilities(["tools.override", "root.everything"])
        assert got == ["tools.override"]

    def test_non_list_ignored(self):
        assert parse_declared_capabilities("tools.override") == []
        assert parse_declared_capabilities({"a": 1}) == []
        assert parse_declared_capabilities(None) == []

    def test_non_string_entries_ignored(self):
        assert parse_declared_capabilities([1, None, "tools.override"]) == [
            "tools.override"
        ]

    def test_dedup_preserves_order(self):
        got = parse_declared_capabilities(
            ["llm.model_override", "tools.override", "llm.model_override"]
        )
        assert got == ["llm.model_override", "tools.override"]

    def test_manifest_field_lands_on_parsed_manifest(self, tmp_path):
        """PluginManifest picks up ``capabilities:`` from plugin.yaml."""
        from hermes_cli.plugins import parse_manifest_file

        plugin_dir = tmp_path / "capplug"
        plugin_dir.mkdir()
        (plugin_dir / "plugin.yaml").write_text(
            "name: capplug\nversion: '1.0'\n"
            "capabilities:\n  - tools.override\n  - bogus.capability\n",
            encoding="utf-8",
        )
        manifest = parse_manifest_file(
            plugin_dir / "plugin.yaml", plugin_dir, "user", ""
        )
        assert manifest is not None
        assert manifest.capabilities == ["tools.override"]

    def test_manifest_without_capabilities_field(self, tmp_path):
        from hermes_cli.plugins import parse_manifest_file

        plugin_dir = tmp_path / "plainplug"
        plugin_dir.mkdir()
        (plugin_dir / "plugin.yaml").write_text(
            "name: plainplug\n", encoding="utf-8"
        )
        manifest = parse_manifest_file(
            plugin_dir / "plugin.yaml", plugin_dir, "user", ""
        )
        assert manifest is not None
        assert manifest.capabilities == []

# ── Recorded grants ──────────────────────────────────────────────────────────


class TestConsentPersistence:
    def test_declined_stays_off(self, hermes_home):
        # No grant recorded — nothing granted.
        assert plugin_capability_granted("capplug", "tools.override") is False


# ── Fail closed ──────────────────────────────────────────────────────────────


class TestFailClosed:
    def test_missing_config_not_granted(self, tmp_path, monkeypatch):
        monkeypatch.setenv("HERMES_HOME", str(tmp_path / "nonexistent"))
        assert plugin_capability_granted("capplug", "tools.override") is False
        assert granted_capabilities("capplug") == frozenset()

    def test_corrupt_granted_list_not_granted(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug:\n"
            "      granted_capabilities: not-a-list\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("capplug", "tools.override") is False

    def test_corrupt_entry_types_not_granted(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug: 42\n", encoding="utf-8"
        )
        assert plugin_capability_granted("capplug", "tools.override") is False

    def test_unknown_capability_denied(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug:\n"
            "      granted_capabilities: [tools.override]\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("capplug", "root.everything") is False

    def test_unknown_ids_in_granted_list_ignored(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug:\n"
            "      granted_capabilities: [root.everything, 42]\n",
            encoding="utf-8",
        )
        assert granted_capabilities("capplug") == frozenset()
        assert plugin_capability_granted("capplug", "tools.override") is False

# ── Legacy gate backward compat ──────────────────────────────────────────────


class TestLegacyGateCompat:
    def test_legacy_allow_tool_override_still_works(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    oldplug:\n"
            "      allow_tool_override: true\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("oldplug", "tools.override") is True

    def test_legacy_nested_llm_key_still_works(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    oldplug:\n"
            "      llm:\n        allow_model_override: true\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("oldplug", "llm.model_override") is True

    def test_consent_only_capability_ignores_allow_keys(self, hermes_home):
        """``llm.side_question`` has no legacy key: an ``allow_*`` lookalike (or any other
        entry content) never opens it; only a recorded grant does."""
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    newplug:\n"
            "      llm:\n        allow_side_question: true\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("newplug", "llm.side_question") is False
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    freshplug:\n"
            "      granted_capabilities: [llm.side_question]\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("freshplug", "llm.side_question") is True

    def test_legacy_false_stays_denied(self, hermes_home):
        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    oldplug:\n"
            "      allow_tool_override: false\n",
            encoding="utf-8",
        )
        assert plugin_capability_granted("oldplug", "tools.override") is False

    def test_tool_override_gate_uses_canonical_path(self, hermes_home):
        """PluginContext._tool_override_allowed honors capability grant."""
        from hermes_cli.plugins import PluginContext, PluginManifest, PluginManager

        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug:\n"
            "      granted_capabilities: [tools.override]\n",
            encoding="utf-8",
        )
        manifest = PluginManifest(name="capplug", source="user", key="capplug")
        ctx = PluginContext(manifest, PluginManager())
        assert ctx._tool_override_allowed("write_file") is True

    def test_tool_override_gate_denies_without_grant(self, hermes_home):
        from hermes_cli.plugins import PluginContext, PluginManifest, PluginManager

        manifest = PluginManifest(name="capplug", source="user", key="capplug")
        ctx = PluginContext(manifest, PluginManager())
        assert ctx._tool_override_allowed("write_file") is False

    def test_tool_override_gate_legacy_key(self, hermes_home):
        from hermes_cli.plugins import PluginContext, PluginManifest, PluginManager

        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    oldplug:\n"
            "      allow_tool_override: true\n",
            encoding="utf-8",
        )
        manifest = PluginManifest(name="oldplug", source="user", key="oldplug")
        ctx = PluginContext(manifest, PluginManager())
        assert ctx._tool_override_allowed("write_file") is True

    def test_bundled_plugin_trusted(self, hermes_home):
        from hermes_cli.plugins import PluginContext, PluginManifest, PluginManager

        manifest = PluginManifest(name="bplug", source="bundled", key="bplug")
        ctx = PluginContext(manifest, PluginManager())
        assert ctx._tool_override_allowed("write_file") is True
        assert ctx.has_capability("tools.override") is True


# ── ctx.has_capability probing ───────────────────────────────────────────────


class TestHasCapability:
    def test_probe_granted(self, hermes_home):
        from hermes_cli.plugins import PluginContext, PluginManifest, PluginManager

        (hermes_home / "config.yaml").write_text(
            "plugins:\n  entries:\n    capplug:\n"
            "      granted_capabilities: [llm.model_override]\n",
            encoding="utf-8",
        )
        manifest = PluginManifest(name="capplug", source="user", key="capplug")
        ctx = PluginContext(manifest, PluginManager())
        assert ctx.has_capability("llm.model_override") is True
        assert ctx.has_capability("tools.override") is False
        assert ctx.has_capability("nonsense.capability") is False
