"""Tell configs that still declare an idle/daily ``session_reset`` that it is no longer applied.

Core stopped rotating gateway conversations on timers (1d5d059410) and reads nothing under
``session_reset``. A household that relied on it silently gets conversations that never end and
a bill that grows with them, so gateway startup and ``hermes doctor`` say so. This module reports
and never rewrites or drops the key.
"""
from __future__ import annotations

from typing import Any, Optional, Tuple

_TIMED_MODES = frozenset({"idle", "daily", "both"})


def retired_reset_policy(config: Any) -> Optional[tuple[str, str]]:
    """``(config_path, mode)`` for a timed ``session_reset`` the config still declares, else None.

    Looks at the top-level block and the ``gateway:`` form the pre-removal loader also accepted.
    """
    if not isinstance(config, dict):
        return None
    gateway = config.get("gateway")
    for path, block in (
        ("session_reset", config.get("session_reset")),
        ("gateway.session_reset", gateway.get("session_reset") if isinstance(gateway, dict) else None),
    ):
        if isinstance(block, dict):
            mode = str(block.get("mode") or "").strip().lower()
            if mode in _TIMED_MODES:
                return path, mode
    return None


def format_notice(path: str, mode: str) -> str:
    return (
        f"{path}.mode: {mode} is no longer applied: gateway conversations reset only on /new or "
        "/reset. Idle/daily resets are no longer part of LINA."
    )
