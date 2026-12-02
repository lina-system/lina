"""Old-updater compat surface: the remote model-catalog manifest is gone (LINA lists magpie's
``/v1/models``), but an updater from before the removal still imports this name after the checkout
swap (``tests/compat/old_updater_surface.json``)."""

from __future__ import annotations

from pathlib import Path


def seed_cache_from_checkout(project_root: Path | str) -> bool:
    """No catalog to seed any more."""
    return False
