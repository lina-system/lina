"""Saved tool opt-ins must reach the real schema without leaking across platforms."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest


def _names(selection, disabled=None):
    from model_tools import get_tool_definitions

    return {
        row["function"]["name"]
        for row in get_tool_definitions(
            selection, disabled_toolsets=disabled, quiet_mode=True,
            skip_tool_search_assembly=True,
        )
        if row["function"]["name"].startswith("kanban_")
    }


@pytest.mark.parametrize("legacy", [False, True])
def test_selection_is_scoped_and_preserves_worker_and_deny_boundaries(legacy, tmp_path, monkeypatch):
    monkeypatch.setattr(Path, "home", lambda: tmp_path)
    monkeypatch.delenv("HERMES_KANBAN_TASK", raising=False)
    monkeypatch.delenv("HERMES_KANBAN_BOARD", raising=False)
    from hermes_cli.config import load_config, save_config
    from hermes_cli.tools_config import _get_platform_tools
    from agent.delegation_context import delegated_child_context

    save_config({"toolsets": ["kanban"] if legacy else [], "platform_toolsets": {"telegram": ["kanban"]}})
    # The same profile concurrently builds an explicitly opted-in schema and
    # an all/default schema. A platform grant must not become a cached global grant.
    with ThreadPoolExecutor(max_workers=2) as pool:
        named, broad = list(pool.map(_names, [["kanban"], ["hermes-cli"]]))
    assert "kanban_create" in named
    assert bool(broad) is legacy
    assert bool(_names(None)) is legacy
    assert bool(_names(["all"])) is legacy
    assert not _names(["kanban"], ["kanban"])
    assert not _names([])
    assert bool(_names(sorted(_get_platform_tools(load_config(), "cli")))) is legacy
    # An explicitly saved (non-empty) selection is authoritative over the legacy key.
    cfg = load_config()
    cfg["platform_toolsets"]["cli"] = ["file"]
    save_config(cfg)
    assert not _names(sorted(_get_platform_tools(load_config(), "cli")))

    monkeypatch.setenv("HERMES_KANBAN_TASK", "t_worker")
    worker = _names(["file"])
    assert "kanban_complete" in worker
    assert "kanban_list" not in worker
    with delegated_child_context():
        assert not _names(["kanban"])
    assert "kanban_complete" in _names(["file"])
