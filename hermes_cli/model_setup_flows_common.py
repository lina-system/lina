"""Shared skeleton for the ``hermes model`` flow: banner, credentials, model list, picker,
persist, confirmation — one copy of each step. Prompt strings and the config keys written (and
their insertion order = config.yaml key order) are behavior; keep them byte-identical.

main_provider_setup / auth / config imports are lazy on purpose: main.py imports the flows (import
cycle) and tests patch ``hermes_cli.config.load_config`` etc. at call time.
"""

from __future__ import annotations

import subprocess

from hermes_cli.cli_output import line_input
from hermes_cli.config import clear_model_endpoint_credentials

_HTTP = ("http://", "https://")


def _say(*lines: str) -> None:
    """``print`` each line (``""`` = blank line); one call per banner block."""
    print("\n".join(lines))


def _ask(prompt: str, *, secret: bool = False, raw: bool = False, cancel_msg: str | None = "\nCancelled.",
         on_cancel=None):
    """One stripped prompt answer. ``raw`` uses builtin ``input`` (numbered fallbacks),
    ``secret`` the masked prompt, else ``line_input``. Ctrl-C/EOF prints *cancel_msg*
    (``None`` = silent) and returns *on_cancel*."""
    if secret:
        from hermes_cli.secret_prompt import masked_secret_prompt as fn
    else:
        fn = input if raw else line_input
    try:
        return fn(prompt).strip()
    except (KeyboardInterrupt, EOFError):
        if cancel_msg is not None:
            print(cancel_msg)
        return on_cancel


def _existing_api_key_for_model_flow(provider_id: str, pconfig) -> tuple[str, str]:
    """Resolve an existing wizard credential without changing its storage."""
    from hermes_cli.auth import _resolve_api_key_provider_secret
    return _resolve_api_key_provider_secret(provider_id, pconfig)


def _ensure_flow_api_key(provider_id: str, pconfig) -> tuple[str, str, bool]:
    """Resolve the stored key, then run ``_prompt_api_key`` (users can replace a stale key
    in-flow via K/R/C).

    Returns ``(existing_key, resolved_key, abort)``.
    """
    from hermes_cli.main_provider_setup import _prompt_api_key
    existing_key, _source = _existing_api_key_for_model_flow(provider_id, pconfig)
    resolved, abort = _prompt_api_key(pconfig, existing_key, provider_id=provider_id)
    return existing_key, resolved, abort


def _load_config_model_section() -> tuple[dict, dict]:
    """Return ``(cfg, cfg["model"])`` with the model section coerced to a dict."""
    from hermes_cli.config import load_config
    cfg = load_config()
    model = cfg.get("model")
    if not isinstance(model, dict):
        model = {"default": model} if model else {}
        cfg["model"] = model
    return cfg, model


def _begin_model_config(selected: str, provider: str) -> tuple[dict, dict]:
    """Record *selected* as the model choice and open the config model section
    with ``provider`` set; callers set endpoint fields then ``_commit_model_config``."""
    from hermes_cli.auth import _save_model_choice
    _save_model_choice(selected)
    cfg, model = _load_config_model_section()
    model["provider"] = provider
    return cfg, model


def _commit_model_config(cfg: dict) -> None:
    """Persist *cfg* and deactivate any OAuth provider."""
    from hermes_cli.auth import deactivate_provider
    from hermes_cli.config import save_config
    save_config(cfg)
    deactivate_provider()


def _persist_model(selected: str, provider: str, *, base_url: str | None = None, api_mode: str | None = None,
                   drop_base_url: bool = False, drop_api_mode: bool = False, clear_creds: bool = True,
                   finish=None) -> dict:
    """The standard persist step: ``_save_model_choice`` → model section with ``provider``,
    ``base_url`` then ``api_mode`` (that order is the config.yaml key order) → scrub inline
    endpoint credentials (``clear_creds``; ``drop_api_mode`` also pops ``api_mode``) →
    *finish(cfg, model)* for extra sections → save + deactivate OAuth provider."""
    cfg, model = _begin_model_config(selected, provider)
    if base_url is not None:
        model["base_url"] = base_url
    if api_mode is not None:
        model["api_mode"] = api_mode
    if drop_base_url:
        model.pop("base_url", None)
    if clear_creds:
        clear_model_endpoint_credentials(model, clear_api_mode=drop_api_mode)
    elif drop_api_mode:
        model.pop("api_mode", None)
    if finish is not None:
        finish(cfg, model)
    _commit_model_config(cfg)
    return model


def _finish_model(selected, provider: str, done: str, *, no_change: str = "No change.", **persist_kw):
    """``_persist_model`` + confirmation line when *selected*, else the no-change line.
    Returns the saved model section (None when nothing was selected)."""
    if not selected:
        print(no_change)
        return None
    model = _persist_model(selected, provider, **persist_kw)
    print(done)
    return model


def _pick_model_or_prompt(model_list, prompt: str, **kwargs):
    """Radio picker when *model_list* is non-empty, else a free-text ``line_input``
    (None on Ctrl-C/EOF)."""
    from hermes_cli.auth import _prompt_model_selection
    if model_list:
        return _prompt_model_selection(model_list, **kwargs)
    return _ask(prompt, cancel_msg=None)


def _radiolist(title: str, items: list, default_idx: int = 0, **kw):
    """``curses_radiolist`` index (-1 = cancelled), or None when curses is unavailable so the
    caller can fall back to a numbered prompt."""
    try:
        from hermes_cli.curses_ui import curses_radiolist
        return curses_radiolist(title, items, selected=default_idx, cancel_returns=-1, **kw)
    except (ImportError, NotImplementedError, OSError, subprocess.SubprocessError):
        return None
