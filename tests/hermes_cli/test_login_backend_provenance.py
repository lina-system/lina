"""A bundled plugin registers a password-manager login backend (``ctx.register_login_backend``) into its
profile's scope."""

from __future__ import annotations


def test_a_bundled_plugin_registers_its_login_backend(tmp_path):
    from agent import vault_backend_registry as registry
    from agent.vault_backends.base import LoginBackend
    from hermes_cli.plugins import PluginContext, PluginManager
    from hermes_cli.plugins_manifest import PluginManifest

    class Backend(LoginBackend):
        name, prefix, display_name = "acme", "acme:", "Acme"

        def list_items(self):
            return []

        def get_meta(self, handle):
            return None

        def resolve_password(self, handle):
            raise AssertionError("never resolved")

    scope = str(tmp_path / "home")
    manifest = PluginManifest(name="acme-vault", source="bundled", path=str(tmp_path / "acme-vault"))
    handle = PluginContext(manifest, PluginManager(scope_key=scope)).register_login_backend(Backend())
    try:
        assert registry.get_provider("acme", scope=scope) is not None
    finally:
        if handle is not None:
            handle.dispose()
