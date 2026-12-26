# Rust vs. Hosted Execution Comparison (Issue #2186)

This report compares LINA's current hosted execution loop (`lina-agent-runtime` over wire protocol v1) against host-driven Rust execution candidates under identical synthetic failure, isolation, resource, and reversible-migration tests. All inputs are synthetic (`"Write release note #42"`, scripted provider, counting external tool). The product name (`lina-agent-runtime`) and execution contract stay unchanged regardless of which implementation backs the runtime.

Reproduce every measured row below with:

```sh
cargo test --locked -p lina-core --test runtime_comparison -- --test-threads=1 --nocapture
```

Harness source: [`core/tests/runtime_comparison.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/tests/runtime_comparison.rs).

## 1. Pinned Candidates and License Constraints

| Implementation | Pinned commit / version | License & notice constraints | Key reference inspected |
| --- | --- | --- | --- |
| **LINA hosted control** (`agent-runtime/`) | Fork of `can1357/oh-my-pi` at `e8c09171198f8efaff4aefd54c8ce892a529b742` (`19.4.6`), current LINA tree (`d7aedadd5`) | Upstream MIT (copyright Mario Zechner, Can Bölük, Stencil Labs); LINA changes under Sustainable Use License 1.0 (`docs/licenses.md`) | `core/src/adapters/wire/{frame,session,pump}.rs`, `agent-runtime/lina/{entry,host,host-tools}.ts` |
| **Rig** (`0xPlaygrounds/rig`) | `23ceeb4d6368b5269715150a2ac63fdce639a097` (`0.48.0-rc.2`) | MIT (`LICENSE`, copyright Playgrounds Analytics Inc.); no copyleft or patent retaliation clause; retain copyright notice | `crates/rig-agent/src/agent/engine.rs#L83` (`drive_agent`) |
| **Goose / `oi-kit`** (`block/goose`, workspace repo URL `aaif-goose/goose`) | `d7dcf763dfddd8e2fe123320fcee593c555406e6` (workspace `1.64.0`, `oi-kit-agent` `0.1.0-alpha.17`) | Apache-2.0 (`LICENSE`, authors AAIF); carry Apache-2.0 notice and document modifications if shipped | `documentation/docs/oi-kit/concepts/state-machine.md#L16-L113`, `crates/oi-kit-agent/src/machine.rs` |
| **ZeroClaw** (`zeroclaw-labs/zeroclaw`) | `1882fa2b94aadfc2562ed0e412ee3a6bc6a8dc61` (`0.9.1`) | Dual MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`, `NOTICE`, `TRADEMARK.md`, `CLA.md`); choose MIT or Apache-2.0 and keep attribution; respect trademark policy | `crates/zeroclaw-kernel/src/agent/turn/mod.rs#L885-L925` (`ToolLoop<'a>`) |
| **Codex Rust** (`openai/codex`) | `07dbaa63b2fbff7a0e8540b8ac07541613435d9f` (`codex-rs` workspace `0.0.0`) | Apache-2.0 (`LICENSE`); root `NOTICE` attributes Ratatui (MIT); retain both notices if shipping derived components | `codex-rs/Cargo.toml`, `codex-rs/core/Cargo.toml`, `codex-rs/core/src/session/` |

None of the upstream repositories were copied into this tree; the harness implements a clean-room step-driven candidate (`StepDrivenMachine`) and a negative-control embedded baseline (`HistoryOnlyEmbedded`) directly in Rust.

## 2. Classification: Provider/Adapter Libraries vs. Execution Loops

A replacement decision must separate reusable provider/protocol crates from the control loop and isolation boundary:

| Project | Provider / API / protocol libraries (adapters) | Execution loop / runtime | OS isolation / harness layer |
| --- | --- | --- | --- |
| **LINA hosted control** | `@lina-agent-runtime/ai`, `core/src/adapters/wire/frame.rs`, `agent-runtime/lina/frames.ts` | `agent-runtime/lina/host.ts` + `core/src/adapters/wire/session.rs` (pure state machine, no I/O) | `core/src/adapters/wire/pump.rs` (`env_clear()`, process groups, `kill_trees`, Linux Landlock), `session-guard.ts` |
| **Rig** | `rig-core`, `rig-reqwest`, `rig-bedrock`, `rig-gemini-grpc`, `rig-vertexai`, `rig-rmcp`, vector store crates | `rig-agent` (`drive_agent` over sans-IO `run.advance(settlement)` + hook/stream driver) | `rig-harness` (separate Bevy ECS coding-agent harness) and `rig-harness-protocol` |
| **Goose / `oi-kit`** | `oi-kit-provider-types`, `oi-kit-providers`, `oi-kit-context-management`, `rmcp` | `oi-kit-agent` (`StateMachine`, `Step::{Operation, Inference}`, `SessionLoader`, `EffectHandler`, `CancellationToken`) | `goose`, `goose-cli`, `goose-acp-*`, `oi-kit-agent::subprocess` |
| **ZeroClaw** | `zeroclaw-providers`, `zeroclaw-api`, `zeroclaw-tool-call-parser`, `zeroclaw-rpc-proto` | `zeroclaw-kernel` (`ToolLoop<'a>` mutating `&mut Vec<ChatMessage>` with hooks, steering, SOP reassembly, `rusqlite`, `reqwest`) | `zeroclaw-security` (optional `sandbox-landlock`), `zeroclaw-spawn`, `zeroclaw-runtime` |
| **Codex Rust** | `codex-api`, `codex-client`, `codex-model-provider-info`, `codex-models-manager`, `codex-mcp` | `codex-core` (large monorepo crate coupling session, tools, hooks, compaction, memory, MCP, and approvals) | `codex-exec-server`, `codex-linux-sandbox`, `codex-bwrap`, `codex-mxc-sandbox`, `codex-app-server*` |

Key architectural distinction:
- **Pure step-driven loop (`oi-kit-agent::machine` pattern, Rig's `run.advance`)**: externalizes session loading, grants, and effect commits to a single host-owned `EffectHandler`. Decisions come from loaded authoritative state rather than loop-local variables. As Goose's `state-machine.md` explicitly states, persistence alone does not give exactly-once external effects; the host must still persist pre-dispatch identifiers and reconcile uncertain calls.
- **Tightly coupled host loop (`zeroclaw-kernel::ToolLoop`, `codex-core`)**: bundles policy hooks, retry/fallback routing, memory injection, provider clients, compaction, and process spawning inside one execution runtime. Embedding it verbatim inside `lina-core` risks creating a second authority for grants, retries, or transcripts unless heavily gutted.

## 3. Comparison Setup (Synthetic Only)

`core/tests/runtime_comparison.rs` drives three models through the same synthetic fixture:

- **Single authority (`CoreAuthority`)**: holds grants, pre-dispatch intent (`CallState::Attempted`), committed receipts (`CallState::Committed`), usage ledger, optional transcript sink (`record_transcript`), and session state keyed by `session_id`.
- **Scripted provider (`ScriptedProvider`)**: deterministic turn queue emitting tool calls, chunked streaming deltas, and token usage with zero network calls.
- **Counting tool (`CountingTool`)**: synthetic external side-effect store tracking `attempts`, `committed` writes, and `duplicates` per `(session_id, key)`, with an injectable `Notify` delay gate (no sleeps).
- **Candidates tested**:
  1. `hosted-control`: LINA's real `lina_core::wire::session::Session` state machine (plus `wire::pump::start` with `CARGO_BIN_EXE_engine-stand-in` for subprocess cancel/reap and resource measurements).
  2. `step-driven`: clean-room `StepDrivenMachine` (top-down ordered steps: steering drain -> approval/receipt check -> tool dispatch -> inference) committing all state mutations as typed `Effect`s through `CoreAuthority`.
  3. `history-only-embedded` (negative control): models an embedded loop that replays from transcript history without a pre-dispatch intent/receipt record and caches grants across calls.

## 4. Interrupt Failure Matrix

Captured verbatim from `cargo test --locked -p lina-core --test runtime_comparison -- --test-threads=1 --nocapture` (macOS arm64, `rustc 1.100.1`, debug test profile):

| Candidate | Scenario | Attempted | Committed | Duplicates | Missing inputs | Usage (in/out) | Remaining children | Final state |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `hosted-control` | `interrupt_before_dispatch` | 1 | 1 | 0 | 0 | 45 / 15 | 0 | `completed` |
| `step-driven` | `interrupt_before_dispatch` | 1 | 1 | 0 | 0 | 45 / 15 | 0 | `completed` |
| `hosted-control` | `interrupt_after_write_before_receipt` | 1 | 1 | 0 | 0 | 20 / 10 | 0 | `uncertain_pending_reconcile` |
| `step-driven` | `interrupt_after_write_before_receipt` | 1 | 1 | 0 | 0 | 20 / 10 | 0 | `uncertain_pending_reconcile` |
| `hosted-control` | `interrupt_after_receipt` | 1 | 1 | 0 | 0 | 45 / 15 | 0 | `completed` |
| `step-driven` | `interrupt_after_receipt` | 1 | 1 | 0 | 0 | 45 / 15 | 0 | `completed` |
| `hosted-control` | `interrupt_waiting_for_approval` | 0 | 0 | 0 | 0 | 20 / 10 | 0 | `waiting_for_approval` |
| `step-driven` | `interrupt_waiting_for_approval` | 0 | 0 | 0 | 0 | 20 / 10 | 0 | `waiting_for_approval` |
| `history-only-embedded` | `interrupt_after_write_before_receipt` | **2** | **2** | **1** | 0 | 45 / 15 | 0 | `completed` (**rejected**) |

Observed rejection signal:

```text
REJECT candidate=history-only-embedded reason=duplicate_uncertain_action duplicates=1 stale_grant_execs=2
```

In `interrupt_after_write_before_receipt`, both `hosted-control` and `step-driven` persist `CallState::Attempted` before invoking the external write. On resume, neither re-executes the action; both stop in `uncertain_pending_reconcile` with `duplicates=0`. `history-only-embedded` sees only an unanswered tool call in history, executes the write a second time (`duplicates=1`), and ignores mid-session grant revocation (`stale_grant_execs=2`).

## 5. Isolation and Lifecycle Checks

All checks passed for both `hosted-control` and `step-driven` under `core/tests/runtime_comparison.rs`:

| Check | Result |
| --- | --- |
| Identical text, conflicting permissions (`Allow` vs. `Deny`) | `ISOLATION step_allow=1/0 step_deny=0/0 hosted_allow=1/0 hosted_deny=0/0` (committed/duplicates); denied sessions record `CallState::Denied` with zero cross-session bleed |
| Cancellation and child reaping | `CANCEL hosted_remaining_children=0 step_remaining_children=0` (`hosted` kills `ignore-stop-apart` orphan spawned in its own session via `wire::pump`; `step-driven` cancels its active gated tool future via `watch::Sender`, dropping the live `ChildGuard` with zero manual abort and leaving the interrupted call in `uncertain_pending_reconcile` on resume with `attempts=1, committed=0, duplicates=0`) |
| Ordered steering & queued follow-up | `LIFECYCLE steering=fifo_observed`: `step-driven` drains `["steer-1", "steer-2"]` FIFO before dispatch and defers `after-1`; `hosted` subprocess `record.sent` records `[steer-1 (now), steer-2 (now)]` before `verdict` (`Event::Settled { says: 3 }`) and dispatches `after-1 (after)` only after turn 1 settles |
| Streaming deltas | `streaming=ordered_observed`: ordered chunks (`["part-1 ", "part-2 ", "done"]` on `step-driven`; `["The build is ", "passed"]` emitted by `engine-stand-in`) before terminal completion |
| Delayed tool reply | `delayed_tool=non_blocking_both`: gated slow session paused on `Notify` while an independent fast session completed on both `step-driven` and concurrent `engine-stand-in` subprocesses; releasing the gate finished each slow session with `1` commit |
| Changed grant (`Allow -> Deny`) | `changed_grant=enforced_both`: first call allowed/committed, grant revoked to `Deny`, second call blocked immediately on both `step-driven` and `engine-stand-in` (`record.sent` records `allow` for `g-a1` and `block` for `g-a2`; `committed=1, duplicates=0`) |
| No-transcript session (`record_transcript = false`) | `no_transcript=0_lines_both`: `0` transcript entries persisted in `CoreAuthority` for both candidates, and the hosted subprocess's actual launch directory holds only the fixture's `env` file (with no `home/` transcript artifacts), while grants, receipts, and usage accounting remained enforced |

## 6. Performance and Memory Under Identical 20-Turn Synthetic Load

Captured verbatim from `benchmark_identical_synthetic_load` (20 sequential turns, 1 tool call + streamed chunks per turn, macOS arm64, debug profile):

| Candidate | Cold startup (`us`) | First event (`us`) | Resume to first event (`us`) | RSS (`KiB`) | Scope of measurement |
| --- | ---: | ---: | ---: | ---: | --- |
| `hosted-stand-in-subprocess` | 310,186 | 255 | 2,815 | 2,880 | Compiled Rust `engine-stand-in` child process via `wire::pump::start`; resume replays all 20 `prior_lines` into a fresh subprocess and runs turn 21 to its first `Event::Piece` (`ps -o rss=` of child PID) |
| `hosted-session-sm-only` | 8 | 0 | 5 | 10,592 | Pure `wire::session::Session` state machine (no IPC); resume replays all 20 `prior_lines` on `Hello` and runs to first `Event::Piece`; RSS is `RUSAGE_SELF` of whole test binary |
| `step-driven-in-process` | 30 | 62 | 10 | 10,592 | In-process `StepDrivenMachine` + `CoreAuthority`; resume seeds a fresh authority with the same 20 `prior_lines`, constructs a fresh machine, and runs turn 21 to its first `Effect::RecordDelta`; RSS is `RUSAGE_SELF` of whole test binary |

Notes on interpreting these numbers:
- `hosted-stand-in-subprocess` measures IPC, JSON-line framing, process spawn, and reaping overhead only. It does **not** include Bun startup, native add-on extraction, or JavaScript heap of `lina-agent-runtime` (see Section 9).
- First-event latency for `step-driven-in-process` (`62 us`) is ~4.1x lower than `hosted-stand-in-subprocess` (`255 us`) on this synthetic load. On the equivalent 20-turn resume-to-first-event boundary, `hosted-stand-in-subprocess` (`2,815 us`, including subprocess spawn and stdin replay of all 20 lines) is ~282x slower than `step-driven-in-process` (`10 us`), reflecting the cost of OS process isolation and pipe IPC.
- `10,592 KiB` is the high-water mark (`RUSAGE_SELF`) of the entire test executable including Tokio and `lina-core`, not the marginal footprint of one session.

## 7. Trade-offs and Rejection Criteria

### Rejected patterns
1. **Any candidate that keeps a second authority for grants, retries, or effect completion** (for example, caching approvals inside the loop, or running a separate retry/loop-guard authority outside `lina-core`). In our negative control, a single cached grant produced `stale_grant_execs=2` after revocation.
2. **Any candidate that replays uncertain side effects from transcript history alone**. Without pre-dispatch `Attempted` state and receipt reconciliation in `CoreAuthority`, `interrupt_after_write_before_receipt` produced `duplicates=1`.
3. **Any in-process replacement that removes OS process/environment/filesystem isolation** for untrusted tools or shell execution. Running an in-process Rust loop directly inside `lina-core` shares core credentials, store handles, and process memory unless tool execution remains isolated behind a confined worker boundary (`wire::pump` / `landlock` / `exec-server`).

### Candidate trade-offs
- **Keep current hosted `lina-agent-runtime` (baseline)**: preserves mature `oh-my-pi` tool/MCP/subagent behavior, hard `env_clear()` + process-group + Landlock isolation, and clean v1 wire framing with `Session` pure state machine. Cost: Bun binary/add-on build matrix across 3 OS/arch targets, higher cold-start and memory footprint (unmeasured locally here), and two languages across the wire boundary.
- **Rig (`rig-agent` + `rig-core`)**: MIT license, crisp sans-IO `run.advance(settlement)` step boundary, small modular crate graph (avoid `rig-harness` Bevy ECS coupling). Still requires external `CoreAuthority` intent/receipt ledger and a separate sandboxed tool runner before replacing `lina-agent-runtime`.
- **Goose `oi-kit` (`oi-kit-agent`)**: Apache-2.0, closest structural match to LINA's desired contract (`StateMachine` + `SessionLoader` + `EffectHandler` + composable `Operation`s, explicit yield for approvals, clean cancellation). Still requires LINA's own pre-dispatch intent ledger, single grant authority, and out-of-process tool sandbox. Notice it is `0.1.0-alpha.17`.
- **ZeroClaw (`zeroclaw-kernel`)**: dual MIT/Apache-2.0, rich built-in features, but `ToolLoop<'a>` tightly couples mutable history, memory injection, provider switching, `rusqlite`, `reqwest`, and policy hooks into one runtime. High risk of dual authority if embedded whole; individual ideas or `zeroclaw-providers` could be evaluated separately, not `ToolLoop` verbatim.
- **Codex Rust (`codex-core`)**: Apache-2.0 (plus Ratatui MIT notice), battle-tested sandboxing crates (`codex-linux-sandbox`, `codex-bwrap`, `codex-exec-server`), but `codex-core` is a very large monorepo crate tightly integrated with Codex's own config, hooks, memory, compaction, and app-server protocols.

### Recommendation
Keep the hosted control (`lina-agent-runtime` over wire protocol v1) as the production runtime for now. Do **not** swap in ZeroClaw's `ToolLoop` or `codex-core` directly. If LINA later pilots a Rust execution loop behind the same `lina-agent-runtime` contract, prefer the `oi-kit-agent` step-driven `StateMachine` + `EffectHandler` architecture (or Rig's sans-IO `run.advance` pattern) **strictly behind `CoreAuthority`**, keeping shell/MCP/tool execution inside an isolated worker process so single-authority and isolation guarantees stay intact.

## 8. Reversible Migration Test

Verified in `reversible_migration_switches_adapters_behind_one_authority`:

```text
MIGRATION turns=3 committed=3 duplicates=0 reused=m1,m2 usage_calls=7 sequence=hosted->step-driven->hosted
```

Sequence executed against one `CoreAuthority`:
1. **Turn 1 (`hosted`)**: checks grant, persists `CallState::Attempted`, executes tool `m1/k1`, commits receipt + message + assistant reply + usage.
2. **Turn 2 (`step-driven`)**: loads prior state from `CoreAuthority`, verifies `turn-1-hosted` and `reply-1` are present, replays pending `m1/k1` to confirm receipt reuse with zero re-execution, then executes `m2/k2` once and commits receipt + `reply-2` + usage.
3. **Turn 3 (`hosted` rollback)**: serializes Turns 1 and 2 via `replay_lines()` matching `core/src/talk/before.rs` (255-byte `title_slot`, v3 `session` header, contiguous `parentId` chain, and `user`/`toolResult`/`assistant` content blocks validated with `lina_core::talk::lines::derive`), replays all lines via `Session::start` / `Hello` (asserting every line is emitted as `ToEngine::Line`), replays pending `m2/k2` to confirm receipt reuse with zero re-execution, then executes `m3/k3` once and commits receipt + `reply-3` + usage.

Final invariants: `committed=3`, `attempts=3`, `duplicates=0`, `usage_calls=7`, all 3 receipts in `CallState::Committed`.

### Required gate before choosing a replacement in production
1. Implement the candidate strictly behind the existing `lina-agent-runtime` v1 wire contract (no second grant store, no local retry authority, no product rename).
2. Pass the full `core/tests/engine_contract.rs`, `core/tests/engine_local/`, and `core/tests/runtime_comparison.rs` suites against the real candidate binary, including Linux Landlock confinement and MCP orphan reaping.
3. Verify `hosted -> candidate -> hosted` rollback on a disposable copy of a real session transcript and receipt ledger with zero duplicate external calls.
4. Benchmark the real built `lina-agent-runtime` (Bun binary + native add-on) vs. the real compiled Rust candidate binary on Linux x64 and macOS arm64 for cold startup, peak RSS, first token, and resume latency before retiring the hosted loop.

## 9. Verification Limits (`NOT RUN`)

- `NOT RUN: live session-loader.ts parse of rollback lines (agent-runtime/node_modules not installed locally; lines are validated against core/src/talk/before::title_slot, core/src/talk/lines::derive, and isValidSessionHeader invariants)`
- `NOT RUN: live lina-agent-runtime benchmark (agent-runtime/node_modules and agent-runtime/packages/coding-agent/dist not built locally)`
- `NOT RUN: core/tests/engine_contract.rs with real lina-agent-runtime (requires built agent-runtime binary and PostgreSQL harness; covered by CI Engine contract jobs on engine edits)`
- `NOT RUN: Linux Landlock confinement check (local host is macOS arm64)`
- `NOT RUN: live external LLM calls (no external LLM credentials configured locally; scripted provider used per #2186)`
