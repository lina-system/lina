# Turn-path benchmark

`core/benches/turn_path.rs` times what a turn costs apart from the model. It runs `lina-core serve` on the real `lina-agent-runtime` against a throwaway test store and the mock gateway ([mock.md](mock.md)), so it reaches no live service and no paid model. Use it to measure a change before and after.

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

## Concurrent admission benchmark

`core/benches/concurrent_admission.rs` is an opt-in workload that leaves `turn_path` unchanged and measures queueing delay, runtime readiness, context handoff, first visible text, and completion when multiple separate conversations compete for the default `--engine-limit` of 4. It runs `lina-core serve` against a disposable test store, the real `lina-agent-runtime` wrapped by a transparent timing proxy, and `Magpie::concurrent` so competing model requests are served in parallel.

```sh
LINA_AGENT_RUNTIME="$PWD/agent-runtime/packages/coding-agent/dist/lina-agent-runtime" \
  cargo bench --locked -p lina-core --features engine --bench concurrent_admission -- --json concurrent.json
```

Pass `--compare concurrent.json` on a later run to print p50 and p95 deltas per class and stage.

| Option | Default | Meaning |
| --- | --- | --- |
| `--cold-waves N` | 1 | Cold waves; each cold scenario runs on its own fresh `LINA_HOME` with an unshared empty `engine/natives` directory. |
| `--warm-waves N` | 3 | Warm waves run after one untimed warmup wave on a reused `LINA_HOME`. |
| `--corpus N` | 5000 | Memory lines seeded for each agent before its wave runs. |
| `--engine-limit N` | 4 | Concurrent engine places passed to `lina-core serve`; currently only the default `4` (`DEFAULT_ENGINE_LIMIT`) is supported by the mixed and cancellation fixtures. |
| `--hold-ms N` | 50 | Controlled hold duration after a wave reaches target saturation before releasing its gates. |
| `--skip-invariants` | false | Skips the separate serialization, cancel, and failed-start invariant checks. |
| `--json PATH` | none | Writes the full report (versions, fixture config, per-class samples, request attribution, pool stats, invariants) as JSON. |
| `--compare PATH` | none | Prints p50 and p95 changes against an earlier JSON report. |

Each wave runs separate conversations with synchronized admission (`Barrier`) and controlled gate release on the mock gateway:

- `c1_plain`: 1 plain turn with no tool call (directly comparable to isolated baseline plain turns).
- `c1`, `c4`, `c8`: 1, 4, and 8 simultaneous tool-search turns (`search` returning 6 corpus hits for a unique `plotNNNN` word plus deterministic `usage`).
- `mixed_4r_1qr_1p`: 4 overdue routines occupying all places, 1 queued routine, and 1 arriving person; releases one occupied place, checks that the person takes it ahead of the queued routine, and then waits for the queued routine to finish after the burst ends.

Every report records exact version metadata (`git_sha`, `core_version`, `rustc_version`, `postgres_version`, `runtime_version`, `os_arch`), fixture sizes (`engine_limit`, `store_pool`, `corpus_lines_per_agent`, `natives_files_after_cold_start`), throughput, peak `running`/`waiting` places from `/api/lina/status/checks`, `pg_stat_activity` backend wait samples, request counts attributed by turn and purpose (separating refiners and `/embeddings`), cancellations, and errors.

Boundary notes (without modifying `core/src/talk/run.rs`, `core/src/adapters/wire/*`, or `storage/src/store.rs`):

- `core/src/talk/run.rs` acquires the engine place immediately before pre-spawn prompt assembly and process spawn, so `send_to_spawn` covers admission, `enqueue_to_place`, and pre-spawn setup; `spawn_to_hello`, `hello_to_open`, `open_to_say`, `say_to_first_model_req`, `send_to_first_text`, and `send_to_done` are reported separately.
- Within-process spans use monotonic `Instant`; cross-process spans (`send_to_spawn`, `say_to_first_model_req`) use `UNIX_EPOCH` nanoseconds on the same host.
- `pg_stat_activity` samples Postgres backend waits and active `lina_app` connections; client-side `deadpool-postgres` checkout wait duration is not instrumented without storage changes.

When `LINA_AGENT_RUNTIME` is not built locally, `core/tests/engine_local/admission.rs` verifies the deterministic priority, single-conversation serialization, cancellation/failed-start place return, queued routine completion, reply, 6-hit `search` result, and persisted `usage` invariants at the default limit of 4 against the stand-in engine.

## Hybrid recall and index cutover benchmark

`core/benches/hybrid_recall.rs` is an opt-in workload using only synthetic text and deterministic orthogonal mock vectors. It runs `lina-core serve` with a self-hosted timing stand-in engine (`--stand-in-engine`) and `Magpie::concurrent`, so it needs no built `lina-agent-runtime` and reaches no live service.

```sh
cargo bench --locked -p lina-core --bench hybrid_recall -- --json hybrid_recall.json
```

Pass `--compare hybrid_recall.json` on a later run to print p50 and p95 changes per dataset and mode.

| Option | Default | Meaning |
| --- | --- | --- |
| `--small-corpus N` | 200 | Synthetic filler lines/messages seeded for the fixed dataset alongside the canonical fixtures. |
| `--large-corpus N` | 5000 | Synthetic filler lines/messages seeded for the larger dataset. |
| `--rounds N` | 20 | Timed rounds per mode (`text_only`, `vec_1024`, `vec_2048`), each issuing a fresh query word and orthogonal axis. |
| `--warmup N` | 2 | Untimed warmup rounds run before timed rounds. |
| `--delay-ms N` | 40 | Synthetic `/embeddings` delay for a separate delayed phase; reported apart from local overhead. |
| `--json PATH` | none | Writes the full report (versions, PG probe, plans, rows, timings, parity, cutover, refusal, offline comparison, errors) as JSON. |
| `--compare PATH` | none | Prints p50 and p95 changes against an earlier JSON report. |

Each report covers:

- `text_only`, `vec_1024` (`memory.embeddings`), and `vec_2048` (`memory.embeddings_2048` / `halfvec`) on both dataset sizes, including Korean variants (particle, compound, NFD, short term, spaced control), overlap, term-only, vector-only, empty search, forgotten messages and forgotten-source lines, private/tool exclusions vs shared rows, `COLLATE "C"` tie groups, source `page`/`spans` metadata, recall at 6, and `memory.reads` receipts.
- Held `/embeddings` response across a `lina-core reembed` cutover from 1,024-d to 2,048-d, counting attempts and checking that no request mixes models or dimensions, plus refused-embedding text-only fallback and `vector_leg` notice.
- Per-mode client-observed `gateway_wait` (from `public.model_calls.duration_ms` for `purpose = 'search'`, covering HTTP transport, queueing, response serialization, JSON parse, and normalization) alongside `mock_embed_handler`, `store_wait`, `EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)` plan summary and actual rows, `result_packing`, `whole_search`, and `next_request` (`stand_in_followup_ms`, excluding Bun/JS runtime work) p50/p95, `public.model_calls` counts by purpose, and all errors (including any failed canonical search).
- An offline-only correction comparison (`offline_comparison_only: true`) with a correction buried past the lexical top-50 window, reporting `lost_corrections`, `false_certainty`, and `unnecessary_abstentions` separately without altering production search or access checks.
- Speed-claim gating: `valid_for_speed_claim` is `false` (and `speed_claim_status` is `WITHHELD`) whenever any error occurred or coverage is reduced (such as PostgreSQL 15 not run locally).

`core/tests/engine_local/hybrid_recall.rs` runs the deterministic parity, Korean, tie-group, source-ref, receipt, cutover, refused-embedding, and offline-comparison checks on every CI store lane (PostgreSQL 15 in Linux Docker and PostgreSQL 18 on macOS).
