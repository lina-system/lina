"""The ``hermes model`` / setup-wizard model step: point LINA at magpie and pick a model.

config / auth / models helpers are imported lazily inside bodies: avoids the main.py import cycle
and lets tests patch ``hermes_cli.config.load_config`` etc. at call time. The shared skeleton lives
in :mod:`hermes_cli.model_setup_flows_common`.
"""

from __future__ import annotations

import contextlib

from hermes_cli.model_setup_flows_common import (
    _HTTP, _ask, _ensure_flow_api_key, _finish_model, _pick_model_or_prompt, _say)


def _magpie_base_url(config) -> str:
    """``model.base_url`` when magpie is the configured provider, else ``MAGPIE_BASE_URL``, else magpie's own port."""
    from hermes_cli.config import get_env_value
    from providers import get_provider_profile
    model_cfg = config.get("model") if isinstance(config, dict) else None
    if isinstance(model_cfg, dict) and str(model_cfg.get("provider") or "").strip().lower() == "magpie":
        if base := str(model_cfg.get("base_url") or "").strip():
            return base
    return get_env_value("MAGPIE_BASE_URL") or get_provider_profile("magpie").base_url


def _model_flow_magpie(config, current_model=""):
    """magpie base URL, then ``MAGPIE_API_KEY`` (Enter = no key), then a model from magpie's ``/v1/models``."""
    from hermes_cli.auth import PROVIDER_REGISTRY
    from hermes_cli.models import fetch_api_models
    base = _magpie_base_url(config)
    answer = _ask(f"magpie URL [{base}]: ", cancel_msg="No change.")
    if answer is None:
        return
    if answer and not answer.startswith(_HTTP):
        print("  Invalid URL — must start with http:// or https://. Keeping current value.")
    elif answer:
        base = answer.rstrip("/")

    _, key, abort = _ensure_flow_api_key("magpie", PROVIDER_REGISTRY["magpie"])
    if abort:
        return

    models = fetch_api_models(key or None, base) or []
    if models:
        print(f"  Found {len(models)} model(s) from magpie")
    else:
        _say(f"  magpie at {base} listed no models — enter a model id by hand.", "")
    selected = _pick_model_or_prompt(
        models, "Model name: ", current_model=current_model, confirm_provider="magpie",
        confirm_base_url=base, confirm_api_key=key)
    model = _finish_model(selected, "magpie", f"Default model set to: {selected} (via magpie)",
                          base_url=base, drop_api_mode=True)
    if model is not None:
        # The setup wizard's final save_config(config) must keep this pick (#4172).
        config["model"] = dict(model)


# ── Generic flow for plugin providers without a bespoke `_model_flow_*` ────────────────────────────
# The credential step is keyed by the profile's auth_type: each returns ``(base_url, api_key)`` or
# None when the picker must stop (the helper already printed why).

def _plugin_flow_oauth(provider_id: str, profile) -> tuple[str, str] | None:
    from hermes_cli.auth import get_auth_status
    from hermes_cli.auth_plugin_providers import plugin_missing_auth_handler_error
    status = get_auth_status(provider_id)
    if not status.get("logged_in"):
        missing = plugin_missing_auth_handler_error(provider_id, "add")
        _say(f"  ⚠ Not signed in to {profile.display_name or provider_id}.",
             f"  {missing.code if missing else status.get('hint') or f'Run `hermes auth add {provider_id}` to sign in.'}")
        return None
    return str(status.get("base_url") or profile.base_url or ""), ""


_PLUGIN_FLOW_CREDENTIALS = {
    "oauth_device_code": _plugin_flow_oauth,
    "oauth_external": _plugin_flow_oauth,
}


def _is_profile_plugin_flow_provider(provider_id: str) -> bool:
    """True when *provider_id* is a registered profile whose auth_type the generic plugin flow handles."""
    from hermes_cli.auth_plugin_providers import plugin_profile
    profile = plugin_profile(provider_id)
    return profile is not None and profile.auth_type in _PLUGIN_FLOW_CREDENTIALS


def _plugin_flow_live_rows(profile, api_key: str, base_url: str) -> list[str] | None:
    """Live ids from the profile's ``fetch_models()``; None when the fetch fails."""
    with contextlib.suppress(Exception):
        return profile.fetch_models(api_key=api_key or None, base_url=base_url or None)
    return None


def _model_flow_plugin_provider(config, provider_id, current_model=""):
    """Generic ``hermes model`` flow for a registered plugin profile: credential step by auth_type,
    catalog via ``merge_profile_catalog`` (live ``fetch_models()`` ⊕ ``fallback_models``), persist."""
    from hermes_cli.auth_plugin_providers import plugin_profile
    from hermes_cli.models import merge_profile_catalog
    del config
    profile = plugin_profile(provider_id)
    creds = _PLUGIN_FLOW_CREDENTIALS[profile.auth_type](provider_id, profile)
    if creds is None:
        return
    base_url, api_key = creds
    live = _plugin_flow_live_rows(profile, api_key, base_url)
    model_list = merge_profile_catalog(provider_id, profile, live) or []
    selected = _pick_model_or_prompt(
        model_list, "Model name: ", current_model=current_model, confirm_provider=provider_id,
        confirm_base_url=base_url, confirm_api_key=api_key)
    _finish_model(selected, provider_id, f"Default model set to: {selected} (via {profile.display_name or provider_id})",
                  base_url=base_url or None, api_mode=profile.api_mode or None)
