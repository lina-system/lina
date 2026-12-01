"""Discovery and loading contracts for memory providers under ``plugins/memory/``.

The tests point the provider root at a temp directory so a provider can be written per test.
"""

from __future__ import annotations

from pathlib import Path

import plugins.memory as memory_plugins

PROVIDER_SOURCE = """\
from agent.memory_provider import MemoryProvider


class Provider(MemoryProvider):
    @property
    def name(self):
        return "{name}"

    def is_available(self):
        return True

    def initialize(self, *a, **kw):
        pass

    def get_tool_schemas(self):
        return []


def register(ctx):
    ctx.register_memory_provider(Provider())
"""


def _write_provider_dir(root: Path, name: str) -> Path:
    provider = root / name
    provider.mkdir(parents=True)
    (provider / "__init__.py").write_text(PROVIDER_SOURCE.format(name=name), encoding="utf-8")
    return provider


# ---------------------------------------------------------------------------
# Registration surface
# ---------------------------------------------------------------------------


def test_a_secondary_registration_cannot_cost_the_provider(tmp_path, monkeypatch):
    """register_auxiliary_task used to raise AttributeError on the collector —
    which the loader caught, discarded the registered provider, and replaced
    with a bare second instance built by the subclass scan. A silent downgrade
    that looked like success."""
    plugins_root = tmp_path / "plugins"
    provider = _write_provider_dir(plugins_root, "auxmem")
    (provider / "__init__.py").write_text(
        PROVIDER_SOURCE.format(name="auxmem").replace(
            "    ctx.register_memory_provider(Provider())\n",
            "    instance = Provider()\n"
            "    instance.marked = True\n"
            "    ctx.register_memory_provider(instance)\n"
            "    ctx.register_auxiliary_task(\n"
            "        'auxmem_filter', display_name='Aux', description='d'\n"
            "    )\n",
        ),
        encoding="utf-8",
    )
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.setattr(memory_plugins, "_MEMORY_PLUGINS_DIR", plugins_root)

    loaded = memory_plugins.load_memory_provider("auxmem")
    assert loaded is not None
    assert loaded.name == "auxmem"
    # The instance register() handed over, not a replacement.
    assert getattr(loaded, "marked", False)


def test_activation_is_not_gated_on_plugins_enabled(tmp_path, monkeypatch):
    """Memory providers are activated by naming them in memory.provider. Using
    a real PluginContext for secondary registrations must not start also
    requiring the plugin in plugins.enabled — that would break every configured
    provider."""
    _write_provider_dir(tmp_path / "plugins", "gatedmem")
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.setattr(memory_plugins, "_MEMORY_PLUGINS_DIR", tmp_path / "plugins")

    assert memory_plugins.load_memory_provider("gatedmem") is not None


def test_provider_registered_past_the_first_8kb_is_discovered(tmp_path, monkeypatch):
    """A long module docstring must not push the registration out of discovery's view."""
    provider = tmp_path / "plugins" / "longdoc"
    provider.mkdir(parents=True)
    docstring = '"""' + "Plain prose about storage.\n" * 400 + '"""\n'  # ~10.8 KB, no contract tokens
    (provider / "__init__.py").write_text(docstring + PROVIDER_SOURCE.format(name="longdoc"), encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.setattr(memory_plugins, "_MEMORY_PLUGINS_DIR", tmp_path / "plugins")

    assert "longdoc" in memory_plugins.list_memory_provider_names()
    assert memory_plugins.find_provider_dir("longdoc") == provider


def test_unreadable_provider_dir_does_not_abort_memory_discovery(tmp_path, monkeypatch):
    """One mode-000 / ACL-denied provider directory must not hide its readable siblings
    from the dashboard / ``hermes memory`` pickers (#111804)."""
    plugins_root = tmp_path / "plugins"
    _write_provider_dir(plugins_root, "goodmem")
    denied = plugins_root / "denied"
    denied.mkdir()
    (denied / "__init__.py").write_text("", encoding="utf-8")
    monkeypatch.setenv("HERMES_HOME", str(tmp_path))
    monkeypatch.setattr(memory_plugins, "_MEMORY_PLUGINS_DIR", plugins_root)
    real_stat = Path.stat  # chmod 000 does not bite as root; fail the child's stat instead

    def stat(self, *args, **kwargs):
        if self.parent == denied:
            raise PermissionError(13, "Permission denied", str(self))
        return real_stat(self, *args, **kwargs)

    monkeypatch.setattr(Path, "stat", stat)

    names = memory_plugins.list_memory_provider_names()
    assert "goodmem" in names
    assert "denied" not in names
    assert memory_plugins.find_provider_dir("denied") is None
