"""Unified provider-credential lifecycle across every store Hermes reads.

Deleting a key from ``.env`` alone leaves the ``provider_models_cache.json`` row behind, so the
provider keeps appearing in the model picker. Every surface that saves or removes a provider
credential should route through :func:`save_provider_env_credential` /
:func:`remove_provider_env_credential` so all stores stay consistent.
"""

from __future__ import annotations

from typing import Any, Dict, List

__all__ = [
    "purge_env_credential_references",
    "remove_provider_env_credential",
    "save_provider_env_credential",
]


def _providers_for_env_var(env_var: str) -> list[str]:
    """Provider ids whose registered api_key_env_vars include ``env_var``."""
    try:
        from hermes_cli.auth_plugin_providers import canonical_registry_rows
        rows = canonical_registry_rows()
    except Exception:
        return []
    hits: list[str] = []
    for pid, cfg in rows:
        try:
            if env_var in (cfg.api_key_env_vars or ()):
                hits.append(pid)
        except Exception:
            continue
    return hits


def _for_each_provider(providers: list[str], import_path: str, *args: Any) -> None:
    """Best-effort ``module.fn(provider, *args)`` for every provider; failures never propagate."""
    try:
        import importlib

        module_name, fn_name = import_path.rsplit(".", 1)
        fn = getattr(importlib.import_module(module_name), fn_name)
        for provider in providers:
            fn(provider, *args)
    except Exception:
        pass


def _scrub_config_yaml_mirrors(old_value: str, new_value: str | None) -> list[str]:
    """Reconcile config.yaml api_key mirrors holding ``old_value``; return dotted paths touched.

    Value-matched on purpose: only an entry holding the SAME credential that just changed in
    ``.env`` is touched. ``new_value=None`` removes the field. Operates on the RAW user config
    so defaults are never baked into the user's file.
    """
    from hermes_cli.config_backend import config_exists
    if not old_value:
        return []
    from hermes_cli.config import atomic_config_replace, get_config_path, read_user_config_raw

    config_path = get_config_path()
    if not config_exists(config_path):
        return []
    try:
        user_config = read_user_config_raw(config_path)
    except Exception:
        return []
    if not user_config:
        return []

    touched: list[str] = []

    def _fix(section: Any, key_path: str, fields: tuple[str, ...] = ("api_key", "api")) -> None:
        # "api" is the legacy alias for model.api_key in older configs. In the keyed ``providers``
        # schema ``api`` means the base_url, not a credential, so that section passes
        # ``fields=("api_key",)``.
        if not isinstance(section, dict):
            return
        for field in fields:
            current = section.get(field)
            if isinstance(current, str) and current == old_value:
                if new_value:
                    section[field] = new_value
                else:
                    section.pop(field, None)
                touched.append(f"{key_path}.{field}")

    def _items(value: Any, allow_list: bool):
        if isinstance(value, dict):
            return value.items()
        return enumerate(value) if allow_list and isinstance(value, list) else ()

    _fix(user_config.get("model"), "model")
    for task, slot_cfg in _items(user_config.get("auxiliary"), False):
        _fix(slot_cfg, f"auxiliary.{task}")
    for name, entry in _items(user_config.get("custom_providers"), True):
        _fix(entry, f"custom_providers.{name}")

    # ``providers.<id>.api_key`` (v12+) is where dashboard/desktop write custom-endpoint
    # credentials. It is a real inline secret with higher precedence than the env var, so a stale
    # copy shadows a rotation (persistent 401 with a key the UI no longer shows) and survives a
    # removal that promised to clear EVERY store.
    for provider_id, entry in _items(user_config.get("providers"), False):
        _fix(entry, f"providers.{provider_id}", fields=("api_key",))

    if touched:
        atomic_config_replace(config_path, user_config)
    return touched


def purge_env_credential_references(
    env_var: str, *, clear_models_cache: bool = True) -> dict[str, Any]:
    """Remove non-.env references to an env-var credential.

    Suppresses the env source and (optionally) drops the affected ``provider_models_cache.json`` rows
    so the model picker stops advertising a provider whose key is gone.

    See #59761.
    """
    providers = sorted(_providers_for_env_var(env_var))
    # Make the removal sticky: a lingering shell export (or another live process's os.environ)
    # would otherwise keep serving the key. The save path lifts the suppression on an explicit re-add.
    _for_each_provider(providers, "hermes_cli.auth.suppress_credential_source", f"env:{env_var}")
    if clear_models_cache and providers:
        # Best-effort — a cache failure must not block the credential removal itself.
        _for_each_provider(providers, "hermes_cli.models.clear_provider_models_cache")
    return {"providers": providers}


def save_provider_env_credential(env_var: str, value: str) -> dict[str, Any]:
    """Save/update a credential in ``.env`` and reconcile every mirror.

    config.yaml mirrors of the PREVIOUS value are updated so a stale higher-precedence copy cannot
    shadow the rotation. A suppressed ``env:<VAR>`` source is re-enabled: a deliberate re-add through
    the UI lifts an earlier removal. See #62269.
    """
    from hermes_cli.config import load_env, require_env_writable, save_env_value

    # A locked key must fail here: save_env_value's refusal returns like a success, and the mirror
    # scrub below would still move the new value into config.yaml.
    require_env_writable(env_var, "set")
    old_value = load_env().get(env_var)
    save_env_value(env_var, value)

    config_updates: list[str] = []
    if value and old_value and old_value != value:
        config_updates = _scrub_config_yaml_mirrors(old_value, value)

    # A prior removal may have suppressed this env source; a fresh save is an explicit re-add.
    providers = _providers_for_env_var(env_var)
    _for_each_provider(providers, "hermes_cli.auth.unsuppress_credential_source", f"env:{env_var}")

    return {"ok": True, "key": env_var, "config_updates": config_updates}


def remove_provider_env_credential(env_var: str) -> dict[str, Any]:
    """Remove a credential from EVERY store: ``.env`` (and process env), model-cache rows, config.yaml
    mirrors of the same value."""
    from hermes_cli.config import load_env, remove_env_value, require_env_writable

    # Before the mirror scrub: a refused remove must not strip the other stores.
    require_env_writable(env_var, "remove")
    old_value = load_env().get(env_var)
    removed_from_env = remove_env_value(env_var)
    refs = purge_env_credential_references(env_var)
    config_scrubbed = _scrub_config_yaml_mirrors(old_value, None) if old_value else []

    return {
        "ok": True,
        "key": env_var,
        "removed": removed_from_env,
        "providers": refs["providers"],
        "config_scrubbed": config_scrubbed,
        "found": bool(removed_from_env or config_scrubbed)}
