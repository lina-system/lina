"""``hermes plugins`` CLI subcommand — list and show the bundled plugins.

Facade: shared primitives (errors, console/config helpers, manifest reading, discovery, status) and the
dispatch table live here; the ``list`` / ``show`` presentation lives in :mod:`hermes_cli.plugins_cmd_listing`.
Bundled opt-in plugins are turned on through ``plugins.enabled`` in config.yaml; ``plugins.disabled``
turns any bundled plugin off."""

from __future__ import annotations

import functools
import logging
import sys
from pathlib import Path
from typing import Any, NoReturn, Optional

from hermes_cli.config import cfg_get
from hermes_cli.plugins_cmd_listing import cmd_list, cmd_show

logger = logging.getLogger(__name__)


class PluginOperationError(Exception):
    """Recoverable plugin manifest failure (CLI exits; HTTP maps to 4xx)."""


def _console():
    """A fresh Rich console (rich is imported lazily)."""
    from rich.console import Console
    return Console()


def _table(columns, **kwargs):
    """A Rich ``Table(**kwargs)`` with ``(header, style)`` *columns* added in order."""
    from rich.table import Table
    table = Table(**kwargs)
    for header, style in columns:
        table.add_column(header, style=style)
    return table


def _fail(console, message: str) -> NoReturn:
    """Print *message* and exit 1."""
    console.print(message)
    sys.exit(1)


def _config_value(*keys: str, default: Any) -> Any:
    """Read ``keys`` from config.yaml; *default* on a missing key or any load failure."""
    try:
        from hermes_cli.config import load_config
        return cfg_get(load_config(), *keys, default=default)
    except Exception:
        return default


def _config_name_set(*keys: str) -> set:
    """A list-valued config key as a set (empty on any failure or non-list)."""
    value = _config_value(*keys, default=[])
    return set(value) if isinstance(value, list) else set()


def _config_str(*keys: str, default: str) -> str:
    """A string config key; empty/missing/failed reads coerce to *default*."""
    return _config_value(*keys, default=default) or default


def _write_config_value(section: str, key: str, value: Any) -> None:
    """Persist ``config[section][key] = value`` to config.yaml (creating the section)."""
    from hermes_cli.config import load_config, save_config
    config = load_config()
    config.setdefault(section, {})[key] = value
    save_config(config)


def _native_manifest_file(plugin_dir: Path) -> Optional[Path]:
    """``plugin.yaml`` (or ``plugin.yml``) under *plugin_dir*, or None when neither exists."""
    from pm.plugin_declarations import native_manifest_file

    try:
        return native_manifest_file(plugin_dir)
    except ValueError as exc:
        raise PluginOperationError(str(exc)) from exc


def _load_yaml_manifest(manifest_file: Path):
    """``yaml.safe_load`` of *manifest_file* (``{}`` when empty); raises on any read/parse error."""
    from pm.plugin_declarations import read_native_manifest

    return read_native_manifest(manifest_file)


def _read_manifest(plugin_dir: Path) -> dict:
    """Read a plugin's ``plugin.yaml``; ``{}`` when it is missing or unreadable."""
    manifest_file = _native_manifest_file(plugin_dir)
    if manifest_file is None:
        return {}
    try:
        return _load_yaml_manifest(manifest_file)
    except Exception as e:
        logger.warning("Failed to read plugin.yaml in %s: %s", plugin_dir, e)
        return {}


def _read_manifest_for_install(plugin_dir: Path) -> dict:
    """A plugin's manifest for dependency preparation: unreadable or malformed stops it."""
    native = _native_manifest_file(plugin_dir)
    if native is None:
        return {}
    try:
        manifest = _load_yaml_manifest(native)
    except Exception as exc:
        raise PluginOperationError(f"Could not read plugin manifest {native}: {exc}") from exc
    if not isinstance(manifest, dict):
        raise PluginOperationError(f"Plugin manifest must be a mapping: {native}")
    return manifest


# ``plugins.disabled`` is an explicit deny-list that wins over the ``plugins.enabled`` allow-list.
_get_disabled_set = functools.partial(_config_name_set, "plugins", "disabled")
_get_enabled_set = functools.partial(_config_name_set, "plugins", "enabled")


def _save_enabled_set(enabled: set) -> None:
    """Frozen old-updater import: never resurrect a raw plugin-selection write."""
    from hermes_cli._old_updater import stop_for_relaunch

    stop_for_relaunch()


_BASIC_AUTH_PLUGIN_KEYS = frozenset({"basic", "dashboard_auth/basic"})


def ensure_basic_auth_plugin_enabled_in_config(cfg: dict) -> bool:
    """Drop the bundled basic dashboard-auth plugin from ``plugins.disabled`` in *cfg*.

    ``hermes setup`` or a hand edit can park it there while ``dashboard.basic_auth`` is configured,
    and password auth then silently fails. Returns True when modified.
    """
    plugins_cfg = cfg.get("plugins")
    disabled = plugins_cfg.get("disabled") if isinstance(plugins_cfg, dict) else None
    if not isinstance(disabled, list) or not (set(disabled) & _BASIC_AUTH_PLUGIN_KEYS):
        return False
    plugins_cfg["disabled"] = sorted(set(disabled) - _BASIC_AUTH_PLUGIN_KEYS)
    return True


def _find_plugin_entry(name: str) -> Optional[tuple]:
    """THE plugin name resolver: the discovered ``(name, version, description, source, dir_path, key)``
    entry for a canonical key or manifest name; else a bare leaf (``exa`` -> ``web/exa``) only when
    unique. Never guesses between two candidates."""
    entries = _discover_all_plugins()
    exact = next((entry for entry in entries if name in (entry[0], entry[5])), None)
    if exact is not None:
        return exact
    leaf_matches = [entry for entry in entries if name == entry[5].split("/")[-1]]
    return leaf_matches[0] if len(leaf_matches) == 1 else None


def _read_manifest_info(d: Path, prefix: str):
    """Display metadata from *d*'s ``plugin.yaml``, or None when it has none."""
    manifest_file = _native_manifest_file(d)
    if manifest_file is None:
        return None
    # Unreadable YAML (or no yaml module) degrades to the directory name, silently.
    try:
        manifest = _load_yaml_manifest(manifest_file)
    except Exception:
        manifest = {}
    if not isinstance(manifest, dict):
        manifest = {}
    name = manifest.get("name", d.name)
    key = f"{prefix}/{d.name}" if prefix else name
    return name, manifest.get("version", ""), manifest.get("description", ""), key


# Manifest kinds active by default (backends auto-load, platforms register lazily, model providers go
# through providers/ discovery). Standalone/exclusive kinds stay opt-in.
_BUNDLED_DEFAULT_ON_KINDS = frozenset({"backend", "platform", "model-provider"})


def _default_on(dir_path) -> bool:
    """True when a bundled plugin is active without a ``plugins.enabled`` entry (its kind is default-on)."""
    path = Path(dir_path)
    if not path.is_dir():
        return False
    manifest_file = _native_manifest_file(path)
    if manifest_file is None:
        return False
    try:
        kind = str(_load_yaml_manifest(manifest_file).get("kind", "standalone")).strip().lower()
    except Exception:
        return False
    return kind in _BUNDLED_DEFAULT_ON_KINDS


def _scan_level(base: Path, skip_names: set, prefix: str, depth: int, seen: dict) -> None:
    """Recursive directory scan matching PluginManager._scan_directory_level."""
    if not base.is_dir():
        return
    try:
        children = sorted(base.iterdir())
    except OSError as exc:
        logger.warning("Skipping unreadable plugin directory %s: %s", base, exc)
        return
    for d in children:
        try:
            if not d.is_dir() or (depth == 0 and skip_names and d.name in skip_names):
                continue
            info = _read_manifest_info(d, prefix)
        except (OSError, PluginOperationError) as exc:
            # Listing skips an unreadable manifest rather than hiding every other plugin.
            logger.warning("Skipping unreadable plugin directory %s: %s", d, exc)
            continue
        if info is None:
            if depth == 0:
                _scan_level(d, set(), f"{prefix}/{d.name}" if prefix else d.name, 1, seen)
            continue
        name, version, description, key = info
        seen.setdefault(key, (name, version, description, "bundled", d, key))


def _discover_all_plugins() -> list:
    """``(name, version, description, source, dir_path, key)`` for every bundled plugin the
    ``PluginManager`` gates; *source* is always ``"bundled"``."""
    seen: dict = {}
    # memory/, context_engine/, computer_use/, model-providers/ and config_backends/ load through dedicated
    # paths, not the PluginManager opt-in surface, so listing them as toggleable plugins would mislead.
    from hermes_cli.plugins import get_bundled_plugins_dir
    _scan_level(get_bundled_plugins_dir(),
                {"memory", "context_engine", "computer_use", "model-providers", "config_backends"}, "", 0, seen)
    return list(seen.values())


def _category_active_names() -> set:
    """Provider names switched on through ``<category>.provider`` config rather than
    ``plugins.enabled`` (the live memory provider), so status never calls them "not enabled"."""
    return {n for n in (_get_current_memory_provider(),) if n}


def _plugin_status(name: str, enabled: set, disabled: set, key: str = "", *,
                   dir_path=None, active: frozenset | set = frozenset()) -> str:
    """User-facing activation state for a plugin name or key. Mirrors ``gate_manifest``: an explicit
    disable wins, then the allow-list, then the activations that need no list entry — default-on
    kinds (*dir_path*) and category-selected providers (*active*, see :func:`_category_active_names`)."""
    names = {name, key}
    if names & disabled:
        return "disabled"
    if names & enabled or names & active:
        return "enabled"
    if dir_path is not None and _default_on(dir_path):
        return "enabled"
    return "not enabled"


# ── Provider category config accessors ──────────────────────────────────────────────────────


# memory.provider ("" = built-in) and context.engine config accessors.
_get_current_memory_provider = functools.partial(_config_str, "memory", "provider", default="")
_get_current_context_engine = functools.partial(_config_str, "context", "engine", default="compressor")
_save_memory_provider = functools.partial(_write_config_value, "memory", "provider")
_save_context_engine = functools.partial(_write_config_value, "context", "engine")


_PLUGIN_ACTIONS = {
    "list": lambda args: cmd_list(args),
    "ls": lambda args: cmd_list(args),
    "show": lambda args: cmd_show(args.name),
    "info": lambda args: cmd_show(args.name),
    None: lambda args: cmd_list(args),
}


def plugins_command(args) -> None:
    """Dispatch hermes plugins subcommands."""
    action = getattr(args, "plugins_action", None)
    handler = _PLUGIN_ACTIONS.get(action)
    if handler is None:
        _fail(_console(), f"[red]Unknown plugins action: {action}[/red]")
    handler(args)
