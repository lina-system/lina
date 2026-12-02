"""``hermes auth`` subcommands: logout, plugin refresh, free-tier upgrade."""

from __future__ import annotations

from types import SimpleNamespace

import hermes_cli.auth as auth_mod
from hermes_cli.auth_plugin_providers import dispatch_plugin_auth


def _normalize_provider(provider: str) -> str:
    normalized = (provider or "").strip().lower()
    return auth_mod._plugin_aliases().get(normalized) or normalized


def auth_refresh_command(args) -> None:
    """``hermes auth refresh <plugin>:<id>``: renew a plugin-declared OAuth grant."""
    provider = _normalize_provider(getattr(args, "provider", ""))
    if dispatch_plugin_auth("refresh", args, provider):
        return
    raise SystemExit(f"{provider} renews its sign-in on use; `hermes auth refresh` applies to plugin sign-ins.")


def _moved_auth_hint(action: str, provider: str) -> str:
    """``hermes auth logout spotify`` after Spotify left core."""
    from hermes_cli.left_core_migration import moved_command_hint
    return moved_command_hint("hermes auth", provider, action)


def auth_logout_command(args) -> None:
    # The built-in path keeps receiving the raw provider id (byte-for-byte
    # unchanged); the normalized alias is used only for the handler lookup.
    raw_provider = getattr(args, "provider", None)
    if dispatch_plugin_auth("logout", args, _normalize_provider(raw_provider or "")):
        return
    if moved := _moved_auth_hint("logout", _normalize_provider(raw_provider or "")):
        raise SystemExit(moved)
    auth_mod.logout_command(SimpleNamespace(provider=raw_provider))


def auth_upgrade_command(args) -> None:
    """``hermes auth upgrade``: sign the free tier into a Nous account, keeping its connectors."""
    from hermes_cli.anon_auth import upgrade_guest
    code = upgrade_guest(args)
    if code:
        raise SystemExit(code)


_AUTH_ACTIONS = {"refresh": auth_refresh_command, "logout": auth_logout_command, "upgrade": auth_upgrade_command}


def auth_command(args) -> None:
    _AUTH_ACTIONS[args.auth_action](args)
