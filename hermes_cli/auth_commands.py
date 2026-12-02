"""``hermes auth`` subcommands: sign in, status, logout, plugin refresh, free-tier upgrade."""

from __future__ import annotations

from types import SimpleNamespace
from typing import Callable

import hermes_cli.auth as auth_mod
from hermes_cli.auth import PROVIDER_REGISTRY
from hermes_cli.auth_plugin_providers import (
    canonical_registry_rows, dispatch_plugin_auth, plugin_missing_auth_handler_error)


_PROVIDER_ALIASES = {"or": "openrouter", "open-router": "openrouter"}


def _normalize_provider(provider: str) -> str:
    normalized = (provider or "").strip().lower()
    return _PROVIDER_ALIASES.get(normalized) or auth_mod._plugin_aliases().get(normalized) or normalized


def _unknown_provider_exit(provider: str) -> SystemExit:
    """Did-you-mean over the known provider ids plus the command that picks them."""
    import difflib
    known = sorted({pid for pid, _ in canonical_registry_rows()} | {"openrouter"})
    from hermes_cli.left_core_migration import provider_install_hint
    if moved := provider_install_hint(provider):
        return SystemExit(f"Unknown provider '{provider}'. {moved}")
    close = difflib.get_close_matches(provider, known, n=3, cutoff=0.5)
    hint = f" Did you mean {', '.join(close)}?" if close else ""
    return SystemExit(f"Unknown provider '{provider}'.{hint} Run `hermes model` to pick one interactively.")


def _qwen_oauth_login(args) -> None:
    from hermes_cli.auth_qwen import _mark_qwen_oauth_active

    _mark_qwen_oauth_active(auth_mod.resolve_qwen_runtime_credentials(refresh_if_expiring=False))
    print("Signed in to qwen-oauth with the Qwen CLI login.")


def _ask(prompt: str, reader: Callable[[str], str] | None = None) -> str | None:
    """Stripped answer from *reader* (default ``input``); None when the user hits EOF / Ctrl-C."""
    try:
        return (reader or input)(prompt).strip()
    except (EOFError, KeyboardInterrupt):
        return None


def _nous_oauth_login(args) -> None:
    """``hermes auth add nous``: shared-credential import, else device-code login."""
    timeout = getattr(args, "timeout", None) or 15.0

    def _persist(creds: dict, what: str) -> None:
        from hermes_cli.anon_auth import settle_after_upgrade
        from hermes_cli.guest_handoff import drain, result_lines
        auth_mod.persist_nous_credentials(creds)
        handoff = drain()  # a replaced free tier hands its apps over once the save lands
        settle_after_upgrade(creds)  # a config left on the free tier's route moves to the account
        print(f'{what} nous OAuth {"device-code " if what == "Saved" else ""}credentials.')
        for line in (line for view in handoff for line in result_lines(view)):
            print(f"  {line}")

    # Auto-import: a shared Nous credential at <hermes-root>/shared/nous_auth.json
    # (written by any previous login) makes `hermes --profile <name> auth add nous`
    # a one-tap operation for multi-profile users.
    from hermes_cli.anon_auth import is_guest_state

    if (shared := auth_mod._read_shared_nous_state()) and not is_guest_state(shared):
        try:
            found = f"Found existing Nous OAuth credentials at {auth_mod._nous_shared_store_path()}"
        except RuntimeError:
            found = "Found existing shared Nous OAuth credentials"
        print()
        print(found)
        do_import = _ask("Import these credentials? [Y/n]: ")
        if do_import is None or do_import.lower() in {"", "y", "yes"}:
            print("Rehydrating Nous session from shared credentials...")
            rehydrated = auth_mod._try_import_shared_nous_state(timeout_seconds=timeout)
            if rehydrated is not None:
                _persist(rehydrated, "Imported")
                return
            # Expired refresh_token, portal down, etc. — fall through to device-code.
            print("Could not refresh shared credentials — falling back to device-code login.")

    creds = auth_mod._nous_device_code_login(
        portal_base_url=getattr(args, "portal_url", None),
        inference_base_url=getattr(args, "inference_url", None),
        client_id=getattr(args, "client_id", None), scope=getattr(args, "scope", None),
        open_browser=not getattr(args, "no_browser", False), timeout_seconds=timeout,
        insecure=bool(getattr(args, "insecure", False)), ca_bundle=getattr(args, "ca_bundle", None))
    _persist(creds, "Saved")


_SIGN_IN_FLOWS: dict[str, Callable[..., None]] = {"nous": _nous_oauth_login, "qwen-oauth": _qwen_oauth_login}


def auth_add_command(args) -> None:
    """``hermes auth add <provider>``: sign in to an OAuth provider (one credential per provider).

    API keys live in ``.env``: ``hermes model`` or ``hermes setup`` saves them."""
    provider = _normalize_provider(getattr(args, "provider", ""))
    if dispatch_plugin_auth("add", args, provider):
        return
    if provider not in PROVIDER_REGISTRY and provider != "openrouter":
        raise _unknown_provider_exit(provider)
    if (error := plugin_missing_auth_handler_error(provider, "add")) is not None:
        raise error
    flow = _SIGN_IN_FLOWS.get(provider)
    if flow is None:
        raise SystemExit(
            f"`hermes auth add {provider}` signs in to OAuth providers only. Save the {provider} API key "
            "with `hermes model` (or put it in .env).")
    try:
        flow(args)
    except auth_mod.AuthError as exc:
        # A denied / mismatched / timed-out OAuth login is a user-facing outcome, not a crash.
        raise SystemExit(f"Login failed: {auth_mod.format_auth_error(exc)}") from exc


def auth_refresh_command(args) -> None:
    """``hermes auth refresh <plugin>:<id>``: renew a plugin-declared OAuth grant."""
    provider = _normalize_provider(getattr(args, "provider", ""))
    if dispatch_plugin_auth("refresh", args, provider):
        return
    raise SystemExit(f"{provider} renews its sign-in on use; `hermes auth refresh` applies to plugin sign-ins.")


def _free_tier_lines() -> tuple[str, str]:
    """The two-line free-tier rendering shared by every auth display surface (R-USR-1)."""
    from hermes_cli.anon_auth import FREE_TIER_LABEL, GUEST_MODEL, UPGRADE_HINT
    return f"{FREE_TIER_LABEL} · {GUEST_MODEL}", UPGRADE_HINT


def _moved_auth_hint(action: str, provider: str) -> str:
    """``hermes auth status|logout spotify`` after Spotify left core for its plugin's own command."""
    from hermes_cli.left_core_migration import moved_command_hint
    return moved_command_hint("hermes auth", provider, action)


def auth_status_command(args) -> None:
    provider = _normalize_provider(getattr(args, "provider", "") or "")
    if not provider:
        raise SystemExit("Provider is required. Example: `hermes auth status nous`.")
    if dispatch_plugin_auth("status", args, provider):
        return
    if moved := _moved_auth_hint("status", provider):
        raise SystemExit(moved)
    status = auth_mod.get_auth_status(provider)
    if status.get("free_tier"):
        # Free tier: not an account login, so no account fields; point at the upgrade path.
        label, hint = _free_tier_lines()
        print(f"{provider}: {label}")
        print(f"  {hint}")
        return
    if not status.get("logged_in"):
        reason = status.get("error")
        print(f"{provider}: logged out" + (f" ({reason})" if reason else ""))
        return
    print(f"{provider}: logged in")
    for key in ("auth_type", "client_id", "redirect_uri", "scope", "expires_at", "api_base_url"):
        value = status.get(key)
        if value:
            print(f"  {key}: {value}")
    if provider == "nous":
        from hermes_cli.guest_handoff import drain, handoff_status, status_lines
        drain()   # a move left retrying gets its next try now
        for line in status_lines(handoff_status()):
            print(f"  {line}")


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


_AUTH_ACTIONS = {
    "add": auth_add_command, "refresh": auth_refresh_command, "status": auth_status_command,
    "logout": auth_logout_command, "upgrade": auth_upgrade_command}


def auth_command(args) -> None:
    _AUTH_ACTIONS[args.auth_action](args)
