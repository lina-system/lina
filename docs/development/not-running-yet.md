# What does not run yet

LINA is keeping its conversations, goals, app API and device services for a new core built on
[Psyche](https://github.com/thisisjun786/psyche). Until then, this checkout cannot build a working
server. A green app check says nothing about a conversation with a real server.

This list follows the dependencies in `5075d9bb5`, before the split. When a check runs again,
restore it in CI and remove its entry here in the same pull request.

## Jobs that need the new core

| What | Why | When it comes back |
| --- | --- | --- |
| Root Cargo workspace on Linux and macOS, including format, Clippy, dependency checks and tests | The root `Cargo.toml` lists four members that moved to Psyche. Cargo needs their manifests even when selecting one package. | When Cargo can load the workspace and resolve its dependencies. `apps/native/` has its own workspace. |
| `lina-core` | `core/Cargo.toml` takes `lina-cognition`, `lina-storage` and `psyche-masking` from local paths. `core/build.rs` reads `toolbox/workflows/`, `toolbox/scenarios/` and `storage/postgres/migrations/`. `core/src/lib.rs` still declares `memory`, `store` and `world`. | When the new core connects LINA's code to Psyche and supplies the build inputs. |
| `lina-node` and `lina-telegram` | Both depend on `lina-core`, which re-exports the HTTP client and large-file support from `lina-storage`. The node also depends directly on `contracts/masking/`. | When both services build against the new core and the node can use Psyche's masking rules. |
| Core tests, including engine contracts, goals and conversations | `core/Cargo.toml` takes `lina-mock-magpie` from `tests/mock-gateway/` for tests. The `engine` targets also launch `lina-agent-runtime`. | When the test server can start with the gateway and runtime from Psyche. |
| Core talk in a browser, including the smoke test | `apps/web/tests/core-talk.spec.ts` uses a real server. `scripts/mock-core.sh` needs the core, runtime, mock gateway and PostgreSQL setup from `storage/`. | When the script can serve a conversation from a fresh database. |
| Server release, install and upgrade checks | The release packages the core, node, Telegram bridge and runtime together. | When all four binaries are available for each release target and the package can initialize and upgrade a store. |

Runtime builds and tests, migration checks and library script tests belong with `agent-runtime/`,
`storage/` and `toolbox/` in Psyche.

The browser host's `npm run test:gate` also needs `LINA_NODE` pointing to a `lina-node` built
with `test-tools`. The separate browser task suite in `tests/browser/` does not exercise that gate.
