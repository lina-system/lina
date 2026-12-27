# Adapters

The edges of the core: `serve` answers HTTP, `tools` holds the tools the core runs for an agent, and `push.rs` keeps web push subscriptions. Rules for all of `core/` are in [core/AGENTS.md](../../AGENTS.md).

## Where to look

| Task | Path |
| --- | --- |
| Add or change a route | The file of its subject in `serve/`, merged in `serve.rs` |
| Change the token check or background tasks | `serve.rs` |
| Change who may write (owner device, CORS) | `serve/gate.rs` |
| Change the conversation routes | `core/src/talk/routes.rs` |
| Change message queues, automations or the goal driver loop | `serve/talk.rs` |
| Change the node protocol | `serve/node.rs` and `serve/node/` |
| Add or change an agent's tool | One file in `tools/`, registered in `tools.rs` |
| Engine frames, process limits, MCP servers and tool result budgets | [Engine protocol](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) and the [Psyche source snapshot](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/core/src/adapters) |

## Conventions

### Routes

- A route file in `serve/` exposes `routes()`, and `serve.rs` merges it under the one token layer. Node routes, pairing, signed file paths, preview pages and the OAuth pages sit outside that layer on purpose.
- A handler that only the owner may call takes `Device` from `serve/gate.rs` as an argument. The extractor refuses everyone else.
- Errors are a `Refusal` with a fixed code. Pass store errors through `Refusal::store`, which logs the detail and sends the client a general message.
- Start long-running tasks with `panics::spawn` and a fixed name, so the next start can say which task ended the core.

### Tools

- `Tools::host` decides which tools a conversation gets and which a goal session gets. Add the module to the right `reg!` list.
- A tool counts as mutating unless `read_only` or `mutating_by` says otherwise. Recovery after a crash relies on this.
- `ToolPackage::load_mode` in the engine protocol lists tools that must be loaded from the start. The rest are found by search.
- The unit tests in `tools.rs` list every tool with its step. A new step also goes into `ToolStep` in `contracts/openapi/talk.yaml`.

### Wire

- Keep frame and session logic pure, without I/O or a clock. The engine pump owns processes and pipes.

## Anti-patterns

| Do not | Why |
| --- | --- |
| Merge an ordinary app route outside the token layer | It would answer without a token. |
| Query another domain's tables here | `scripts/ci/check_domain_boundaries.py` counts it. The entries for this folder in `.github/domain-boundary-allowlist.txt` are known debt. |
| Change a frame on one side only | Run the frame drift check in the matching [Psyche](https://github.com/thisisjun786/psyche) revision to compare the Rust and TypeScript types. |
| Put the message text in a web push | The push service must not see it. The device reads it over its own session (`push.rs`). |
| Make a network call inside a transaction | If the transaction holds `events::LOCK`, every other event writer waits. `tools/goal_set.rs` shows the right order. |

## Commands

Once [core tests can run again](../../../docs/development/not-running-yet.md), run from the repository root:

```sh
cargo test --locked --package lina-core --lib adapters::
```
