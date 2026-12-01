"""Provider module registry.

Provider profiles live in bundled plugins: ``plugins/model-providers/<name>/``
(shipped with hermes-agent). Each plugin directory contains:
  - ``__init__.py`` — calls ``register_provider(profile)`` at import
  - ``plugin.yaml`` — manifest (name, kind: model-provider, version, description)

Discovery is lazy: the first call to ``get_provider_profile()`` or
``list_providers()`` imports the bundled plugins once per process.

For backward compatibility, ``providers/*.py`` files (other than ``base.py``
and ``__init__.py``) are still discovered via ``pkgutil.iter_modules``.
New profiles should prefer the plugin layout.

Usage::

    from providers import get_provider_profile
    profile = get_provider_profile("nvidia")   # ProviderProfile or None
    profile = get_provider_profile("kimi")     # checks name + aliases
"""

from __future__ import annotations

import importlib
import importlib.util
import logging
import sys
from contextvars import ContextVar
from pathlib import Path
from typing import Any

from providers.base import ProviderProfile

logger = logging.getLogger(__name__)

# Bundled plugins and legacy ``providers/<name>.py``.
_REGISTRY: dict[str, ProviderProfile] = {}
_ALIASES: dict[str, str] = {}
# Where the CURRENT registration of each name came from: "bundled" / "runtime" (legacy module,
# direct call).
_SOURCES: dict[str, str] = {}
_current_source: str | None = None
_PROVIDER_LIST_CACHE: list[ProviderProfile] | None = None
# Bumped by every registration: memos over the registry key on it.
_REGISTRY_GENERATION = 0
_discovered = False
_discovering = False


# Set by :func:`bundled_profiles`: registrations made in this context are collected, nothing else.
_COLLECT: ContextVar[list | None] = ContextVar("_provider_collect", default=None)

# Repo-root ``plugins/model-providers/`` — populated at discovery time.
_BUNDLED_PLUGINS_DIR = (
    Path(__file__).resolve().parent.parent / "plugins" / "model-providers"
)


def _sync_auth_registry() -> None:
    """Mirror profiles into the ``hermes_cli`` snapshots (auth registry, picker catalog) that are loaded.

    ``hermes_cli.auth`` takes its own snapshot of ``list_providers()`` when it is imported. If a
    plugin's imports pull that module in while :func:`_discover_providers` is still running, the
    snapshot is partial and later plugins never reach the auth registry ("Unknown provider",
    #102123). Calling back into auth once discovery is complete closes that window. Looked up via
    ``sys.modules`` on purpose: this layer must never import ``hermes_cli`` (that would run auth's
    top-level code mid-scan and risk a circular import). Never raises: registration must not fail
    because of the auth mirror.
    """
    for module, attr in (
        ("hermes_cli.auth", "sync_plugin_provider_registry"),
        ("hermes_cli.models_catalog_static", "sync_plugin_provider_catalog"),
        ("hermes_cli.config_provider_env", "sync_registered_providers"),
    ):
        sync = getattr(sys.modules.get(module), attr, None)
        if sync is None:
            continue
        try:
            sync()
        except Exception as exc:  # pragma: no cover — never break discovery
            logger.debug("%s sync skipped: %s", module, exc)


def register_provider(profile: ProviderProfile) -> None:
    """Register a provider profile by name and aliases; a later registration with the same name
    replaces the earlier one."""
    global _PROVIDER_LIST_CACHE, _REGISTRY_GENERATION
    collect = _COLLECT.get()
    if collect is not None:
        collect.append(profile)
        return
    _REGISTRY_GENERATION += 1
    _REGISTRY[profile.name] = profile
    _SOURCES[profile.name] = _current_source or "runtime"
    for alias in profile.aliases:
        _ALIASES[alias] = profile.name
    _PROVIDER_LIST_CACHE = None
    if _discovered and not _discovering:  # post-discovery registration: mirror it immediately
        _sync_auth_registry()


# ``has_named_custom_provider`` walks the provider registry (``_shadowed_by_builtin`` →
# ``resolve_provider``, which formats an AuthError for unregistered names) and loads config
# on every call — ~2.5 ms per miss (Enough1122's profile on #120901, 40-50x the old miss
# path). This sits on the profile-miss path that ``model_metadata._strip_provider_prefix``
# reaches per model/prefix, so it must not be paid per iteration. Memo per home keyed on
# the config file's ``file_signature`` — the same invalidation signal ``load_config`` uses —
# so an edit re-arms the next lookup, and multiplex homes never borrow each other's answers.
_NAMED_CUSTOM_MEMO: dict[str, dict[str, bool]] = {}
_NAMED_CUSTOM_MEMO_SIG: dict[str, Any] = {}
_NAMED_CUSTOM_MEMO_NO_SIG = object()


def _has_named_custom_provider(name: str, home: Path | None, hkey: str) -> bool:
    """``has_named_custom_provider`` memoized on the home's config cache version."""
    from hermes_cli.config_backend import config_cache_version

    try:
        sig = config_cache_version(home / "config.yaml") if home is not None else None
    except OSError:
        sig = None  # no readable config: nothing configured, stable until one appears
    memo = _NAMED_CUSTOM_MEMO.get(hkey)
    if memo is None or _NAMED_CUSTOM_MEMO_SIG.get(hkey, _NAMED_CUSTOM_MEMO_NO_SIG) != sig:
        memo = {}
        _NAMED_CUSTOM_MEMO[hkey] = memo
        _NAMED_CUSTOM_MEMO_SIG[hkey] = sig
    if name in memo:
        return memo[name]
    from hermes_cli.runtime_provider_custom import has_named_custom_provider

    memo[name] = has_named_custom_provider(name)
    return memo[name]


# The profile whose wire policy configured custom routes (``custom``, ``custom:<name>``, a named
# ``providers:`` entry) use: every model call goes through magpie, so there is no separate custom profile.
CUSTOM_ROUTE_PROFILE = "magpie"


def get_provider_profile(name: str) -> ProviderProfile | None:
    """Look up a provider profile by name or alias.

    Returns None if the provider has no profile (falls back to generic).
    """
    from agent.safe_worker_policy import safe_worker_enabled

    if safe_worker_enabled():
        return None
    if not _discovered:
        _discover_providers()
    home, key = _bound_home()

    def lookup(n: str) -> ProviderProfile | None:
        return _REGISTRY.get(_ALIASES.get(n, n))

    profile = lookup(name)
    is_custom_route = isinstance(name, str) and (name.lower() == "custom" or name.lower().startswith("custom:"))
    # Custom routes share the magpie wire policy (OpenAI-compatible chat completions) unless a
    # plugin explicitly registered that route. Other names retain exact lookup.
    if profile is None and is_custom_route:
        profile = lookup(CUSTOM_ROUTE_PROFILE)
    # Bare named custom providers (not ``custom:<name>``) that are configured in
    # ``providers:`` / ``custom_providers:`` but lack an explicit profile entry
    # also share the generic wire policy. The helper is memoized (see
    # ``_has_named_custom_provider``) so the miss path stays cheap for per-model loops.
    if profile is None and isinstance(name, str) and not is_custom_route:
        if _has_named_custom_provider(name, home, key):
            profile = lookup(CUSTOM_ROUTE_PROFILE)
    return profile


def routed_model_rejects_vision_tool_messages(provider: str, model: str) -> bool:
    """Whether an active route or its aggregator-targeted model rejects image tool parts.

    Routing aggregators such as ``openrouter`` send vendor-prefixed model IDs
    (for example, ``xiaomi/mimo-v2.5``), but their own profile cannot describe
    every routed provider's tool-message compatibility. Preserve the transport
    profile as the default and consult a registered target profile only for
    routing aggregators. Missing or unrecognized identities deliberately fail open.
    """
    provider_name = str(provider or "").strip().lower()
    profile = get_provider_profile(provider_name)
    if profile is not None and profile.supports_vision_tool_messages is False:
        return True
    # Routing aggregators accept a ``vendor/model`` identifier while the request is sent
    # to the aggregator; the target provider can have stricter message-shape support than
    # the aggregator's generic OpenAI-compatible transport profile.
    from hermes_cli.providers import is_routing_aggregator
    if not is_routing_aggregator(provider_name):
        return False

    target_name, separator, _ = str(model or "").strip().partition("/")
    if not separator or not target_name:
        return False
    target_profile = get_provider_profile(target_name.strip().lower())
    return target_profile is not None and target_profile.supports_vision_tool_messages is False


_HOST_PROFILE_MEMO: dict[tuple, tuple[tuple, ProviderProfile | None]] = {}


def registry_generation() -> int:
    """Counter bumped by every provider registration; key memos of profile answers on it."""
    return _REGISTRY_GENERATION


def bound_registry_key() -> tuple[str, int]:
    """``(bound home key, registry generation)``.

    Key for per-home memos of profile-derived answers: a configured named custom provider is per
    home, and any registration moves the generation.
    """
    if not _discovered:
        _discover_providers()
    return _bound_home()[1], _REGISTRY_GENERATION


def _host_claims(host: str, claimed: str) -> bool:
    claimed = str(claimed or "").strip().lower().rstrip(".")
    return bool(claimed) and (host == claimed or host.endswith("." + claimed))


def profile_for_host(url: str, *, metadata: bool = False) -> ProviderProfile | None:
    """The registered profile whose declared ``hostnames`` match *url*'s host (exact or subdomain).

    *metadata* also matches ``metadata_hostnames``. Memoized per host until the registry changes,
    because wire paths ask on every request.
    """
    from agent.safe_worker_policy import safe_worker_enabled
    from utils import base_url_hostname

    host = base_url_hostname(url) if url else ""
    if not host or safe_worker_enabled():
        return None
    if not _discovered:
        _discover_providers()
    token = (_REGISTRY_GENERATION, id(_REGISTRY), len(_REGISTRY))
    memo_key = (host, metadata)
    cached = _HOST_PROFILE_MEMO.get(memo_key)
    if cached is not None and cached[0] == token:
        return cached[1]
    found = None
    for profile in list_providers():
        hosts = (*profile.hostnames, *profile.metadata_hostnames) if metadata else profile.hostnames
        if any(_host_claims(host, claimed) for claimed in hosts):
            found = profile
            break
    _HOST_PROFILE_MEMO[memo_key] = (token, found)
    return found


def list_providers() -> list[ProviderProfile]:
    """Return all registered provider profiles (one per canonical name)."""
    from agent.safe_worker_policy import safe_worker_enabled

    if safe_worker_enabled():
        return []
    global _PROVIDER_LIST_CACHE
    if not _discovered:
        _discover_providers()
    if _PROVIDER_LIST_CACHE is None:
        # Deduplicate: _REGISTRY has canonical names; _ALIASES points to same objects
        seen: set[int] = set()
        cache: list[ProviderProfile] = []
        for profile in _REGISTRY.values():
            if id(profile) not in seen:
                seen.add(id(profile))
                cache.append(profile)
        _PROVIDER_LIST_CACHE = cache
    return list(_PROVIDER_LIST_CACHE)


def unlisted_provider_names() -> set[str]:
    """Registered profiles that discovery surfaces (provider pickers, setup lists, the accounts tab)
    must not offer: pre-release ones the user has not opted into.

    Resolution never consults this: an unlisted profile still resolves, authenticates and serves
    turns by name. A raising ``listed()`` counts as unlisted, because a broken gate must never
    advertise a dark launch.
    """
    hidden: set[str] = set()
    for profile in list_providers():
        try:
            if not profile.listed():
                hidden.add(profile.name)
        except Exception:
            logger.debug("provider %s listed() raised; hiding it", profile.name, exc_info=True)
            hidden.add(profile.name)
    return hidden


def _bound_home() -> tuple[Path | None, str]:
    """The profile home bound right now and its key; ``(None, "")`` when unresolvable."""
    try:
        from hermes_constants import get_hermes_home, hermes_home_key

        home = Path(get_hermes_home())
        return home, hermes_home_key(home)
    except Exception:  # health: allow BLE001 -- as before in _bound_home_layer: an unresolvable home reads as no home
        return None, ""


def _import_plugin_dir(plugin_dir: Path) -> None:
    """Import a single bundled plugin directory so it self-registers, under a stable import path
    (``plugins.model_providers.<name>``) so relative imports within the plugin work."""
    if not (plugin_dir / "__init__.py").exists():
        return
    _exec_plugin_module(plugin_dir, f"plugins.model_providers.{plugin_dir.name.replace('-', '_')}")


def _exec_plugin_module(plugin_dir: Path, module_name: str) -> None:
    global _current_source
    if module_name in sys.modules:
        return  # already imported

    _current_source = "bundled"
    try:
        spec = importlib.util.spec_from_file_location(
            module_name, plugin_dir / "__init__.py", submodule_search_locations=[str(plugin_dir)]
        )
        if spec is None or spec.loader is None:
            return
        module = importlib.util.module_from_spec(spec)
        sys.modules[module_name] = module
        spec.loader.exec_module(module)
    except Exception as exc:  # health: allow BLE001 -- plugin import boundary (moved from _import_plugin_dir): one broken plugin never breaks discovery
        logger.warning("Failed to load bundled provider plugin %s: %s", plugin_dir.name, exc)
        sys.modules.pop(module_name, None)
    finally:
        _current_source = None


def bundled_profiles() -> list[ProviderProfile]:
    """Every bundled provider profile, one per name (the last registration wins, in discovery
    order), WITHOUT config and without touching the registry: each bundled plugin is executed into
    a private module whose registrations are collected. For descriptive catalogs, which must not
    depend on config or on discovery having run."""
    from agent.safe_worker_policy import safe_worker_enabled

    if safe_worker_enabled():  # a safe worker loads no plugin code, bundled included (as list_providers)
        return []
    collected: list[ProviderProfile] = []
    token = _COLLECT.set(collected)
    try:
        for child in sorted(_BUNDLED_PLUGINS_DIR.iterdir()) if _BUNDLED_PLUGINS_DIR.is_dir() else ():
            init = child / "__init__.py"
            if not child.is_dir() or child.name.startswith(("_", ".")) or not init.exists():
                continue
            name = f"_hermes_provider_catalog_{child.name.replace('-', '_')}"
            spec = importlib.util.spec_from_file_location(name, init, submodule_search_locations=[str(child)])
            if spec is None or spec.loader is None:
                continue
            module = importlib.util.module_from_spec(spec)
            sys.modules[name] = module  # relative imports inside the plugin
            try:
                spec.loader.exec_module(module)
            except Exception as exc:  # health: allow BLE001 -- one broken plugin never breaks the catalog
                logger.debug("provider catalog skipped %s: %s", child.name, exc)
    finally:
        _COLLECT.reset(token)
    return list({p.name: p for p in collected}.values())


def _discover_providers() -> None:
    """Populate the process-wide registry by importing every provider plugin.

    Order:
      1. Bundled plugins at ``<repo>/plugins/model-providers/<name>/``
      2. Legacy per-file modules at ``providers/<name>.py`` (back-compat)

    Each step imports its plugins, which call ``register_provider()`` at
    module-level. Later steps win on name collision.
    """
    from agent.safe_worker_policy import safe_worker_enabled

    if safe_worker_enabled():
        return
    global _discovered, _discovering
    if _discovered:
        return
    _discovered = True
    _discovering = True
    try:
        _run_discovery_steps()
    finally:
        _discovering = False
        # hermes_cli.auth may have been imported by a plugin during discovery and snapshotted a
        # partial profile list — hand it the complete one (no-op unless auth is already loaded).
        _sync_auth_registry()


def _run_discovery_steps() -> None:
    """The discovery passes, in precedence order (see :func:`_discover_providers`)."""
    # 1. Bundled plugins — shipped with hermes-agent.
    if _BUNDLED_PLUGINS_DIR.is_dir():
        for child in sorted(_BUNDLED_PLUGINS_DIR.iterdir()):
            if not child.is_dir() or child.name.startswith(("_", ".")):
                continue
            _import_plugin_dir(child)

    # 2. Legacy single-file profiles at providers/<name>.py, kept for back-compat.
    try:
        import pkgutil

        import providers as _pkg

        for _importer, modname, _ispkg in pkgutil.iter_modules(_pkg.__path__):
            if modname.startswith("_") or modname == "base":
                continue
            try:
                importlib.import_module(f"providers.{modname}")
            except ImportError as exc:
                logger.warning(
                    "Failed to import legacy provider module %s: %s", modname, exc
                )
    except Exception:
        pass
