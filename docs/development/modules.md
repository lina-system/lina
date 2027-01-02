# Module names

[Documentation map](../README.md) · [Development](README.md)

LINA has ten product modules. Local paths belong to LINA. Links to [Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/README.md) show where shared code moved. Package and archive names describe the LINA distribution before the split (#2184). Aliases appear only in documentation and follow [Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names).

Psyche has one kernel, two engines and twelve modules:

| Group | Modules |
| --- | --- |
| `PIERIA · KERNEL` | Core Slot, Icarus, Daedalus |
| `MOIRAI · AGENT ENGINES` | Clotho, Lachesis, Atropos |
| `GAIA · FOUNDATION ENGINES` | Mnemosyne, Themis, Rhea, Theia, Phoebe, Tethys |

`core` fills the Core Slot. Much of `services` is replaced by Phoebe (nodes), Tethys (messengers) and Theia (browser and screen) once they are connected ([LINA 0001](../decisions/0001-lina-is-a-product-on-psyche.md)). `psyche-system` has each module under its own name, such as `atropos` and `rhea`. The packages behind it are named after their role, such as `psys-cognition` and `psys-model`.

| Module | Alias | Responsibility | Source today | Packages | Binaries | Shipped in |
| --- | --- | --- | --- | --- | --- | --- |
| `core` | | Identity, access, source records, work state and verification | `core/` (domains `talk`, `goals`, `permissions`, `channels`, `capture`; internal layers `platform`, `adapters`, `application`, `cli`). See [record ownership](#record-ownership). | Cargo `lina-core` | `lina-core` | `lina-server` archive |
| `agents` | Lachesis | Shared rules and worker roles | LINA keeps its product definition in `agents/product/`, its base texts in `agents/prompts/base/` and the worker prompts in `agents/prompts/workers/` ([guide](../../agents/README.md)). Psyche supplies the rules every product shares (#2187) | None | None | Compiled into `lina-core` |
| `agent-runtime` | Icarus | Runs sessions, model calls and tools | [Psyche runtime](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/agent-runtime) | `lina-agent-runtime`, `@lina-agent-runtime/*` and `lina-agent-runtime-<role>` for Rust | `lina-agent-runtime` | `lina-server` archive (Linux), `lina-agent-runtime` archive (macOS arm64) |
| `cognition-engine` | Atropos | Cognition | Psyche holds [ontology, trust and recall](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/cognition-engine) and [database-backed memory](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/memory). See [learning](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/learn.md) and [ontology](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md) | Cargo `lina-cognition` | None | Compiled into `lina-core` |
| `world-engine` | Clotho | World simulation | Psyche holds [world records](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/world). The [simulation engine](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md) has no separate package yet | None | None | None |
| `storage` | Mnemosyne | Storage and recovery | Psyche holds [storage and migrations](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/storage) and [storage commands](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/cli). LINA keeps `core/src/forge/` and `core/src/artifacts.rs` | Cargo `lina-storage` | Commands of `lina-core` | `store/` of the `lina-server` archive |
| `apps` | | The owner's clients | `apps/client/` (shared API/model/data client), `apps/web/` (web app), `apps/glasses/` (Even Realities G2 client), `apps/native/` (native skeleton), [`apps/lina-telegram/`](../../apps/lina-telegram/README.md) (Telegram bridge of the new core) | npm `lina-app`; Cargo `lina-native-app`, `lina-native-client`, `lina-telegram` | `lina-proto`, `lina-proto-ios`, `lina-telegram` | `app/` and `lina-telegram` of the `lina-server` archive |
| `services` | | Nodes, the device helper and the hosts they use | `services/node/` (`lina-node`), `services/helper/macos/` (LINA Helper), `services/browser/`. Deployment recipes live in `deploy/server/` and `deploy/slot/`; Psyche hosts the [development gateway](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/tests/mock-gateway) | Cargo `lina-node`; npm `lina-browser-host`, Cargo `lina-mock-magpie` | `lina-node`, `lina-helper`, `lina-mock-magpie` | `lina-node`, `install.sh`, `install-node.sh` and `lina-server.service` of the `lina-server` archive |
| `contracts` | | The shared contracts | `contracts/openapi/*.yaml` (`talk`, `goals`, `world`, `memory`, `permissions`, `channels`, `capture`, `platform`, `platform-node`), `contracts/module-graph.json` (DAG checked by `scripts/ci/check_module_graph.py`), [runtime frames in Psyche](../../contracts/README.md#ownership-and-boundaries), the generated app types (`apps/client/src/api/*.generated.ts`) | None | None | None |
| `toolbox` | Themis | Workflows, work kits, skills and official scenarios | [Psyche library](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/toolbox) | npm `@lina-skill/*` (private helper tools: `@lina-skill/statechart`, `@lina-skill/follow-playbook-tools`) | None | `skills/` of the `lina-server` archive |

## Record ownership

In the current server, [conversation code](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) records turns and [goal code](../core/goals.md) records work and evidence. [Permissions](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) enforces grants. [Channel handling](../core/channels.md) keeps outside accounts, rooms and messages. Capture outside conversations has a separate source contract (#1965, #2039). These are implementation details of the core.

[Standing duties](../core/goals.md#standing-duties) keep their records in the core, in the `goals` schema (#2115). The scheduler supplies only their due times.

A shared event belongs to the world engine (Clotho). The cognition engine (Atropos) keeps what an agent was allowed to observe, facts, what other people like and the history of a relationship. The behavior engine (Lachesis) owns the agent’s own tastes, mood and closeness ([Psyche 0012](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md)). The core checks access and provenance, commits each record and passes events on. Storage preserves the resulting data. Stopping simulation leaves identity and work available.

## Compatibility and history

- **The tool `lina-engine`.** Runs, settings (`worker.runners`), node reports and kit manifests store the tool identifier `lina-engine`. Its program is `lina-agent-runtime`. A node whose `PATH` has no `lina-agent-runtime` runs
  `lina-engine`, the program's name before the rename ([nodes.md](../core/nodes.md#worker-engine-protocol)).
- **State and variables from before the rename.** The runtime moves `state/lina-engine` to `state/lina-agent-runtime`,
  and reads `LINA_ENGINE_HOME` and `LINA_ENGINE_NATIVES_DIR` when the current names are unset. The core and nodes pass
  both names ([engine.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#engine-state)).
- **`lina-core`** names the server crate and binary only. The native apps' platform-free crate is `lina-native-client`.
- **Names of vendors, the add-on and history.** LINA's own Rust crates in [Psyche’s runtime crates](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/agent-runtime/crates) are named
  `lina-agent-runtime-<role>`. The vendored crates under `vendor/` keep their upstream names, and the
  native add-on keeps its ABI names. The `~/.omp` data and cache roots and the `OMP_*` and `PI_*` variables stay
  ([Psyche runtime guide](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/agent-runtime/AGENTS.md)). `CHANGELOG.md`, `docs/releases/`, applied migrations and
  `scripts/rename-engine.mjs` keep the names they recorded.
