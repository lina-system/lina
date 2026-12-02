"""Worker-local plugin member discovery and config snapshots. No application dependency imports.

Discovery and snapshots happen only while the install lock is held. The stdlib
boot journal owns crash recovery.
"""
from __future__ import annotations

from pathlib import Path

from pm.filesystem import read_bytes_or_none
from pm.workspace import enabled_plugin_dirs, _is_member_candidate


def candidate_members(extra_dirs=(), **selection):
    selected = enabled_plugin_dirs(**selection)
    for source in selected:
        validate_manifest(source)
    members = [source for source in selected if _is_member_candidate(source)]
    for directory in extra_dirs:
        directory = Path(directory)
        if directory not in members and _is_member_candidate(directory):
            members.append(directory)
    return members


def selection_snapshot() -> dict[Path, bytes | None]:
    from pm.plugins_state import dependency_homes
    return {home / "config.yaml": read_bytes_or_none(home / "config.yaml")  # config-reader: ok — pm publication: byte-level compare-and-swap rewrite of the local file
            for home in dependency_homes()}


def validate_manifest(source: Path) -> dict:
    from pm.plugin_declarations import read_python_declaration, manifest_version_error

    manifest = read_python_declaration(source).manifest
    reason = manifest_version_error(manifest, source.name)
    if reason:
        raise ValueError(reason)
    return manifest
