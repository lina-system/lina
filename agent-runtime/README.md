# LINA agent runtime (`lina-agent-runtime`)

> Architecture: [Agent runtime (Icarus)](../docs/ARCHITECTURE.md#agent-runtime-icarus)

`agent-runtime/` builds `lina-agent-runtime`, the headless agent runtime. `lina-core` starts one process per conversation turn or goal wake. `lina-node` starts one per worker run (#111). A node can also run an external coding tool with its own protocol. [Session lifetimes](../docs/core/engine.md#who-runs-a-session) describe the current launchers. The agent runtime isolates inputs and cancellation. The core and runtime exchange UTF-8 JSON lines over `stdin` and `stdout`. See the [protocol](../docs/core/engine.md) and #163 for worker bundles.

The `lina-agent-runtime` workspace uses the `@lina-agent-runtime` package scope. On first start, the engine moves its previous state directory to `state/lina-agent-runtime` under `LINA_AGENT_RUNTIME_HOME`. [Upgrade and rollback](../docs/core/engine.md#engine-state) cover existing installations.

## How `lina-core` runs it

`lina-agent-runtime` exposes two commands in [`lina/bin.ts`](lina/bin.ts):

- `lina-agent-runtime --version`: prints the engine version and exits.
- `lina-agent-runtime lina`: starts the headless JSON-line protocol session. It requires `LINA_AGENT_RUNTIME_HOME` (set by `lina-core` to `$LINA_HOME/engine`) and receives models, tools, MCP servers, and session history from `lina-core` over `stdin`.

The engine has no interactive CLI, no provider sign-in path, and stores no provider token. It sends no outbound network request before the first model call.

## Workspace layout

`agent-runtime/` has a Bun workspace ([`package.json`](package.json)) and a Cargo workspace ([`Cargo.toml`](Cargo.toml)):

| Path | Role |
| --- | --- |
| [`lina/`](lina/) | LINA entrypoint (`bin.ts`), binary builder (`build.ts`), compliance checks, and integration tests |
| [`packages/coding-agent/`](packages/coding-agent/) | Core agent session runtime and built-in tools |
| [`packages/agent/`](packages/agent/) | Agent loop, tool dispatch, and context compaction |
| [`packages/ai/`](packages/ai/) | Streaming model client and provider wire adapters |
| [`packages/catalog/`](packages/catalog/) | Model catalog, descriptors, and KDL compatibility rules |
| [`packages/wire/`](packages/wire/) | Types the engine packages share (rich text, tool intent, shell traces); not the core protocol, whose frames are in [`lina/frames.ts`](lina/frames.ts) |
| [`packages/natives/`](packages/natives/) | TypeScript N-API bindings for the Rust native add-on |
| [`packages/omptype/`](packages/omptype/) | Runtime schema validation |
| [`packages/utils/`](packages/utils/) | Shared logging, stream, and filesystem utilities |
| [`crates/natives/`](crates/natives/) | Rust N-API add-on (`cdylib`) embedded into `lina-agent-runtime` |
| [`crates/shell/`](crates/shell/), [`crates/builtins/`](crates/builtins/) | Embedded Rust shell and built-in commands |
| [`crates/`](crates/) | Supporting Rust libraries (`ast`, `diff`, `edit`, `iso`, `vcs`, `vfs`, `web`, `xfs`, and `vendor`) |

## Build and test

Requires Bun `>= 1.4.4`, `rustup` (toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml)), and `cmake`. From `agent-runtime/`:

```sh
bun install
bun lina/build.ts            # development build -> packages/coding-agent/dist/lina-agent-runtime
bun lina/build.ts --release  # release build
```

Checks and tests:

```sh
bun run check:ts             # Bun version check, oxlint, oxfmt, prompts, and TypeScript types
bun test lina/test           # LINA protocol, session-line, startup, and no-login tests
bun run test:rs              # Rust workspace tests
```

Development conventions live in [AGENTS.md](AGENTS.md). Protocol frames, environment isolation, and CI contract jobs are in [docs/core/engine.md](../docs/core/engine.md).

## Attribution and licence

Forked from [oh-my-pi](https://github.com/can1357/oh-my-pi) at commit `e8c09171198f8efaff4aefd54c8ce892a529b742` (`19.4.6`), MIT-licensed ([LICENSE](LICENSE)); LINA's changes are under the Sustainable Use License 1.0 (see [docs/licenses.md](../docs/licenses.md) for licence and third-party notices).
