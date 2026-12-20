# Turn-path benchmark

`crates/lina-core/benches/turn_path.rs` times what a turn costs apart from the model. It runs `lina-core serve` on the real `lina-agent-runtime` against a throwaway test store and the mock gateway ([mock.md](mock.md)), so it reaches no live service and no paid model. Use it to measure a change before and after.

## Run it

Build `lina-agent-runtime` under `agent-runtime/` first, and name it by its absolute path in `LINA_AGENT_RUNTIME`. The store is a temporary cluster of the machine's own Postgres when `pg_config` finds one with `pgvector`, otherwise a container of the store's image, as in the core's tests. The cluster and every folder the run makes are removed when it ends. The engine's native add-on stays unpacked in the target directory's `tmp/engine-natives`, which the core's tests share, so the first run after a build unpacks it during warmup.

```sh
LINA_AGENT_RUNTIME="$PWD/agent-runtime/packages/coding-agent/dist/lina-agent-runtime" \
  cargo bench --locked -p lina-core --features engine --bench turn_path -- --json before.json
```

After the change, run it again with `--compare before.json` to print each metric's p50 and p95 beside the earlier report. `cargo bench` builds the core with the release profile.

| Option | Default | Meaning |
| --- | --- | --- |
| `--turns N` | 30 | Timed rounds. Each round runs one turn of each of the three scenarios below. |
| `--warmup N` | 3 | Rounds run first and not timed. They start the core's engines and fill its caches. |
| `--cold N` | 5 | Engine starts on an empty engine home. |
| `--warm N` | 20 | Engine starts on one engine home that an engine has already used. |
| `--corpus N` | 5000 | Lines put in the seeded agent's memory before the core starts. It must hold 10 lines for each round. |
| `--json PATH` | none | Writes the report, with every sample, as JSON. |
| `--compare PATH` | none | Prints the change from an earlier JSON report. |

The run exits with status 1 when any error is counted. A run with errors has no valid timings.

## What each metric times

Every metric reports `n` (timed samples), `work` (operations those samples completed, in the unit shown), `errors`, and min, p50, p95, max and mean in milliseconds. Percentiles use the nearest rank, so each one is a measured sample.

| Metric | Start | End | Work counted |
| --- | --- | --- | --- |
| `turn_full` | The client sends the message. | The `done` frame arrives. The turn makes one `search` call and then replies. | Model requests (2 per turn) |
| `ttft` | The client sends the message. | The first `assistant.delta` frame arrives, in a turn with no tool call. | Turns |
| `tool_overhead` | The gateway receives the request it answers with a `search` call. | The gateway receives the next request, which carries the result. The agent's memory is empty. | Tool results checked |
| `memory_search` | Same as `tool_overhead`. | Same as `tool_overhead`, on the agent whose memory holds the corpus. | Hits returned |
| `engine_start_cold` | `lina-agent-runtime lina` is spawned as the core spawns the engine of a turn, on an empty engine home. | Its `hello` frame arrives. | Engines that said hello and then ended cleanly |
| `engine_start_warm` | Same as `engine_start_cold`, on a home that an engine has already used. | Same as `engine_start_cold`. | Same as `engine_start_cold` |

The mock gateway answers each request immediately and adds no model time. A difference in `turn_full` and `ttft` is therefore a difference in the core, the engine, or the store. `tool_overhead` and `memory_search` hold the mock writing its short reply and no model time. Their difference is what a search of the corpus that returns 6 hits adds to the round, end to end: the search, keeping its result, and the larger result in the next request.

A search leaves out the memory records it already returned in the same conversation, and returns at most 6 of them. So each round searches a word of its own (`plot0000`, `plot0001`, and so on). The corpus holds 10 lines with each round's word, and the other lines only fill the memory that the search runs over.

Each sample is checked before it counts:

- The turn ends with `done` and no `error` frame.
- The turn makes exactly the scripted number of model requests.
- A tool turn shows `tool.started` and `tool.completed`.
- A search of the corpus returns 6 hits that each hold the round's word, and a search of the empty memory returns none.

A sample that fails a check is not timed. It counts as an error, and the run prints the reason.

## Limits

- The mock gateway has no embedding model, so `search` runs its full-text leg only. A search's request for an embedding is still sent and refused, as on an install whose embedding model is off.
- The core's refiners still run beside the turns, as on an install. The mock tells each of them there is nothing to keep, outside the turn's script. The person refiner reads a conversation once it holds about 1500 characters of the person's messages, near round 25 with the defaults, so a turn of that round can wait a moment for the mock.
- Turns of one scenario share one conversation, so a later turn carries a longer history. The history grows the same way in every run.
- An engine home is cold for the engine's own state, not for the operating system's file cache. The report gives the number of files in the cold home's `natives` folder after a cold start. That number shows whether a cold start included unpacking the native add-on.
- One run gives one sample set. To decide whether a change made a difference, run each side at least 5 times, alternating the two sides, and compare the medians with their range. A gap smaller than the spread between runs of the same commit is no difference.
