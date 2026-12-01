"""Read-only presentation: ``hermes plugins list`` and ``show``.

Sibling of :mod:`hermes_cli.plugins_cmd` (the facade re-exports the names other modules use and is
imported late here, never at module level).
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any


def _pc():
    """The facade, read at call time: tests patch ``plugins_cmd.<name>`` and sibling calls must see it."""
    from hermes_cli import plugins_cmd
    return plugins_cmd


_STATUS_MARKUP = {"disabled": "[red]disabled[/red]", "enabled": "[green]enabled[/green]"}


def cmd_list(args: Any | None = None) -> None:
    """List the bundled plugins with their enabled/disabled state."""
    console = _pc()._console()
    enabled = _pc()._get_enabled_set()
    disabled = _pc()._get_disabled_set()
    active = _pc()._category_active_names()
    rows = [
        (name, _pc()._plugin_status(name, enabled, disabled, key=key, dir_path=_dir, active=active),
         str(version), description, source)
        for name, version, description, source, _dir, key in _pc()._discover_all_plugins()
    ]
    if getattr(args, "enabled", False):
        rows = [row for row in rows if row[1] == "enabled"]

    if getattr(args, "json", False):
        keys = ("name", "status", "version", "description", "source")
        print(json.dumps([dict(zip(keys, row)) for row in rows], indent=2))
        return

    if getattr(args, "plain", False):
        for name, status, version, _description, source in rows:
            print(f"{status:12} {source:8} {version:8} {name}")
        return

    if not rows:
        console.print("[dim]No plugins matched the selected filters.[/dim]")
        return

    table = _pc()._table(
        (("Name", "bold"), ("Status", None), ("Version", "dim"), ("Description", None), ("Source", "dim")),
        title="Plugins", show_lines=False)
    for name, status_name, version, description, source in rows:
        table.add_row(name, _STATUS_MARKUP.get(status_name, "[yellow]not enabled[/yellow]"),
                      version, description, source)
    console.print()
    console.print(table)
    console.print()
    console.print("[dim]Enable/disable:[/dim] list the name under plugins.enabled / plugins.disabled in config.yaml")


def cmd_show(name: str) -> None:
    """Show details for a single plugin, including declared emits/listens."""
    console = _pc()._console()
    match = _pc()._find_plugin_entry(name)
    if match is None:
        console.print(f"[red]Plugin '{name}' not found.[/red]")
        _pc()._fail(console, "[dim]List bundled plugins:[/dim] hermes plugins list")

    pname, version, description, source, dir_path, key = match
    manifest = _pc()._read_manifest(Path(dir_path)) if dir_path else {}
    emits = manifest.get("emits") or []
    listens = manifest.get("listens") or []
    status = _pc()._plugin_status(pname, _pc()._get_enabled_set(), _pc()._get_disabled_set(), key=key,
                                  dir_path=dir_path, active=_pc()._category_active_names())
    console.print()
    console.print(f"[bold]{pname}[/bold]" + (f" [dim]v{version}[/dim]" if version else ""))
    if description:
        console.print(description)
    console.print(f"[dim]Status:[/dim] {status}")
    console.print(f"[dim]Source:[/dim] {source}")
    console.print(f"[dim]Key:[/dim] {key}")
    console.print("[dim]Emits:[/dim] " + (", ".join(emits) if emits else "[dim](none)[/dim]"))
    console.print("[dim]Listens:[/dim] " + (", ".join(listens) if listens else "[dim](none)[/dim]"))
    console.print()
