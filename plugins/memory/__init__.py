"""Memory provider plugin discovery: bundled ``plugins/memory/<name>/``. A provider is activated by
name (``memory.provider``, one at a time).
"""

from __future__ import annotations

import importlib.util
import logging
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import List, Optional, Tuple, TYPE_CHECKING

from hermes_cli.config import cfg_get
from plugins import plugin_loader as _loader

if TYPE_CHECKING:
    from agent.memory_provider import MemoryProvider

logger = logging.getLogger(__name__)

_MEMORY_PLUGINS_DIR = Path(__file__).parent
# Per Hermes home (plugin managers are per home too): pruning under one multiplexed profile must
# only retract that profile's provider skills, never a sibling profile's.
_REGISTERED_MEMORY_PROVIDER_SKILLS: dict[str, dict[str, Path]] = {}
# Bundled providers whose directory is not named like the provider: ``memory.provider: lina-memory`` is
# ``plugins/memory/lina/`` (lina#20).
_BUNDLED_DIRS = {"lina-memory": "lina"}
_BUNDLED_NAMES = {directory: name for name, directory in _BUNDLED_DIRS.items()}
# Native extensions whose first import must not race another thread (#58083 warm-up).
_NATIVE_WARM_IMPORTS: tuple[str, ...] = ("numpy",)


def _registered_skills_for_active_home() -> dict[str, Path]:
    from hermes_constants import hermes_home_key

    return _REGISTERED_MEMORY_PROVIDER_SKILLS.setdefault(hermes_home_key(), {})


def _module_name(provider_dir: Path) -> str:
    """``plugins.memory.<directory>``: the module name the loader owns for a provider."""
    return f"plugins.memory.{provider_dir.name}"


def _iter_provider_dirs() -> list[tuple[str, Path]]:
    """``(name, path)`` for each bundled provider."""
    return [(_BUNDLED_NAMES.get(child.name, child.name), child) for child in _loader.iter_plugin_dirs(_MEMORY_PLUGINS_DIR)]


def find_provider_dir(name: str) -> Optional[Path]:
    """Provider name -> its bundled directory, or None."""
    bundled = _MEMORY_PLUGINS_DIR / _BUNDLED_DIRS.get(name, name)
    return bundled if bundled.is_dir() and (bundled / "__init__.py").exists() else None


def list_memory_provider_names() -> list[str]:
    """Cheap name-only listing (directory scan, no import or availability check) — safe at
    module-import time (dashboard dropdown)."""
    return sorted(name for name, _ in _iter_provider_dirs())


def discover_memory_providers() -> list[tuple[str, str, bool]]:
    """``[(name, description, is_available), ...]`` for each bundled provider."""
    return [
        (name, _loader.read_plugin_description(child),
         _loader.probe_availability(lambda c=child: _load_provider_from_dir(c, register_skills=False)))
        for name, child in _iter_provider_dirs()
    ]


def load_memory_provider(name: str, *, register_skills: Optional[bool] = None) -> Optional[MemoryProvider]:
    """Load a bundled MemoryProvider by name; None if not found or failing to load. Skills register
    only for the configured active provider unless ``register_skills`` is explicit, so inspecting
    inactive providers leaves no registry side effects."""
    if register_skills is None:
        register_skills = name == _get_active_memory_provider()

    provider_dir = find_provider_dir(name)
    if provider_dir is None:
        logger.debug("Memory provider '%s' not found in bundled plugins", name)
        return None
    return _loader.load_named(
        name, provider_dir, lambda d: _load_provider_from_dir(d, register_skills=register_skills),
        kind="Memory provider", noun="provider", logger=logger)


def import_memory_provider_module(name: Optional[str] = None) -> bool:
    """Import the provider's module (default: the configured ``memory.provider``) WITHOUT
    constructing a provider — the later ``load_memory_provider`` then hits ``sys.modules``
    instead of a fresh native extension load. Exists so ``hermes acp`` can pay the heavy
    import (numpy / ML stack) on the main thread before any other thread starts: on Windows
    a first-time native import racing another thread's import chain deadlocked
    ``session/new`` (#58083). False when no provider is configured, the provider is
    unknown or its import fails (agent init reports that)."""
    name = name or _get_active_memory_provider()
    if not name:
        return False
    imported = False
    try:
        if provider_dir := find_provider_dir(name):
            imported = _load_package(provider_dir) is not None
    except Exception:
        logger.debug("memory provider '%s' warm-up import failed", name, exc_info=True)
    if imported:
        # The deadlock is numpy's lazy ``_core`` init; embedding-backed providers (e.g. the
        # hindsight plugin) defer that import to ``is_available()`` (sentence_transformers), so
        # the provider module alone leaves it unwarmed. Every reporter's workaround was a plain ``import numpy`` up front.
        for module in _NATIVE_WARM_IMPORTS:
            try:
                importlib.import_module(module)
            except Exception:
                logger.debug("warm-up import of %s skipped", module, exc_info=True)
    return imported


def _load_package(provider_dir: Path):
    """Import the provider package at *provider_dir* as ``plugins.memory.<directory>``; None on failure."""
    return _loader.load_plugin_module(
        _module_name(provider_dir), provider_dir, parents=("plugins", "plugins.memory"), logger=logger)


def import_provider_module(name: str, submodule: Optional[str] = None):
    """The package (or ``<package>.<submodule>``) of bundled provider *name*, resolved through
    ``find_provider_dir`` so a provider whose directory is not named like it (``lina-memory`` ->
    ``lina``) imports from the same place the loader uses. Raises ``ImportError`` when the provider
    does not exist or lacks the submodule.
    """
    provider_dir = find_provider_dir(name)
    if provider_dir is None:
        raise ImportError(f"memory provider {name!r} is not installed")
    package = _load_package(provider_dir)
    if package is None:
        raise ImportError(f"memory provider {name!r} failed to import")
    return importlib.import_module(f"{package.__name__}.{submodule}") if submodule else package


def _instantiate_subclass(namespace) -> Optional[MemoryProvider]:
    """First instantiable ``MemoryProvider`` subclass found among *namespace*'s attributes."""
    from agent.memory_provider import MemoryProvider

    for attr_name in dir(namespace):
        attr = getattr(namespace, attr_name, None)
        if isinstance(attr, type) and issubclass(attr, MemoryProvider) and attr is not MemoryProvider:
            try:
                return attr()
            except Exception:
                pass
    return None


def _load_provider_from_dir(provider_dir: Path, *, register_skills: bool = True) -> Optional[MemoryProvider]:
    """Import a provider module; ``register(ctx)`` first, else a top-level subclass."""
    name = provider_dir.name
    mod = _load_package(provider_dir)
    if mod is None:
        return None

    if hasattr(mod, "register"):
        collector = _ProviderCollector(name, register_skills=register_skills)
        try:
            collector.collect(mod.register, source=mod.__file__)
        except Exception as e:
            # A raise AFTER register_memory_provider() must not cost us the provider:
            # falling through to the subclass scan would hand back a bare second
            # instance — a silent downgrade that looks like success.
            if collector.provider is None:
                logger.debug("register() failed for %s: %s", name, e)
            else:
                logger.warning(
                    "Memory provider '%s' raised after registering (%s) — "
                    "using the registered provider; later registrations were skipped",
                    name, e,
                )
        if collector.provider:
            return collector.provider

    return _instantiate_subclass(mod)


class _ProviderCollector:
    """Plugin context for memory providers: captures ``register_memory_provider``
    (the one call the activation path owns) and delegates other ``register_*``
    calls to a real ``PluginContext`` so providers have the full plugin surface."""

    def __init__(self, name: str, *, register_skills: bool = True):
        self.name = name
        self.provider = None
        self._register_skills = register_skills
        self._context = None
        self._hook_source = None

    def collect(self, register, *, source=None):
        """Run ``register`` with this collector; hooks it registers form the fallback group that
        general discovery of the same source replaces (see ``PluginLedgerMixin``)."""
        from hermes_cli.plugins_ledger import _hook_source_of

        module = sys.modules.get(getattr(register, "__module__", ""))
        self._hook_source = _hook_source_of(self.name, SimpleNamespace(__file__=source) if source else module)
        manager = self._plugin_context()._manager
        with manager._discovery_lock:
            manager._drop_fallback_hooks(self._hook_source)
            register(self)

    def register_hook(self, hook_name, callback, *, hold_stream=False):
        context = self._plugin_context()
        with context._manager._discovery_lock:
            return context._manager._register_fallback_hook(
                context, self._hook_source, hook_name, callback, hold_stream=hold_stream)

    def register_memory_provider(self, provider):
        self.provider = provider

    def register_skill(self, *args, **kwargs):
        """Forward skills to the plugin registry, tracking qualified name + path so
        switching the active provider can retract the previous one's skills. Gated
        on ``register_skills`` so inspecting an inactive provider has no side effects."""
        if not self._register_skills:
            return
        try:
            self._plugin_context().register_skill(*args, **kwargs)
            qualified_name = f"{self.name}:{args[0] if args else kwargs.get('name')}"

            from hermes_cli.plugins import get_plugin_manager

            registered_path = get_plugin_manager().find_plugin_skill(qualified_name)
            if registered_path is not None:
                _registered_skills_for_active_home()[qualified_name] = registered_path
        except Exception as exc:
            logger.debug("Memory provider '%s' failed to register skill: %s", self.name, exc)

    def register_cli_command(self, *args, **kwargs):
        pass  # CLI registration happens via discover_plugin_cli_commands()

    def __getattr__(self, attr: str):
        """Delegate any other ``register_*`` call to a real ``PluginContext`` (a
        hand-maintained stub drifted: unknown calls raised and cost the provider).
        Non-``register_*`` attributes raise normally so a typo still fails loudly."""
        if not attr.startswith("register_"):
            raise AttributeError(attr)

        def _forward(*args, **kwargs):
            try:
                return self._plugin_context().__getattribute__(attr)(*args, **kwargs)
            except Exception as exc:
                # A secondary registration must not cost the provider itself.
                logger.warning("Memory provider '%s' failed to %s: %s", self.name, attr, exc)
                return None

        return _forward

    def _plugin_context(self):
        """A real ``PluginContext``, built once on demand: the common provider that only
        calls ``register_memory_provider`` must not pay for importing the plugin manager."""
        if self._context is None:
            from hermes_cli.plugins import PluginContext, PluginManifest, get_plugin_manager

            manifest = PluginManifest(name=self.name, key=self.name)
            self._context = PluginContext(manifest, get_plugin_manager())
        return self._context


def _get_active_memory_provider() -> Optional[str]:
    """Active provider name from config.yaml (``memory.provider``), or None. Reads config only."""
    try:
        from hermes_cli.config import load_config
        config = load_config()
        return cfg_get(config, "memory", "provider") or None
    except Exception:
        return None


def _prune_inactive_memory_provider_skills(active_provider: Optional[str] = None) -> None:
    """Remove tracked skills that no longer belong to the active provider."""
    if active_provider is None:
        active_provider = _get_active_memory_provider()

    from hermes_cli.plugins import get_plugin_manager

    manager = get_plugin_manager()
    registered = _registered_skills_for_active_home()
    for qualified_name, registered_path in list(registered.items()):
        if qualified_name.partition(":")[0] == active_provider:
            continue
        if manager.find_plugin_skill(qualified_name) == registered_path:
            manager.remove_plugin_skill(qualified_name)
        registered.pop(qualified_name, None)


def driven_providers(name: Optional[str]) -> list[str]:
    """The providers *name* drives as adapters from the one memory slot (``drives:`` in its ``plugin.yaml``):
    their CLI commands are offered while it holds the slot, and their setup keeps it there."""
    plugin_dir = find_provider_dir(name) if name else None
    if plugin_dir is None:
        return []
    try:
        from utils import fast_safe_load
        with open(plugin_dir / "plugin.yaml", encoding="utf-8-sig") as f:
            drives = (fast_safe_load(f) or {}).get("drives") or []
    except Exception:  # health: allow BLE001 -- an unreadable manifest drives nothing
        return []
    return [d for d in drives if isinstance(d, str) and d != name] if isinstance(drives, list) else []


def slot_provider_for(name: str) -> str:
    """The provider that should hold the memory slot when *name* is set up: the active one if it drives *name*."""
    active = _get_active_memory_provider()
    return active if active and name in driven_providers(active) else name


def discover_plugin_cli_commands() -> list[dict]:
    """CLI commands for the **active** memory plugin and the providers it drives (``drives:``). Imports just
    their ``cli.py`` (``register_cli(subparser)``), never a provider module, so it is safe during argparse
    setup. One dict per provider with a CLI: name/help/description/setup_fn/handler_fn/plugin."""
    active_provider = _get_active_memory_provider() if _MEMORY_PLUGINS_DIR.is_dir() else None
    if not active_provider:
        return []
    return [cmd for name in (active_provider, *driven_providers(active_provider))
            for cmd in _provider_cli_command(name)]


def _provider_cli_command(active_provider: str) -> list[dict]:
    plugin_dir = find_provider_dir(active_provider)
    if not plugin_dir or not (plugin_dir / "cli.py").exists():
        return []

    module_name = _module_name(plugin_dir) + ".cli"
    try:
        cli_mod = sys.modules.get(module_name)
        if cli_mod is None:
            spec = importlib.util.spec_from_file_location(module_name, str(plugin_dir / "cli.py"))
            if not spec or not spec.loader:
                return []
            cli_mod = importlib.util.module_from_spec(spec)
            sys.modules[module_name] = cli_mod
            spec.loader.exec_module(cli_mod)

        register_cli = getattr(cli_mod, "register_cli", None)
        if not callable(register_cli):
            return []
        desc = _loader.read_plugin_description(plugin_dir)
        return [{
            "name": active_provider,
            "help": desc or f"Manage {active_provider} memory plugin",
            "description": desc or "",
            "setup_fn": register_cli,
            "handler_fn": getattr(cli_mod, f"{active_provider}_command", None),
            "plugin": active_provider,
        }]
    except Exception:  # health: allow BLE001 -- a provider whose CLI fails to import must not cost hermes its CLI
        # Fixed text only: a provider's import error can carry config values, so neither the exception nor a
        # traceback is logged here (CodeQL: clear-text logging). `hermes memory status` shows the provider state.
        logger.debug("Failed to scan the CLI of a memory plugin")
        return []
