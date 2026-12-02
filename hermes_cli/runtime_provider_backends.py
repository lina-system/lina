"""The bare-custom terminal resolver for :mod:`hermes_cli.runtime_provider`. Origin-internal
collaborators are resolved on the origin module at call time via :func:`_rp` so test patches on
``hermes_cli.runtime_provider.*`` (``_get_model_config``, ``load_config``, ``has_usable_secret``,
…) still apply."""

from __future__ import annotations

from typing import Any, Optional

from agent.secret_scope import get_secret_str


def _rp():
    import hermes_cli.runtime_provider as origin
    return origin


def _resolve_bare_custom_runtime(
    *, requested_provider: str, explicit_api_key: Optional[str] = None, explicit_base_url: Optional[str] = None
) -> dict[str, Any]:
    """Terminal resolver: a bare/aliased ``custom`` endpoint, or ``auto`` with a config base_url. base_url
    precedence: explicit > CUSTOM_BASE_URL > trusted ``model.base_url``. Only env keys gated on the
    endpoint's authoritative host are sent; with no endpoint anywhere the request goes nowhere."""
    rp = _rp()
    model_cfg = rp._get_model_config()
    cfg_base_url = model_cfg.get("base_url") if isinstance(model_cfg.get("base_url"), str) else ""
    cfg_provider = (model_cfg.get("provider") if isinstance(model_cfg.get("provider"), str) else "").strip().lower()
    cfg_api_key = next((v.strip() for v in (model_cfg.get("api_key"), model_cfg.get("api")) if isinstance(v, str) and v.strip()), "")
    requested_norm = (requested_provider or "").strip().lower()
    # Aliases resolving to "custom" (vllm, local, …) follow bare-custom trust + routing rules.
    if requested_norm and requested_norm != "custom" and rp._resolves_to_custom(requested_norm):
        requested_norm = "custom"
    use_config_base_url = bool(cfg_base_url.strip()) and not explicit_base_url and (
        (requested_norm == "auto" and cfg_provider in ("", "auto"))
        or (requested_norm == "custom" and rp._config_base_url_trustworthy_for_bare_custom(cfg_base_url, cfg_provider))
    )
    base_url = ((explicit_base_url or "").strip() or get_secret_str("CUSTOM_BASE_URL", "").strip()
                or (cfg_base_url.strip() if use_config_base_url else "")).rstrip("/")
    if not base_url:
        raise rp.AuthError(
            f"provider '{requested_provider}' has no endpoint configured, so the request is not sent anywhere. "
            "Set model.base_url in config.yaml, or run `hermes model` to point LINA at magpie.",
            provider=requested_provider, code="missing_base_url")
    # A bare ``custom`` route to a URL a ``providers:`` entry owns, when that entry declares a credential:
    # the entry's key replaces the implicit env keys (on its built-in's host those are another account's).
    from hermes_cli.runtime_provider_custom import _model_cfg_key_env_for, _owning_entry_credential
    declared, entry_key = _owning_entry_credential(rp, base_url) if requested_norm == "custom" else (False, "")
    # ``model.api_key`` and ``model.key_env`` back a trusted config base_url only; the key_env
    # rung is what a bare ``provider: custom`` block relies on (#67453).
    candidates = [explicit_api_key, (cfg_api_key if use_config_base_url else ""),
                  (_model_cfg_key_env_for(model_cfg, base_url) if use_config_base_url else ""),
                  *([] if declared else rp._host_gated_env_key_candidates(base_url, ollama=True))]
    api_key = next((str(c or "").strip() for c in candidates if rp.has_usable_secret(c)), "") or entry_key
    source = "explicit" if (explicit_api_key or explicit_base_url) else "env/config"
    # Local no-auth servers get a placeholder key — the OpenAI SDK requires a non-empty string.
    return rp._runtime("custom", rp._resolve_plain_custom_api_mode(model_cfg, base_url), base_url,
                       api_key or "no-key-required", source=source)
