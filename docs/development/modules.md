# Module names

[Documentation map](../README.md) · [Development](README.md)

The [architecture](../ARCHITECTURE.md#product-modules) defines ten product modules. This table maps them to current source files, packages, programs and release archives (#2184). A program can combine several modules. The source paths describe this checkout. The aliases appear only in documentation. The engine folders will move under `psyche/`, and `agents` becomes the behavior engine (Pieria), as [record 0033](../decisions/0033-psyche-system.md) decides. That move has not happened, so this page still shows the current places.

| Module | Alias | Responsibility | Source today | Packages | Binaries | Shipped in |
| --- | --- | --- | --- | --- | --- | --- |
| `core` | | Identity, access, source records, work state and verification | `core/` (domains `talk`, `goals`, `memory`, `world`, `permissions`, `channels`, `capture`; internal layers `platform`, `adapters`, `application`, `cli`). The server still keeps identity in `world` and DB-backed memory adapters in `memory`. See [record ownership](#record-ownership). | Cargo `lina-core` | `lina-core` | `lina-server` archive |
| `agents` | | General agent behaviour: the shared rules and the worker roles | `agents/prompts/base`, `agents/prompts/workers` (#2187) | None | None | Compiled into `lina-core` |
| `agent-runtime` | Icarus | Runs sessions, model calls and tools | `agent-runtime/` | `lina-agent-runtime`, `@lina-agent-runtime/*` and `lina-agent-runtime-<role>` for Rust | `lina-agent-runtime` | `lina-server` archive (Linux), `lina-agent-runtime` archive (macOS arm64) |
| `cognition-engine` | Moirai | Cognition | `cognition-engine/` (`lina-cognition`: `ontology`, `trust`, `recall`). DB-coupled memory adapters (`learn`, `notebook`, `refine`, SQL loaders in `trust`/`recall`), affection, friendships and tastes remain in `core/src/memory/`. Related proposals: [learning](../core/learn.md) and [ontology](../core/ontology.md) | Cargo `lina-cognition` | None | Compiled into `lina-core` |
| `world-engine` | Cradle | World simulation | No folder or package. The server’s `world` code (`core/src/world`) keeps identity access when simulation is off ([world](../core/world.md)) | None | None | None |
| `storage` | Mnemosyne | Storage and recovery | `storage/` (`lina-storage`: `src/store.rs`, `src/large_files.rs`, `src/http_client.rs`; `postgres/` schemas and migrations). Goal-coupled `forge/` and `artifacts.rs` and the `storage backup`/`storage check` CLI commands stay in `core` until decoupled | Cargo `lina-storage` | Commands of `lina-core` | `store/` of the `lina-server` archive |
| `apps` | | The owner's clients | `apps/client/` (shared API/model/data client), `apps/web/` (web app), `apps/glasses/` (Even Realities G2 client), `apps/native/` (native skeleton) | npm `lina-app`; Cargo `lina-native-app`, `lina-native-client` | `lina-proto`, `lina-proto-ios` | `app/` of the `lina-server` archive |
| `services` | | Nodes, the device helper and the messenger bridges, and the hosts they use | `services/node/` (`lina-node`), `services/telegram/` (`lina-telegram`), `services/helper/macos/` (LINA Helper), `services/browser/`. Deployment recipes live in `deploy/server/` and `deploy/slot/`; the development gateway lives in `tests/mock-gateway/` | Cargo `lina-node`, `lina-telegram`; npm `lina-browser-host`, Cargo `lina-mock-magpie` | `lina-node`, `lina-telegram`, `lina-helper`, `lina-mock-magpie` | `lina-node`, `lina-telegram`, `install.sh`, `install-node.sh` and `lina-server.service` of the `lina-server` archive |
| `contracts` | | The shared contracts | `contracts/openapi/*.yaml` (`talk`, `goals`, `world`, `memory`, `permissions`, `channels`, `capture`, `platform`, `platform-node`), `contracts/module-graph.json` (DAG checked by `scripts/ci/check_module_graph.py`), the runtime frames (`agent-runtime/lina/frames.ts`, `core/src/adapters/wire/frame.rs`), the generated app types (`apps/client/src/api/*.generated.ts`) | None | None | None |
| `toolbox` | Larnax | Workflows, work kits, skills and official scenarios | `toolbox/`, with the skills' helper tools under `toolbox/skills/*/scripts` | npm `@lina-skill/*` (private helper tools: `@lina-skill/statechart`, `@lina-skill/follow-playbook-tools`) | None | `skills/` of the `lina-server` archive |

## Record ownership

In the current server, [conversation code](../core/talk.md) records turns and [goal code](../core/goals.md) records work and evidence. [Permissions](../core/permissions.md) enforces grants. [Channel handling](../core/channels.md) keeps outside accounts, rooms and messages. Capture outside conversations has a separate source contract (#1965, #2039). These are implementation details of the core.

[Standing duties](../core/goals.md#standing-duties) keep their records in the core, in the `goals` schema (#2115). The scheduler supplies only their due times.

A shared event belongs to the world engine (Cradle). The cognition engine interprets an agent’s permitted observations and owns what they mean to it, including affection, friendship and tastes ([record 0034](../decisions/0034-psyche-proposes-core-commits.md)). The core checks access and provenance, commits each record and passes events on. Storage preserves the resulting data. Stopping simulation leaves identity and work available.

## Compatibility and history

- **The tool `lina-engine`.** Runs, settings (`worker.runners`), node reports and kit manifests store the tool identifier `lina-engine`. Its program is `lina-agent-runtime`. A node whose `PATH` has no `lina-agent-runtime` runs
  `lina-engine`, the program's name before the rename ([nodes.md](../core/nodes.md#worker-engine-protocol)).
- **State and variables from before the rename.** The runtime moves `state/lina-engine` to `state/lina-agent-runtime`,
  and reads `LINA_ENGINE_HOME` and `LINA_ENGINE_NATIVES_DIR` when the current names are unset. The core and nodes pass
  both names ([engine.md](../core/engine.md#engine-state)).
- **`lina-core`** names the server crate and binary only. The native apps' platform-free crate is `lina-native-client`.
- **Names of vendors, the add-on and history.** LINA's own Rust crates under `agent-runtime/crates` are named
  `lina-agent-runtime-<role>`. The vendored crates under `agent-runtime/crates/vendor` keep their upstream names, and the
  native add-on keeps its ABI names. The `~/.omp` data and cache roots and the `OMP_*` and `PI_*` variables stay
  ([agent-runtime/AGENTS.md](../../agent-runtime/AGENTS.md)). `CHANGELOG.md`, `docs/releases/`, applied migrations and
  `scripts/rename-engine.mjs` keep the names they recorded.
