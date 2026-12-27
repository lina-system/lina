# Talk

Conversations with an agent: owner input, the turn queue, running a turn on the engine, history and notices. Read the [core guide](../../AGENTS.md) first, then the [talk page](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md). The frames between core and engine are on the [engine page](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md).

The module root is `core/src/talk.rs`. It holds the turn state changes and most shared SQL.

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Parse, limit and mask what the owner sends | `input.rs`, `references.rs` |
| Run a turn on the engine | `run.rs`, `calls.rs` |
| Queue and dispatch of turns | `core/src/adapters/serve/talk.rs` |
| Message sent while a turn runs | `steer.rs` |
| Edit of a queued message | `queued_edit.rs` |
| Stored session lines, pre-send checks and subagent limits | [Psyche source snapshot](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300) |
| Messages that got no reply | `awaiting.rs`, `attempts.rs` |
| History and its search | `history.rs`, `history/search.rs` |
| Compaction and old tool results | `compact.rs`, `cold.rs` |
| Stream events for clients | `frames.rs`, `contracts/openapi/talk.yaml` |
| Tools `calculate`, `clarify`, `kind`, `notice` | `tools/` |
| Which agent answers in a group | `routing.rs`, `routing/panel.rs` |
| Check of figures in an answer | `figures.rs` |

## CONVENTIONS

- **Goals and memory enter by one module each:** goals through `goals.rs` in this folder, memory through `records.rs`. `scripts/ci/check_domain_boundaries.py` fails on any other path. Code in `core/src/adapters/` and `core/src/application/` finds shared `talk` SQL in `queries.rs`.
- **The person's own words come from `said.rs`.** The stored text also holds attached files, fetched pages and the question of a card.
- **An `Input` is built only in `input.rs`,** so every client's message gets the same limits and masking before it is stored or sent to a model.
- **Lock order for queued edits** is in the header of `queued_edit.rs`: the edit, turns by `seq`, messages, then `events::LOCK`. Forget locks come before all of them. `core/tests/talk_queued_edits.rs` tests this against deadlocks.
- **Tool calls run beside the turn's loop** in `calls.rs`. A call can hold a lock, a row or a store connection that the loop needs, so never make the loop wait for one call alone.
- **A known model limit is not a failed try.** Use the `at_known_limit!` macro when you count failed turns.
- **A new notice kind with fixed words** gets an entry in `speech.rs`. Other kinds are written in the agent's voice.

## ANTI-PATTERNS

- **A turn loop, MCP client or hook runner in the core.** Turns run on the engine. `scripts/ci/check_core_loop_stays_deleted.sh` fails if the old modules return.
- **Sending or storing part of a reply that waits for a pre-send check.** That includes history, notices and session lines.
- **Adding a `Step` in `frames.rs` alone.** A unit test in `core/src/adapters/tools.rs` compares the list with `ToolStep` in `contracts/openapi/talk.yaml`.
- **Giving a subagent a tool that writes or asks the person.** The tool list is read-only on purpose. `core/tests/talk/subagent_rules.rs` covers the refusals.
- **Keeping the text of a provider's error.** It can repeat what the request held, so `failure.rs` keeps only the status, the size and the core's own reason. `core/tests/talk/failure.rs` covers it.
- **Changing the first line of a message (`FIRST_LINE`) alone.** The stored function `memory.bond_without_quotes` strips that line, so it needs a migration too.

## COMMANDS

Once [core tests can run again](../../../docs/development/not-running-yet.md), run from the repository root. The files in `core/tests/talk/` are one target, `engine_talk`, and need the [engine binary](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#build):

```sh
# The channel tests start the Telegram bridge.
cargo build --locked --bin lina-telegram
LINA_AGENT_RUNTIME=<absolute path to lina-agent-runtime> \
  cargo test --locked --package lina-core --features engine --test engine_talk <test name>
```

`core/build.rs` finds new files in that folder, so they need no `mod` line. These targets need no engine build: `talk_queued_edits`, `talk_routing`.
