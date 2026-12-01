"""Features that left core, and what core still owes their users.

Each row of :data:`LEFT_CORE` is a feature (gateway platform, toolset, bundled plugin, model provider)
LINA no longer ships, with a read-only predicate "does this home use it". LINA loads no third-party
plugin, so nothing installs it back; the rows stay because core still guards what the feature touched:
its credentials stay stripped from child processes, its platform keeps its channel ownership, its
provider names never fall through to a generic client, and an unknown name says the feature is gone
(the ``*_hint`` functions). Boot-path work that runs before any agent exists keeps its notices in the
home for the next turn someone sees (:func:`claim_kept_notices`).
"""

from __future__ import annotations

import logging
import os
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Optional

logger = logging.getLogger(__name__)

# ``terminal.*`` keys a left-core plugin still reads -> the ``.env`` copy core's ``hermes config set`` also
# wrote. Not in DEFAULT_CONFIG (a seeded default would hide the plugin's env fallback), so ``config
# set/get`` recognise them here, and ``config unset`` removes that copy too: the plugin falls back to it,
# and the old value would return instead of the default.
LEFT_CORE_TERMINAL_KEYS = {"terminal.singularity_image": "TERMINAL_SINGULARITY_IMAGE"}


def _read_config(home: Path) -> dict:
    from hermes_cli.config_backend import read_config_doc
    try:
        data = read_config_doc(home / "config.yaml")
    except Exception:  # missing/unreadable/invalid YAML: nothing we can see is in use
        return {}
    return data if isinstance(data, dict) else {}


def platform_configured_on(home: Path, name: str) -> bool:
    """Platform *name* is on in *home*'s config files as the gateway loader reads them: legacy
    ``gateway.json`` base layer, then config.yaml's ``gateway.platforms`` / ``platforms`` /
    ``gateway.<name>`` blocks merged in the loader's order (managed overlay and ``${VAR}`` applied),
    so the last explicit ``enabled`` wins. A stored token with no ``enabled`` anywhere counts too.
    Env credentials are the caller's to check. Read-only; works before the platform's plugin loads."""
    from gateway import config_loader
    from gateway.config import PlatformConfig
    gw_data = config_loader.load_legacy_gateway_json(home)
    gw_data = gw_data if isinstance(gw_data, dict) else {}
    try:
        yaml_cfg = config_loader.read_yaml_layers(home)
    except Exception:  # malformed config.yaml: the gateway falls back to gateway.json alone too
        yaml_cfg = {}
    yaml_cfg = yaml_cfg if isinstance(yaml_cfg, dict) else {}
    block = config_loader.merge_platform_sections(
        yaml_cfg, yaml_cfg.get("gateway"), gw_data, also=frozenset({name})).get(name)
    if not isinstance(block, dict):
        return False
    platform = PlatformConfig.from_dict(block)
    return platform.enabled or ("enabled" not in block and bool(str(platform.token or "").strip()))


def _toolset_listed(config: dict, names: frozenset[str], *, own_platform: str = "") -> bool:
    """A toolset in *names* is selected in ``platform_toolsets`` or the top-level ``toolsets`` list.

    *own_platform*'s row is skipped: it scopes that platform's own sessions, which only exist once the
    platform is on (:func:`platform_configured_on`). The installers copy cli-config.yaml.example into
    config.yaml, and it carried ``homeassistant: [hermes-homeassistant]`` until Home Assistant left core,
    so that row alone is not use."""
    rows = config.get("platform_toolsets")
    selections = [sel for platform, sel in rows.items() if platform != own_platform] if isinstance(rows, dict) else []
    selections.append(config.get("toolsets"))
    return any(isinstance(sel, list) and any(str(item) in names for item in sel) for sel in selections)


def homeassistant_in_use(home: Path, *, process_env: bool = False) -> bool:
    """What made core run Home Assistant for *home*: ``HASS_TOKEN`` in its ``.env`` (it enabled both
    the gateway platform and the tools), the platform on in its gateway config
    (:func:`platform_configured_on`), or the ``homeassistant`` / ``hermes-homeassistant`` toolset selected for
    another platform or in the top-level ``toolsets`` list. *process_env* (the active home at startup only)
    also counts a ``HASS_TOKEN`` the process received from its environment (systemd unit, Docker, shell export)."""
    from agent.secret_scope import load_env_file
    if (load_env_file(home / ".env").get("HASS_TOKEN") or "").strip():
        return True
    if process_env:
        try:
            from agent.secret_scope import get_secret
            if (get_secret("HASS_TOKEN", "") or "").strip():
                return True
        except Exception:
            pass
    if platform_configured_on(home, "homeassistant"):
        return True
    return _toolset_listed(
        _read_config(home), frozenset({"homeassistant", "hermes-homeassistant"}), own_platform="homeassistant")


def _auth_store(home: Path) -> dict:
    """*home*'s ``auth.json``; ``{}`` when missing, unreadable or invalid (no login we can see)."""
    import json
    try:
        store = json.loads((home / "auth.json").read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        return {}
    return store if isinstance(store, dict) else {}


def spotify_in_use(home: Path, *, process_env: bool = False) -> bool:
    """What made core's Spotify tools usable for *home*: a login stored in its ``auth.json``
    (``providers.spotify``, written by ``hermes auth spotify``) or the ``spotify`` toolset selected
    for a platform. The tools were opt-in and login-gated, so a client id alone is not use."""
    providers = _auth_store(home).get("providers")
    state = providers.get("spotify") if isinstance(providers, dict) else None
    if isinstance(state, dict) and (state.get("access_token") or state.get("refresh_token")):
        return True
    return _toolset_listed(_read_config(home), frozenset({"spotify"}))


def _plugin_lists(home: Path, plugin: str) -> tuple[bool, bool]:
    """Whether *plugin*'s key or name is in *home*'s ``plugins.enabled`` / ``plugins.disabled``, read with the
    managed overlay applied like the loader's config, so an administrator's pinned list counts."""
    from gateway import config_loader
    feature = next(f for f in LEFT_CORE if f.plugin == plugin)
    try:
        plugins = config_loader.read_yaml_layers(home).get("plugins")
    except Exception:  # malformed config.yaml: the loader enables nothing from it either
        logger.debug("left-core: unreadable config for %s", home, exc_info=True)
        return False, False
    plugins = plugins if isinstance(plugins, dict) else {}

    def listed(key: str) -> bool:
        names = plugins.get(key)
        return isinstance(names, list) and any(str(n) in (feature.plugin_key, feature.plugin) for n in names)
    return listed("enabled"), listed("disabled")


def _bundled_plugin_selected(home: Path, plugin: str) -> bool:
    """*plugin*'s bundled copy was on for *home*: in ``plugins.enabled`` and not in ``plugins.disabled``
    (which wins, as in the loader)."""
    enabled, disabled = _plugin_lists(home, plugin)
    return enabled and not disabled


def langfuse_in_use(home: Path, *, process_env: bool = False) -> bool:
    """What made core trace to Langfuse for *home*: the bundled ``observability/langfuse`` selected
    (:func:`_bundled_plugin_selected`). The plugin was opt-in, so keys in ``.env`` alone are not use."""
    return _bundled_plugin_selected(home, "langfuse")


def singularity_in_use(home: Path, *, process_env: bool = False) -> bool:
    """What made core run its Singularity backend for *home*: ``terminal.backend`` (or the legacy
    ``terminal.env_type``) set to ``singularity`` in its config (managed overlay applied, as the bridge
    reads it), else ``TERMINAL_ENV=singularity`` from its dotenv layers as ``load_hermes_dotenv`` resolves
    them (the home's ``.env``, then the administrator-managed ``.env`` with override, ``${VAR}``
    references expanded: :func:`~hermes_cli.env_loader.resolve_home_dotenv`). config.yaml wins over
    both, as in the bridge. *process_env* (startup) also counts a ``TERMINAL_ENV`` the process received
    from its environment (systemd unit, Docker, shell export), for the launch home only: ``TERMINAL_*``
    is process-global (``get_secret`` never scopes it), so for any other served home it is the launch
    profile's backend, not this one's."""
    from gateway import config_loader
    try:
        terminal = config_loader.read_yaml_layers(home).get("terminal")
    except Exception:  # malformed config.yaml: the bridge reads nothing from it either
        logger.debug("left-core: unreadable config for %s", home, exc_info=True)
        terminal = None
    terminal = terminal if isinstance(terminal, dict) else {}
    configured = str(terminal.get("backend") or terminal.get("env_type") or "").strip()
    if not configured:
        from hermes_cli.env_loader import resolve_home_dotenv
        configured = resolve_home_dotenv(home).get("TERMINAL_ENV", "").strip()
    if not configured and process_env:
        from hermes_constants import get_routing_process_hermes_home, hermes_home_key
        if hermes_home_key(home) == hermes_home_key(get_routing_process_hermes_home()):
            configured = os.environ.get("TERMINAL_ENV", "").strip()
    return configured.lower() == "singularity"


def agent_imports_in_use(home: Path, *, process_env: bool = False) -> bool:
    """*home* registered a ``hermes import-agent`` source for ``--sync`` (its ``import-sync.json``,
    which scheduled syncs read). A one-shot import leaves no other trace."""
    return (home / "import-sync.json").is_file()



def _home_env(home: Path, name: str, *, process_env: bool) -> str:
    """*name* as *home*'s dotenv layers resolve it (:func:`~hermes_cli.env_loader.resolve_home_dotenv`),
    else, with *process_env* and for the launch home only, the process environment."""
    from hermes_cli.env_loader import resolve_home_dotenv
    value = resolve_home_dotenv(home).get(name, "").strip()
    if not value and process_env:
        from hermes_constants import get_routing_process_hermes_home, hermes_home_key
        if hermes_home_key(home) == hermes_home_key(get_routing_process_hermes_home()):
            value = os.environ.get(name, "").strip()
    return value


def camofox_in_use(home: Path, *, process_env: bool = False) -> bool:
    """What made core run its Camofox backend for *home*, read the way core selected it
    (``tools/browser_camofox.is_camofox_mode``): a CDP endpoint (``browser.cdp_url`` or
    ``BROWSER_CDP_URL``) won over Camofox; a stored selection (``browser.cloud_provider``, or
    ``use_gateway`` = the managed row) decided alone, Camofox only when it names ``camofox``; with
    none stored, ``CAMOFOX_URL`` in its dotenv layers (the process env too for the launch home with
    *process_env*). ``browser.camofox`` settings never selected it: a leftover block without an
    address ran browser_exec. Config is the raw config.yaml, as core read it; read-only."""
    from utils import is_truthy_value
    browser = _read_config(home).get("browser")
    browser = browser if isinstance(browser, dict) else {}
    if str(browser.get("cdp_url") or "").strip() or _home_env(home, "BROWSER_CDP_URL", process_env=process_env):
        return False
    if is_truthy_value(browser.get("use_gateway")):
        return False
    provider = browser.get("cloud_provider")
    selected = str(provider).strip().lower() if provider is not None else ""
    if selected:
        return selected == "camofox"
    return bool(_home_env(home, "CAMOFOX_URL", process_env=process_env))


def _route_slots(home: Path) -> list[dict]:
    """Every inference route *home* configures, read with core's own loaders: config.yaml with the managed
    overlay (``read_yaml_layers``): ``model``, the fallback chain (``get_fallback_chain``: legacy
    ``fallback_model`` merged), each ``auxiliary.<task>``, ``delegation`` and its fallback chain, every
    delegation backend route (:func:`_delegation_backend_routes`) and its chain, every MoA preset's reference
    models and aggregator (``normalize_moa_config``), the cron-wide ``cron.model_provider``, each cron job's pin
    and the user's own ``providers:`` / ``custom_providers:`` endpoints (``get_compatible_custom_providers``)."""
    from cron.scheduler_preflight import cron_default_provider
    from gateway import config_loader
    from hermes_cli.config_providers import get_compatible_custom_providers
    from hermes_cli.fallback_config import get_fallback_chain
    from hermes_cli.moa_config import normalize_moa_config
    try:
        cfg = config_loader.read_yaml_layers(home)
    except Exception:  # malformed config.yaml: the agent reads nothing from it either
        logger.debug("left-core: unreadable config for %s", home, exc_info=True)
        cfg = {}
    cfg = cfg if isinstance(cfg, dict) else {}

    def block(value) -> dict:
        return value if isinstance(value, dict) else {}

    def with_chain(slot: dict) -> list[dict]:
        return [slot, *get_fallback_chain({"fallback_providers": slot.get("fallback_providers")})]
    delegation = block(cfg.get("delegation"))
    slots = [block(cfg.get("model")), *get_fallback_chain(cfg), *map(block, block(cfg.get("auxiliary")).values()),
             *with_chain(delegation), {"provider": cron_default_provider(cfg)}]
    for preset in normalize_moa_config(cfg.get("moa"))["presets"].values():
        slots += [*map(block, preset.get("reference_models") or []), block(preset.get("aggregator"))]
    for route in _delegation_backend_routes(delegation):
        slots += with_chain(route)
    slots += [{"base_url": entry.get("base_url")} for entry in get_compatible_custom_providers(cfg)]
    import json
    try:
        jobs = json.loads((home / "cron" / "jobs.json").read_text(encoding="utf-8-sig")).get("jobs")
    except (OSError, ValueError, AttributeError):  # no (readable) job store: no pins
        jobs = None
    return slots + ([block(job) for job in jobs] if isinstance(jobs, list) else [])


def _provider_choices(home: Path) -> set[str]:
    """Every provider *home* routes inference through (:func:`_route_slots`), plus the ``auth.json``
    ``active_provider`` the resolver's auto rung follows."""
    chosen = {str(slot.get("provider") or "").strip().lower() for slot in _route_slots(home)}
    chosen.add(str(_auth_store(home).get("active_provider") or "").strip().lower())
    return chosen - {""}


def routes_at_hosts(home: Path, hosts: tuple[str, ...]) -> bool:
    """A route *home* configures (:func:`_route_slots`) has its ``base_url`` at one of *hosts* (the host or
    a subdomain), whatever provider name it goes by (``custom``, a named endpoint)."""
    urls = {str(slot.get("base_url") or "").strip() for slot in _route_slots(home)} - {""} if hosts else set()
    return any(_at_host(url, host) for url in urls for host in hosts)


def _at_host(url: str, host: str) -> bool:
    """*url* is at *host* or a subdomain. A URL ``urlparse`` rejects (an unclosed IPv6 bracket) is at no host:
    that route fails on its own, and one bad slot must not abort the other checks."""
    from utils import base_url_host_matches
    try:
        return base_url_host_matches(url, host)
    except ValueError:
        return False


def _delegation_backend_routes(delegation: dict) -> list[dict]:
    """The routes of every ``delegation.backends.<name>`` block: each entry of its ``options`` list (the
    ``model_map`` backend's titled provider/model routes, the shape ``web_routers/delegation.py`` writes).
    While a backend is active, these are the only routes delegated children take. The backends are
    plugins, so no core loader reads them; any backend using the ``options`` shape counts."""
    backends = delegation.get("backends")
    blocks = [b for b in backends.values() if isinstance(b, dict)] if isinstance(backends, dict) else []
    return [o for b in blocks if isinstance(b.get("options"), list) for o in b["options"] if isinstance(o, dict)]


def providers_selected(home: Path, names: tuple[str, ...], *, process_env: bool = False) -> set[str]:
    """The provider *names* (ids or aliases) *home* routes inference through (:func:`_provider_choices`),
    or names in its ``HERMES_INFERENCE_PROVIDER`` (dotenv layers; the process env too for the launch home
    with *process_env*). A credential alone is not a choice: core never routed to a provider for a key, and
    a name that is the user's own custom endpoint (``custom_providers: [{name: github, ...}]``) is not one."""
    chosen = _provider_choices(home) | {_home_env(home, "HERMES_INFERENCE_PROVIDER", process_env=process_env).lower()}
    chosen &= {name.lower() for name in names}
    return {name for name in chosen if not _names_custom_endpoint(home, name)} if chosen else chosen


def _names_custom_endpoint(home: Path, name: str) -> bool:
    """*name* resolves to one of *home*'s own ``providers:`` / ``custom_providers:`` endpoints (the
    resolver's named-custom rung: ``named_custom_provider_config_path``), not to the provider it aliases."""
    from gateway import config_loader
    from hermes_cli.runtime_provider_custom import named_custom_provider_config_path
    try:
        return named_custom_provider_config_path(name, config_loader.read_yaml_layers(home)) is not None
    except Exception:  # malformed config.yaml: the resolver finds no custom entry in it either
        logger.debug("left-core: unreadable config for %s", home, exc_info=True)
        return False


# GitHub Copilot: the API provider and the Copilot CLI over ACP, ids and every alias their profiles declared.
_COPILOT_API = ("copilot", "github-copilot", "github-models", "github-model", "github")
_COPILOT_ACP = ("copilot-acp", "github-copilot-acp", "copilot-acp-agent")


def copilot_in_use(home: Path, *, process_env: bool = False) -> bool:
    """Core routed inference through GitHub Copilot for *home*: ``copilot`` or ``copilot-acp`` (any alias)
    is a provider it chose (:func:`providers_selected`). A GH_TOKEN in ``.env`` alone is not use."""
    return bool(providers_selected(home, _COPILOT_API + _COPILOT_ACP, process_env=process_env))


@dataclass(frozen=True)
class LeftCoreFeature:
    plugin: str                               # name of the plugin the feature moved to
    label: str                                # user-facing feature name
    in_use: Callable[..., bool]               # (home, *, process_env=False) -> bool, read-only
    # Credentials core stripped from every child process while it shipped the feature. Core keeps
    # stripping them (tools/environments/local_env_policy.py): no loaded manifest declares them, and
    # they would otherwise reach every child.
    secret_env: tuple[str, ...] = ()
    # Non-secret settings core kept out of children by default (provider blocklist, Tier 2).
    private_env: tuple[str, ...] = ()
    # Gateway platform the feature shipped.
    platform: str = ""
    # Channel ownership core declared for that platform, kept so a channel-less profile clone still
    # strips the source's identity (hermes_cli/profile_channels.py): the env whose presence enabled the
    # adapter, and the env prefixes it shared with the feature's tools (stripped only when the source
    # runs the adapter).
    enable_env: tuple[str, ...] = ()
    channel_env_prefixes: tuple[str, ...] = ()
    # Top-level command that replaced core's ``hermes auth <cli>`` login (``hermes <cli> login|status|
    # logout``); :func:`moved_command_hint` answers the old and new spellings.
    cli: str = ""
    # Top-level command the feature registered (``hermes import-agent``), or in place of core's nested
    # ``old_command`` (``hermes mcp serve`` -> ``hermes mcp-serve``); answered by :func:`moved_command_hint`.
    command: str = ""
    old_command: str = ""
    # Other top-level commands core shipped for the same feature (``hermes claw``); hinted like *command*.
    old_cli: tuple[str, ...] = ()
    # Key of the bundled plugin core shipped (``observability/langfuse``), read by its in-use predicate.
    plugin_key: str = ""
    # ``terminal.backend`` value the feature registered: unknown-backend errors say it is gone.
    terminal_backend: str = ""
    # Provider ids and aliases the feature's model-provider profiles registered. A name nothing resolves
    # to gets :func:`provider_install_hint` appended to its "unknown provider" error, and those names
    # never resolve through another rung (the models.dev catalog) while no profile serves them.
    providers: tuple[str, ...] = ()
    # Env names the feature's providers read that core kept profile-managed: scrubbed when inherited but
    # absent from the profile's .env (env_loader._PROFILE_MANAGED_ENV_KEYS) and routed to .env by `hermes
    # config set` (config._EXTRA_ENV_KEYS). Read statically: env_loader runs before provider discovery.
    profile_env: tuple[str, ...] = ()
    # The subset of those names that choose an executable or its argv: the generic env writers refuse them
    # on every home (:func:`launch_env_names`), as core did.
    launch_env: tuple[str, ...] = ()
    # Hosts the feature's providers served (a host covers its subdomains). Core attached their wire quirks
    # by host for any provider name, so a home with a route at one (a ``custom`` endpoint included) uses
    # the feature (:func:`feature_in_use`), and a request rejected there says so (:func:`host_install_hint`).
    hosts: tuple[str, ...] = ()


LEFT_CORE: tuple[LeftCoreFeature, ...] = (
    LeftCoreFeature(
        plugin="homeassistant", label="Home Assistant", in_use=homeassistant_in_use,
        secret_env=("HASS_TOKEN",), private_env=("HASS_URL",), platform="homeassistant",
        enable_env=("HASS_TOKEN",), channel_env_prefixes=("HASS_",),
    ),
    LeftCoreFeature(
        plugin="spotify", label="Spotify", in_use=spotify_in_use,
        cli="spotify",
    ),
    LeftCoreFeature(
        plugin="langfuse", label="Langfuse", in_use=langfuse_in_use,
        secret_env=("HERMES_LANGFUSE_SECRET_KEY",),
        private_env=("HERMES_LANGFUSE_PUBLIC_KEY", "HERMES_LANGFUSE_BASE_URL"),
        plugin_key="observability/langfuse",
    ),
    LeftCoreFeature(
        # MCP clients that launch `hermes mcp serve` are configured outside Hermes, so no home shows the
        # feature in use; the old spelling only says where it went.
        plugin="mcp-serve", label="Hermes as an MCP server", in_use=lambda home, **_: False,
        command="mcp-serve", old_command="hermes mcp serve",
    ),
    LeftCoreFeature(
        # CAMOFOX_URL is an address, not a credential: core kept it out of children only through its
        # `category: tool` OPTIONAL_ENV_VARS entry (the Tier 2 provider blocklist), as HASS_URL. The
        # bearer token is a credential.
        plugin="camofox", label="Camofox browser backend", in_use=camofox_in_use,
        secret_env=("CAMOFOX_API_KEY",), private_env=("CAMOFOX_URL",),
    ),
    LeftCoreFeature(
        plugin="singularity", label="Singularity/Apptainer terminal backend", in_use=singularity_in_use,
        terminal_backend="singularity",
    ),
    LeftCoreFeature(
        plugin="agent-importers", label="`hermes import-agent`", in_use=agent_imports_in_use,
        command="import-agent", old_cli=("claw",),
    ),
    LeftCoreFeature(
        # Core kept COPILOT_GITHUB_TOKEN and the two base-URL overrides out of children as provider env
        # (Tier 2: credentialed CLIs still get them); GH_TOKEN/GITHUB_TOKEN stay on core's static lists.
        plugin="github-copilot", label="GitHub Copilot", in_use=copilot_in_use,
        private_env=("COPILOT_GITHUB_TOKEN", "COPILOT_API_BASE_URL", "COPILOT_ACP_BASE_URL"),
        providers=_COPILOT_API + _COPILOT_ACP, hosts=("githubcopilot.com", "models.github.ai"),
        profile_env=("HERMES_COPILOT_ACP_COMMAND", "HERMES_COPILOT_ACP_ARGS", "COPILOT_CLI_PATH",
                     "COPILOT_ACP_BASE_URL"),
        launch_env=("HERMES_COPILOT_ACP_COMMAND", "HERMES_COPILOT_ACP_ARGS", "COPILOT_CLI_PATH"),
    ),
)


def _removed_sentence(feature: LeftCoreFeature) -> str:
    return f"{feature.label} is no longer part of LINA."


def platform_install_hint(platform: str) -> str:
    """For an unknown platform name that left core: the sentence saying it is gone, else ``""``.
    Appended to "unknown platform" errors (``send_message``)."""
    feature = next((f for f in LEFT_CORE if f.platform and f.platform == platform), None)
    return f". {_removed_sentence(feature)}" if feature else ""


def terminal_backend_install_hint(backend: str) -> str:
    """For a ``terminal.backend`` value that left core: the sentence saying it is gone, else ``""``.
    Appended to "unknown terminal backend" errors."""
    feature = next((f for f in LEFT_CORE if f.terminal_backend and f.terminal_backend == backend), None)
    return f". {_removed_sentence(feature)}" if feature else ""


def _provider_feature(name: str) -> Optional[LeftCoreFeature]:
    key = str(name or "").strip().lower()
    return next((f for f in LEFT_CORE if key and key in f.providers), None)


def provider_install_hint(name: str) -> str:
    """For a provider name nothing resolves to that left core: the sentence saying it is gone, else ``""``.
    Appended to every "unknown provider" error (runtime resolution, ``/model``, ``hermes model``, ``hermes
    auth add``)."""
    feature = _provider_feature(name)
    return _removed_sentence(feature) if feature else ""


def provider_left_core(name: str) -> bool:
    """*name* is a provider a left-core plugin supplies and no registered profile serves it now: no other
    resolution rung (the models.dev catalog) may stand in for it (it would send the user's token to the
    vendor's endpoint through a generic client)."""
    if _provider_feature(name) is None:
        return False
    from providers import get_provider_profile
    return get_provider_profile(str(name).strip().lower()) is None


def feature_in_use(feature: LeftCoreFeature, home: Path, *, process_env: bool = False) -> bool:
    """*home* uses *feature*: its :attr:`~LeftCoreFeature.in_use` predicate, or a configured route at one of
    its :attr:`~LeftCoreFeature.hosts` (:func:`routes_at_hosts`)."""
    return feature.in_use(home, process_env=process_env) or bool(feature.hosts and routes_at_hosts(home, feature.hosts))


def host_install_hint(base_url: str) -> str:
    """For a request rejected by an endpoint at a host a left-core feature served while none of its providers
    is registered (core attached the host's wire quirks itself): the sentence saying it is gone, else ``""``.
    Printed with non-retryable request errors."""
    feature = next((f for f in LEFT_CORE if any(_at_host(str(base_url or ""), h) for h in f.hosts)), None)
    if feature is None or not all(provider_left_core(name) for name in feature.providers):
        return ""
    return provider_install_hint(feature.providers[0])


def profile_env_names() -> frozenset[str]:
    """Every row's :attr:`LeftCoreFeature.profile_env` (static: no discovery)."""
    return frozenset(name for feature in LEFT_CORE for name in feature.profile_env)


def launch_env_names() -> frozenset[str]:
    """Every row's :attr:`LeftCoreFeature.launch_env` (static): the generic env writers refuse them."""
    return frozenset(name for feature in LEFT_CORE for name in feature.launch_env)


def moved_command_hint(prog: str, value: str, action: str = "") -> str:
    """For a command a left-core feature registered: ``hermes auth [<action>] <cli>`` (core's old login
    spelling), core's old nested spelling (``hermes mcp serve``), or the feature's own ``hermes <cli>`` /
    ``hermes <command>`` / ``hermes <old_cli>``: the sentence saying it is gone, else ``""``."""
    feature = next((f for f in LEFT_CORE if f.old_command and f.old_command == f"{prog} {value}"), None)
    if feature is None and prog == "hermes auth":
        feature = next((f for f in LEFT_CORE if f.cli and f.cli == value), None)
    elif feature is None and prog == "hermes":
        feature = next((f for f in LEFT_CORE if value and value in (f.cli, f.command, *f.old_cli)), None)
    return _removed_sentence(feature) if feature else ""


def moved_plugin_hint(name: str) -> str:
    """For a plugin name nothing resolves to: the bundled key of a plugin that left core
    (``observability/langfuse``) or its plugin name, the sentence saying it is gone, else ``""``.
    Appended to "No plugin named ..." errors."""
    feature = next((f for f in LEFT_CORE if f.plugin_key and name in (f.plugin_key, f.plugin)), None)
    return _removed_sentence(feature) if feature else ""


def defer_startup_notice(message: str) -> None:
    """Hand *message* to the active home's next turn someone sees (:func:`claim_kept_notices`), once.
    For boot-path work that runs before any agent exists."""
    from hermes_constants import get_hermes_home
    logger.warning(message)
    _queue_notice(Path(get_hermes_home()), message)


def _notice_file(home: Path) -> Path:
    return home / "cache" / "left-core-notices.jsonl"


@contextmanager
def _notices_locked(home: Path):
    """The cross-process lock every append and claim of *home*'s kept notices holds: an append never lands
    in a file a claimant already read, and a claimant never reads a half-written line."""
    import threading
    from hermes_cli.auth import _file_lock
    path = _notice_file(home)
    # A fresh holder: the helper's per-thread reentrancy must never skip one home's lock inside another's.
    with _file_lock(path.with_name(f"{path.name}.lock"), threading.local(), 5.0,
                    f"Timed out waiting for the left-core notice lock ({path})"):
        yield path


def _queue_notice(home: Path, message: str) -> None:
    """Keep *message* for *home*'s next watched turn in ANY process (:func:`_claim_notices`): the process that
    produced it (a boot step, a config migration) often runs no agent for that home itself.
    A line already kept is not kept again: a step that runs on every start may report the same line."""
    import json
    line = json.dumps(message)
    try:
        with _notices_locked(home) as path:
            if path.exists() and line in path.read_text(encoding="utf-8-sig").splitlines():
                return
            with open(path, "a", encoding="utf-8") as fh:
                fh.write(line + "\n")
    except OSError as exc:  # unwritable home or lock timeout: the outcome is still logged
        logger.debug("left-core notice not kept for %s: %s", home, exc)


def _claim_notices(home: Path) -> list[str]:
    """Take every notice kept for *home*, exactly once across processes: read and removed under the notice
    lock, so of several agents starting at once only one gets (and delivers) them. A crash before the
    removal leaves them for the next claimant rather than losing them."""
    import json
    if not _notice_file(home).exists():  # the common case: no lock taken
        return []
    try:
        with _notices_locked(home) as path:
            lines = path.read_text(encoding="utf-8-sig").splitlines()
            path.unlink()
    except OSError:  # another claimant took them first, or the lock timed out (they stay kept)
        return []
    messages = []
    for line in dict.fromkeys(lines):
        try:
            messages.append(str(json.loads(line)))
        except ValueError:  # a line from outside Hermes: skip it only
            continue
    return messages


def claim_kept_notices() -> list[str]:
    """Every notice kept for the active home in any process, for a turn someone sees (exactly once)."""
    from hermes_constants import get_hermes_home
    return _claim_notices(Path(get_hermes_home()))
