"""Frozen launcher-repair names an old updater still imports."""

from __future__ import annotations

from pathlib import Path


def _sync_windows_cli_launchers(root: Path) -> list[Path]:
    # Shim to stop the old updater doing work until relaunch. Copy no launchers.
    return []


def migrate_windows_bin_path(root) -> bool:
    # Shim for the old updater's post-update tail. Windows is not supported: nothing to migrate.
    return False
