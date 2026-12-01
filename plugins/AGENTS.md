# plugins/ — plugin kinds, compat contract, in-tree policy

Applies on top of the root `AGENTS.md`. Only the plugins in this tree load: user and project
plugin folders and pip entry points are not loaded. Startup logs one line when a user plugin folder
(`$HERMES_HOME/plugins/`) exists.

## Plugins never touch core (Teknium, May 2026)

Plugins live in their own directory and work within the ABCs / hooks / `ctx` surface we provide.
A plugin MUST NOT modify `run_agent.py`, `cli.py`, `gateway/run.py`, `hermes_cli/main.py`, etc.
If it needs a capability the framework lacks, widen the **generic** plugin surface (new hook, new
ctx method) and have the plugin use it — never hardcode plugin-specific logic into core (PR #5295
removed 95 lines of hardcoded honcho argparse from `main.py`). Plugin setup goes through
`hermes memory setup` → `provider.post_setup(hermes_home, config)`, never a parallel top-level
command. A hook with no concrete consumer is speculative infrastructure and is rejected (root).

## What may live in this tree (policy)

- **No new in-tree memory providers (May 2026).** `plugins/memory/` is closed (only `honcho/` and
  `lina/` live here). honcho is LINA's bundled copy (`plugins/memory/honcho/`, `honcho` PM extra),
  driven only through the memory provider path. lina-memory is LINA's own memory layer
  (`plugins/memory/lina/`, #2, #20), which receives every finished turn and drives Honcho as an
  adapter. Host-side code a provider relies on (the `honcho_host_block` config storage kind, profile
  clone / rename / update-sync hooks) resolves the provider's modules through
  `plugins.memory.import_provider_module`, never a `plugins.memory.<name>` import. A new backend is
  bundled under `plugins/memory/` by a LINA change, implementing the `MemoryProvider` ABC and
  integrated via `hermes memory setup` / `post_setup()`.
- **Features that left core** (Home Assistant platform + toolset, Spotify toolset, Singularity
  terminal backend, GitHub Copilot provider, ...) keep a row in
  `hermes_cli/left_core_migration.py::LEFT_CORE`: a read-only "this home uses it" predicate plus what
  core still guards. Nothing installs the feature back. The row keeps its credentials stripped from
  child processes (`secret_env`, `profile_env`, `launch_env`), its platform's channel ownership, its
  provider names and hosts from falling through to a generic client (`providers`, `hosts`), and an
  unknown name answers with one sentence that the feature is gone (the `*_install_hint` functions).
  Core special cases are `PlatformEntry` seams a plugin sets (`trusted_inbound`, `display_tier`,
  `shared_env_prefixes`), never a name check.
- **No new third-party-product plugins (June 2026).** Observability/metrics backends, vendor SaaS
  connectors, analytics dashboards, paid-service tie-ins ship outside LINA (an MCP server or a
  skill). Reason: every absorbed product is our maintenance burden against a fast-moving core for a
  backend we don't own. `kanban/`, `disk-cleanup/` are precedent, not an invitation. Closing such a
  PR is a coupling decision, not a quality judgment.

## Plugin kinds and their discovery systems

| Kind | Where | Discovery | Notes |
|---|---|---|---|
| General | `plugins/<name>/` | `PluginManager` (`hermes_cli/plugins.py`); a standalone plugin loads only when listed in `plugins.enabled` | `register(ctx)` registers hooks (`pre_tool_call`, `post_tool_call`, `pre_llm_call`, `post_llm_call`, `on_session_start`, `on_session_end`), tools (`ctx.register_tool`), CLI subcommands (`ctx.register_cli_command` — argparse tree wired into `hermes` at startup, no `main.py` change), language packs (`provides_locales` in the manifest auto-registers `locales/<lang>[.tui|.desktop].yaml` via `ctx.register_locale_dir`; manifest-only packs need no `__init__.py`) |
| Memory provider | `plugins/memory/<name>/` | `plugins/memory/__init__.py`: bundled only | Activated by name via `memory.provider`. Enumerates without importing. Implements `MemoryProvider` ABC (`agent/memory_provider.py`), orchestrated by `agent/memory_manager.py`: `sync_turn`, `prefetch`, `shutdown`, optional `post_setup`. `cli.py` with `register_cli(subparser)` is wired by `discover_plugin_cli_commands()` — only for the ACTIVE provider and the providers it names under `drives:` in its `plugin.yaml`, so `hermes --help` stays clean |
| Model provider | `plugins/model-providers/<name>/` | `providers/__init__.py._discover_providers()`, **lazy**, on first `get_provider_profile()`/`list_providers()`: bundled `plugins/model-providers/` → legacy `providers/<name>.py` | `__init__.py` calls `providers.register_provider(ProviderProfile(...))` at load; **last-writer-wins**. `PluginManager` records `kind: model-provider` manifests but does NOT import them (would double-instantiate); manifests without `kind:` are auto-coerced by source heuristic (`register_provider` + `ProviderProfile`) |
| Context engine / delegation / image-gen / others | `plugins/context_engine/`, `plugins/delegation/`, ... | ABC + orchestrator + per-plugin directory | Plug into `agent/context_engine.py`, `agent/delegation_provider.py` (`plugins/delegation/default` IS today's delegation routing), `agent/image_gen_provider.py` (no in-tree providers). `plugins/context_engine/lcm-x` is a vendored subtree (`docs/lcm-x.md`): change it only as a ledgered LINA change |
| Platform adapters | `plugins/platforms/<name>/adapter.py` | gateway | Token-lock and scoped-secret rules in `gateway/AGENTS.md` (in-tree: `bluebubbles`, `discord`, `photon`, `slack`, `telegram`) |

**Discovery timing pitfall:** `discover_plugins()` runs only as a side effect of importing
`model_tools.py`. Code that reads plugin state without importing `model_tools.py` first must call
`discover_plugins()` explicitly (idempotent). Hooks are invoked from `model_tools.py` (pre/post
tool) and `run_agent.py` (lifecycle). A non-forced `discover_plugins()` short-circuits on `_discovered`;
`discover_plugins(force=True)` rescans, and `PluginManager.on_plugin_loaded` fires from inside that
sweep for the newly loaded plugins. Never emit that event from an RPC. Auxiliary LLM calls (titling, compression, MoA, vision, ...)
fire `pre_auxiliary_call`/`post_auxiliary_call` from `agent/auxiliary_hooks.py` (payload = the
`*_api_request` shape + `aux_task`); they never fire the turn-scoped `pre/post_api_request` (#79733). When a plugin changes a default, add a migration guard keyed
on an "existing config" signal (`_explicitly_configured`) so existing users keep the old default.

**Lifecycle hooks fire under the owning profile's scope, and the caller binds it.**
`on_session_start`/`on_session_end`/`sync_turn`/`shutdown` are invoked from the turn (bound) AND
from eviction, shutdown, `tui_gateway` teardown and cron completion (bound by the caller via
`_run_release_in_profile_scope`, `_session_profile_runtime_scope`, `_profile_cron_scope`). One
process serves several profiles, so a provider never caches `hermes_home` from `initialize()` as
"the" home — key state by the home it is handed per call (`hermes_home_key()`) — and never reads
`os.environ` for credentials (`agent.secret_scope.get_secret`; a `check_fn` too). Background
work starts via `agent.memory_provider.spawn_context_thread`, never a bare `threading.Thread`,
or the worker runs with no scope and fails closed (or writes into the launch profile's tenant).
Platform plugins never mutate `os.environ`: YAML goes to `PlatformConfig.extra` through
`_shared.apply_yaml_bridge`, gates through `platform_gate_env` (`gateway/AGENTS.md`).

## In-tree plugin compatibility contract

Only in-tree plugins load, so the contract binds the plugins in this tree and the core code they
call. Compatibility is a **behavior contract**, not a monolithic `PLUGIN_API_VERSION`, a
manifest-wide native `api:` match, or version literals on unrelated payloads. Surfaces in-tree
plugins use stay additive:

- Hook payload data is added as **keyword fields**; callbacks are signature-inspected so old narrow
  signatures receive only the fields they declare and `**kwargs` callbacks get the full payload.
- Never remove or rename a `PluginContext` method an in-tree plugin calls; a method none calls goes
  in the change that removes its last caller. New parameters are optional with defaults and
  keyword-only where possible.
- Unknown native manifest fields are ignored.
- New provider methods get default implementations; optional callback kwargs are
  signature-inspected, not forwarded unconditionally.
- A local schema version exists only for a capability with a wire or persisted contract, and old
  state/config/session replay is preserved or migrated.
- Compat tests load **frozen plugins through the real discovery path** and assert outcomes — never
  exact registry/catalog counts, source-reading tests, or "a global version literal changed".

## Internal import paths are not API

PR #102117 moved internals into `<stem>_<topic>` siblings. The temporary compat layer that kept the
old import paths alive for external plugins was removed after its 2026-09-14 window; an old path now
raises `ImportError`. Plugins build on
`ctx` and the documented ABCs. Never add re-export shims for an internal move. `hermes_cli/plugin_compat.py`
survives only as three inert stubs that already-running pre-removal updaters import.

## Tests

`tests/plugins/`. Load through real discovery with a temp `HERMES_HOME` (a test plugin goes under a
temp bundled root, `HERMES_BUNDLED_PLUGINS`: user folders do not load); assert behaviour (tool
registered, hook fired with expected kwargs), not counts. Opt-in telemetry rule applies to plugins
too: no attribution tag ships by default.
