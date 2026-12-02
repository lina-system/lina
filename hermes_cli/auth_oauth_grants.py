"""Single-use OAuth grant hygiene: strip cloned grants from profiles, keep live grants on restore.

Split out of ``hermes_cli/auth.py`` and re-exported there; origin helpers are imported lazily
inside each function so ``hermes_cli.auth.<name>`` patches still intercept (and no import cycle).
"""

from __future__ import annotations

import copy
import json
import logging
from pathlib import Path
from typing import Any

# Log-record parity with the origin module (caplog tests pin "hermes_cli.auth").
logger = logging.getLogger("hermes_cli.auth")

# Providers whose device-code grants live under ``providers.<id>`` with a SINGLE-USE refresh token:
# redeeming rotates the pair and revokes the old one, so a grant forked into two auth.json files is
# ONE credential with two owners. Only a block carrying a refresh token is a forkable grant: an
# agent_key-only ``nous`` block is not single-use and must survive.
_DEVICE_CODE_BLOCK_PROVIDERS = ("nous",)


def _block_tokens(block: dict[str, Any]) -> dict[str, Any]:
    # Nous stores the pair flat on the block; older rows may nest it under ``tokens``.
    tokens = block.get("tokens")
    return tokens if isinstance(tokens, dict) else block


def merge_snapshot_auth_preserving_live_single_use_grants(
    snapshot_store: dict[str, Any], live_store: dict[str, Any],
) -> dict[str, Any]:
    """Restore historical auth state without reviving spent single-use OAuth generations.

    Historical single-use refresh material with no live counterpart is dropped because there is no
    local evidence that it is still redeemable. Current live grants always survive.
    """
    restored = copy.deepcopy(snapshot_store)
    snapshot_providers = restored.get("providers")
    live_providers = live_store.get("providers")
    for provider_id in _DEVICE_CODE_BLOCK_PROVIDERS:
        snapshot_block = (
            snapshot_providers.get(provider_id)
            if isinstance(snapshot_providers, dict)
            else None
        )
        live_block = (
            live_providers.get(provider_id)
            if isinstance(live_providers, dict)
            else None
        )
        snapshot_has_refresh = (
            isinstance(snapshot_block, dict)
            and bool(_block_tokens(snapshot_block).get("refresh_token"))
        )
        live_has_refresh = (
            isinstance(live_block, dict)
            and bool(_block_tokens(live_block).get("refresh_token"))
        )
        if not snapshot_has_refresh and not live_has_refresh:
            continue

        if not isinstance(snapshot_providers, dict):
            snapshot_providers = restored["providers"] = {}
        if isinstance(live_block, dict):
            snapshot_providers[provider_id] = copy.deepcopy(live_block)
        else:
            # No current generation exists. Restoring the historical refresh token would
            # resurrect a credential whose single-use token may already be spent.
            snapshot_providers.pop(provider_id, None)

    return restored


def strip_cloned_single_use_oauth_grants(profile_dir: Path) -> dict[str, Any]:
    """Remove forked single-use OAuth grants from a freshly cloned profile.

    Called after any path that copies credential files between profiles (``hermes profile create
    --clone-all``, the dashboard/TUI ``mirror_credentials`` flow). Returns ``{"providers": [...]}``
    of what was stripped. Never raises: a clone must not fail because hygiene
    could not run — the caller logs the summary.
    """
    from hermes_cli.auth import _same_path, _save_auth_store
    stripped: dict[str, Any] = {"providers": []}
    profile_dir = Path(profile_dir)
    auth_path = profile_dir / "auth.json"
    if not auth_path.is_file():
        return stripped
    # A profile auth.json that IS the shared root store (symlink / hardlink) is not a clone;
    # stripping it would delete every profile's single-use grants. _is_same_auth_store swallows
    # a samefile() OSError as "two stores", which here would fail OPEN — so resolve identity
    # positively: same path, or samefile() says so; any error refuses.
    try:
        from hermes_constants import get_default_hermes_root
        root_auth_path = get_default_hermes_root() / "auth.json"
        if _same_path(auth_path, root_auth_path) or (
            root_auth_path.exists() and auth_path.samefile(root_auth_path)
        ):
            return stripped
    except Exception:
        return stripped
    try:
        store = json.loads(auth_path.read_text(encoding="utf-8-sig"))
    except (OSError, json.JSONDecodeError):
        store = None
    if not isinstance(store, dict):
        return stripped
    changed = False
    providers = store.get("providers")
    if isinstance(providers, dict):
        # _load_provider_state has the same root fallback, so dropping the copy keeps the
        # profile working while removing the fork.
        for provider_id in _DEVICE_CODE_BLOCK_PROVIDERS:
            block = providers.get(provider_id)
            if isinstance(block, dict) and _block_tokens(block).get("refresh_token"):
                del providers[provider_id]
                stripped["providers"].append(provider_id)
                changed = True
    if not changed:
        return stripped
    try:
        _save_auth_store(store, target_path=auth_path)
    except Exception:
        logger.debug(
            "Failed to strip cloned single-use OAuth grants from %s", auth_path, exc_info=True)
    return stripped
