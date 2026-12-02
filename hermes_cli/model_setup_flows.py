"""The ``hermes model`` / setup-wizard model step: point LINA at magpie and pick a model.

config / auth / models helpers are imported lazily inside bodies: avoids the main.py import cycle
and lets tests patch ``hermes_cli.config.load_config`` etc. at call time. The shared skeleton lives
in :mod:`hermes_cli.model_setup_flows_common`.
"""

from __future__ import annotations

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
    """magpie base URL, then ``MAGPIE_API_KEY``, then a model from magpie's ``/v1/models``."""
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
