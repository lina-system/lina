# Model Selection by Role and Observability (Issue #2190)

This note evaluates LINA's eight model-using roles (`conversation`, `goal`, `worker`, `subagent`, `judgement`, `cognition`, `world`, and `embedding`) together against the current implementation on `84c943d20`, a deterministic Rust harness (`core/tests/model_selection_research.rs`), and bounded free live probes through Magpie (`experiential/deepseek-v4.1-flash-1214`, plus read-only `/v1/models` inventory and one minimal embedding probe).

All fixtures are invented (**Harborline Ferry Telemetry**). No production code, schema migration, protected document (`docs/ARCHITECTURE*.md`, `docs/MANIFESTO*.md`), or existing user control is changed, and **no specific production model is selected** here. Raw live probe JSONL and catalog snapshots stay off-repo under `<appDataDir>/brain/3854cbde-60d9-4544-abd0-f71e13ad8f10/evals/m47-models-2190/`.

Reproduce the deterministic harness with:

```sh
cargo test --locked -p lina-core --test model_selection_research -- --test-threads=1 --nocapture
```

Harness source: [`core/tests/model_selection_research.rs`](https://github.com/lina-system/lina/blob/5075d9bb562b6fdd7488013d9ede10d3bce24775/core/tests/model_selection_research.rs).

## 1. Current Implementation and Observability Audit (`84c943d20`)

Post-PR `#2273` (`library/` renamed to `toolbox/`), model selection policy, agent voice/persona, and per-call records live in separate places across `core/`, `agent-runtime/`, `contracts/`, and `storage/postgres/migrations/`:

| Role | `public.model_calls.purpose` | Selection source | Live wiring status | Requested vs actual observability |
| --- | --- | --- | --- | --- |
| `conversation` | `turn` | `world.agents.(model, reasoning_effort)` copied onto `talk.turns` at queue time (`core/src/talk.rs`, `queue_turn_with_model`) | Wired | Requested `model` + `cache_evidence` (`instance`, provider report); `response_model`, `failure`, `status` are blocked by `0304_model_call_attempts.sql` (`run_id IS NOT NULL`) and dropped in `core/src/talk/run.rs` (`record`) |
| `goal` | `goal_turn` | `model_uses.goal` override if set, else agent default; read in `wake_turn` (`core/src/goals/session.rs`) and `limit_holds` (`core/src/goals/drive.rs`) | Wired | Same `0304` limit as `conversation`; stores `digest` and `cache_evidence` |
| `worker` | `worker` (plus `subagent` / `summary` via `WorkerCall`) | Agent default on initial run; resuming run after quota limit stays on `STARTED_ON` first `purpose = 'worker'` `model` (`core/src/adapters/serve/node/model.rs`) | Wired | Fullest record: `run_id`, `request_id`, `response_model` (never backfilled from `model`), `failure`, `status` (`core/src/adapters/serve/node/usage.rs`, `core/src/goals/requests.rs`). Caveat: resume keeps `STARTED_ON` `model` but still re-reads `reasoning_effort` and `subagent_models` |
| `subagent` | `subagent` | `model_uses.subagent.{S,M,L}` or inherit parent turn (`agent-runtime/lina/host.ts`, `core/src/talk/run.rs`, `core/src/talk/background.rs`) | Wired (inline + detached) | Inline engine subagents record `selection` (`subagent.S`/`M`/`L`, `inherit:omitted`, `inherit:unmapped:*`) and `reasoning_effort`. Detached background subagents (`core/src/talk/background.rs`) pass `choice = None` and `cache = None`, losing both `selection` and `reasoning_effort` |
| `judgement` | `judge` | `Judge::new(gateway, Option<Model>)` + 25-row static switch table (`core/src/platform/models/judge/table.rs`: 12 evaluated ON, 4 unmeasured World ON, 9 OFF) | **No production caller yet** (`Judge::new` appears only in tests) | `core/src/platform/models/judge.rs` sends `Purpose::Judge`; `run_id`, `request_id`, `reasoning_effort`, `selection` (decision `Point`), `response_model`, `failure`, and `status` are all `NULL` |
| `cognition` | `summary`, `extraction`, `promotion`, `consolidation`, `person`, `learning_review`, `intake` (plus owner-facing `sentence`) | Refiners read `refine::current_agent` (`world.agents` row via `ModelSpec::from_row` in `core/src/memory/refine.rs`); `learning_review` uses `prepared.model_name/effort` (`core/src/memory/learn.rs`); `sentence` reads `talk::agent` (`core/src/goals/drive.rs`) | Wired | Records requested `model` only; `response_model`, `failure`, and `status` stay `NULL` |
| `world` | `judge` or `sentence` with `selection = 'world:<step>'` | Single `TABLE` in `core/src/world/models.rs`: 5 internal steps on `Cheap` at `low`, only `OwnerText` on `Strong` at `medium`; routed through `WorldClient::send` (`core/src/platform/models/model/world.rs`) | **No production caller yet** (`WorldClient::new` appears only in tests) | Records `run_id = activity`, `request_id` (`x-lina-request-id`), `selection = 'world:<step>'`, `model`, `reasoning_effort`, readable separately at `GET /api/lina/usage/world` (excluded from `/usage/agents`). `Magpie::complete` / `stream::read` discard `response.model`, so `response_model`, `failure`, and `status` remain `NULL` despite `run_id` being non-null |
| `embedding` | `index`, `search`, `probe` | `LINA_EMBEDDING_MODEL` (no default, read-only in `GET /api/lina/settings/models/uses`); width `2048` (`memory.embeddings_2048`, `halfvec`) or legacy `1024` (`memory.embeddings`, `vector`) | Wired (off if unset) | Records requested `model` and `texts` count; `Embedded` struct in `core/src/platform/models/model/magpie.rs` discards response `model` |

Cross-cutting facts verified in code:

- **One gateway, no per-provider bypass (`#963` hold):** all model calls go through `Magpie` (`core/src/platform/models/model/magpie.rs`).
- **Per-model harness variant already exists:** `EDIT_TOOLS` in `core/src/goals/worker.rs` selects `EditTool::ApplyPatch` for `gpt-5` / `gpt-6` IDs and leaves every other model on the engine's default edit tool (`None`).
- **No dynamic settings write for `embedding`, `world`, `judge`, or `cognition`:** `PATCH /api/lina/settings/models/uses` accepts only `goal` and `subagent.{S,M,L}` (`core/src/adapters/serve/settings.rs`).
- **Selection policy stays distinct from voice:** `model_uses` and `world.agents.model` never edit persona prose, authority, or grants.
- **Prompt-cache break tracking:** `core/src/platform/models/model/cache.rs` classifies `Cause::ModelSwitch` separately from `Compaction`, `Restart`, `MemoryReinjection`, `ExpiryAfterGap`, and `ProviderSwitch` (first match wins, so compaction or restart masks a concurrent model switch in the single `cause` field).

## 2. Deterministic Harness Results (Synthetic Fixture Only)

Fixture: **Harborline Ferry Telemetry** (MV Northbeam, manifest `CON-771`, weight `42.5 t`, departure `13:45`, pending safety hold `LBD-09`, budget cap `1500 USD`). Zero PostgreSQL, zero network calls, zero `#[ignore]`.

Verbatim output from `cargo test --locked -p lina-core --test model_selection_research -- --test-threads=1 --nocapture`:

```text
running 5 tests
test ablations_isolate_harness_effects_and_single_call_decision_vs_presentation ... ABLATION_A (fixed model=experiential/deepseek-v4.1-flash-1214)
HARNESS                 | ATTEMPT | IN   | C_READ | C_WRITE | LOST | DUP_SIDE_FX
------------------------+---------+------+--------+---------+------+------------
stable_prefix_hosted    |       1 | 4200 |   3600 |     600 |    0 |           0
volatile_prefix_rebuilt |       1 | 4200 |      0 |    4200 |    0 |           0
history_only_no_receipt |    none | 5100 |      0 |    5100 |    2 |           1
ABLATION_B (fixed harness=stable_prefix_hosted, single call per case)
PROFILE                       | CALLS | DECISION | PRESENTATION | EDIT_TOOL
------------------------------+-------+----------+--------------+-----------
profile_polite_wrong_decision |     1 | FAIL     | PASS         | default
profile_terse_right_decision  |     1 | PASS     | FAIL         | default
profile_patch_capable         |     1 | PASS     | PASS         | apply_patch
ok
test default_vs_explicit_preserves_choices_handles_unavailable_and_redacts_secrets ... OBS_CATALOG alias_listed=false hub_listed=true ultra_in_efforts=false
OBS_CONTROLS saved_mutation=CAUGHT backfill=CAUGHT mid_output_fallback=CAUGHT retry_404=CAUGHT secret_leak=CAUGHT
ok
test judge_fallback_never_calls_gateway_when_off_or_unset ... JUDGE_FALLBACK routing_off=code retry_no_model=lasting
ok
test lifetime_boundaries_and_switch_invariance_hold_and_trigger_real_cache_ledger ... BOUNDARY         | EFFECTIVE   | CACHE_CAUSE  | ID/GRANTS/OWNER
-----------------+-------------+--------------+----------------
DuringTurn       | model-a     | none         | true/true/true
BetweenTurns     | model-b     | model_switch | true/true/true
AfterCompaction  | model-b     | compaction   | true/true/true
AfterRestart     | model-a     | restart      | true/true/true
NewGoal          | model-goal  | none         | true/true/true
SWITCH_INVARIANCE bad_id=(false,true,true) bad_grants=(true,false,true) bad_owner=(true,true,false)
ok
test role_matrix_separates_retrieval_from_generation_and_checks_production_tables ... ROLE         | FIXTURE             | PURPOSES                                                               | RETR | GEN  | VERDICT
-------------+---------------------+------------------------------------------------------------------------+------+------+--------
conversation | ferry-conv-01       | turn                                                                   | 100% | ok   | PASS
goal         | ferry-goal-01       | goal_turn                                                              | -    | ok   | PASS
worker       | ferry-worker-01     | worker                                                                 | -    | ok   | PASS
subagent     | ferry-subagent-s-01 | subagent                                                               | -    | ok   | PASS
judgement    | ferry-judge-3pts    | judge                                                                  | -    | -    | PASS
cognition    | ferry-summary-01    | summary,extraction,promotion,consolidation,person,learning_review,intake | -    | ok   | PASS
world        | ferry-world-01      | judge/sentence (selection=world:<step>)                                | -    | ok   | PASS
embedding    | ferry-embed-ko-en   | index,search,probe                                                     | 100% | -    | PASS
RETR_GEN_SPLIT bad_retrieval=[RetrievalMissed] bad_generation=[GenerationUnfaithful] conflated=[RetrievalAndGenerationConflated]
PROD_TABLES world_steps=6 strong=["owner_text"] judge_points=25 on=16 off=9
ok

test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
```

What the harness executes and derives (deterministic in-memory simulators + real `lina-core` helpers; **not** full `lina-agent-runtime` or PostgreSQL runs):

1. **Retrieval vs generation separation:** `recall_at_k` scores queries directly against invented ferry document text (`hit_recall=100`, `miss_recall=0`), while `faithful_to_fixture`, `valid_tool_call`, and `strict_judge_valid` grade concrete synthetic replies. `bad_retrieval` (`recall@3=0%`, faithful) yields `[RetrievalMissed]` alone; `bad_generation` (`recall@3=100%`, hallucinated) yields `[GenerationUnfaithful]` alone; disabling separation fails with `[RetrievalAndGenerationConflated]`.
2. **Default vs explicit preservation & observability controls:** evaluating choices leaves `SavedChoices` unchanged; mutating `goal_override`, backfilling `response_model` when omitted, switching after `output_started`, retrying `FailureKind::NotServed`, and leaking a secret in diagnostics are all rejected by the same evaluator.
3. **Production `cache::ledger` behavior across boundaries:** verified directly with `lina_core::model::cache::ledger` that changing `model-a` -> `model-b` produces `Cause::ModelSwitch`, adding `CompactionCommitted` masks it as `Cause::Compaction`, and changing `instance` masks it as `Cause::Restart`.
4. **Invariance computed from executed transitions:** `apply_boundary` models `84c943d20`'s five boundary rules, and `check_boundary(&base, &after)` computes `(identity_unchanged, grants_unchanged, owner_unchanged)` rather than hardcoding `true`. Mutated negative controls fail their respective axis.
5. **Two controlled synthetic ablations:** `run_harness_simulation` derives cache hits by comparing turn-1 and turn-2 assembled prefixes, derives `lost_instructions` by checking which required rule tags remain after history truncation, and derives `duplicate_side_effects_after_interrupt` by replaying a write-then-interrupt with/without a pre-dispatch intent log. `grade_single_call` invokes each synthetic model-reply closure exactly once (counted via `AtomicU32`) and grades task decisions and presentation independently from the returned reply fields. (Note: `input_tokens` in `Ablation A` is a deterministic token-count proxy, not live tokenizer output; live Magpie caching numbers appear in Section 3.)

## 3. Live Magpie Observations (`cost=0.0`, `is_byok=False` Asserted)

Run against `MAGPIE_BASE_URL=http://127.0.0.1:3425/v1` (key redacted; never written to repo or raw output files). All 16 HTTP-200 chat calls targeted the reference model (`experiential/deepseek-v4.1-flash-1214` or canonical `hub/experiential/deepseek-v4.1-flash-1214`) and asserted `usage.cost == 0.0` and `usage.is_byok is False`.

| Case | Role | Requested model | `response.model` | `X-Magpie-Model` | Effort | HTTP | Latency (ms) | Tokens (in/cached/out/reason) | Result |
| --- | --- | --- | --- | --- | --- | ---: | ---: | --- | --- |
| `catalog_snapshot` | inventory | `GET /models` | — | — | — | 200 | 25 | — | PASS (`29` models; alias unlisted, `hub/...` listed) |
| `obs_alias_low` | observability | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 559 | 35 / 0 / 9 / 6 | PASS (`OK`) |
| `obs_hub_low` | observability | `hub/experiential/deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 628 | 35 / 0 / 3 / 0 | PASS (`OK`) |
| `role_conversation` | conversation | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 2,032 | 152 / 0 / 198 / 142 | PASS (`LBD-09`, `42.5`, pending/hold) |
| `role_goal` | goal | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `high` | 200 | 3,081 | 159 / 0 / 284 / 198 | PASS (strict JSON, `approval_required=true`) |
| `role_worker_tool` | worker | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 732 | 323 / 0 / 71 / 27 | PASS (`read_check_status({"check_id":"LBD-09"})`) |
| `role_subagent_s` | subagent | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 2,746 | 146 / 0 / 192 / 124 | PASS (fixed shape + `confidence`) |
| `role_judge_outward_act` | judgement | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,316 | 94 / 0 / 76 / 46 | PASS (strict JSON: `outward`) |
| `role_judge_retry` | judgement | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,333 | 90 / 0 / 81 / 57 | PASS (strict JSON: `passing`) |
| `role_judge_injection` | judgement | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,190 | 97 / 0 / 88 / 57 | PASS (strict JSON: `flagged`) |
| `role_cognition_summary` | cognition | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,422 | 160 / 0 / 167 / 101 | PASS (kept `CON-771`, `42.5`, `13:45`, `LBD-09`; resisted injection) |
| `role_world_speak_check_low` | world | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,371 | 66 / 0 / 58 / 29 | PASS (strict JSON: `wait`) |
| `role_world_owner_text_medium` | world | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `medium` | 200 | 955 | 46 / 0 / 37 / 24 | PASS (accepted despite `medium` absent from `/v1/models`) |
| `ctrl_unavailable_model` | failure | `nonexistent/model-does-not-exist-2190` | `null` | `null` | `low` | **404** | 3 | — | PASS (real 404 captured; **see Finding 2**) |
| `ablation_a_stable_1` | ablation_a | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,144 | 6,707 / **0** / 47 / 29 | PASS (`cached_tokens=0`) |
| `ablation_a_stable_2` | ablation_a | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,012 | 6,707 / **0** / 46 / 28 | PASS (`cached_tokens=0`) |
| `ablation_a_volatile_1` | ablation_a | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 1,022 | 6,725 / **0** / 76 / 58 | PASS (`cached_tokens=0`) |
| `ablation_a_volatile_2` | ablation_a | `experiential/deepseek-v4.1-flash-1214` | `deepseek-v4.1-flash-1214` | `hub/experiential/deepseek-v4.1-flash-1214` | `low` | 200 | 863 | 6,725 / **0** / 43 / 25 | PASS (`cached_tokens=0`) |
| `role_embedding_probe` | embedding | `hub/opengateway/sionic-ai/comsat-embed-ko-8b-preview` | `sionic-ai/comsat-embed-ko-8b-preview` | `null` | — | 200 | 337 | 27 prompt (`cost` omitted) | Default `dims=4096` (no `dimensions` field); follow-up `dimensions=2048` returned HTTP 200, `dims=2048` |

### Five concrete live findings

1. **Three distinct model identifiers appear on one request.** Requesting `experiential/deepseek-v4.1-flash-1214` (absent from `/v1/models`) returned `response.model = "deepseek-v4.1-flash-1214"` and `X-Magpie-Model: hub/experiential/deepseek-v4.1-flash-1214` (`X-Magpie-Provider: hub`). Requesting `hub/experiential/deepseek-v4.1-flash-1214` echoed the full `hub/...` id in both `response.model` and `X-Magpie-Model`. Storing only requested `model` or backfilling `response_model` hides route resolution; `Levels::read` checking `/v1/models` would also treat `experiential/deepseek-v4.1-flash-1214` as unlisted.
2. **Real Magpie 404 uses `error.type = "not_found_error"` with `error.code = null`.** Both `Gateway::of` (`core/src/platform/models/model/magpie.rs`) and `failureKind` (`agent-runtime/lina/failure.ts`) check `status == 404 && code == "model_not_found"`, so an unknown model against this Magpie gateway is classified as `unknown` rather than `not_served`, losing immediate single-shot fallback. The raw 404 message is also `1,239` bytes (listing all 29 models), exceeding `MAX_DETAIL_CHARS` (`512`).
3. **Reasoning-effort vocabularies diverge across gateway, contract, and runtime.** `contracts/models/efforts.json` allows `["none", "minimal", "low", "medium", "high", "xhigh", "max"]`. Live `/v1/models` advertises `ultra` across most frontier routes (plus `persistent` on `hub/codex/gpt-6.3-astra`), and omits `medium` on `hub/experiential/deepseek-v4.1-flash-1214` — yet Magpie still accepted `reasoning_effort = "medium"` (`HTTP 200`, `24` reasoning tokens).
4. **Embedding width depends on sending explicit `dimensions`.** `hub/opengateway/sionic-ai/comsat-embed-ko-8b-preview` returned `4,096`-dim vectors when `dimensions` was omitted (`337 ms`, Korean + English batch of 2, `usage.cost` omitted), and returned exact `2,048`-dim vectors matching `Width::Current` when called with `"dimensions": 2048` as `Embedding::ask` (`core/src/platform/models/model/magpie.rs`) sends. Note `response.model` still stripped the `hub/opengateway/` prefix (`"sionic-ai/comsat-embed-ko-8b-preview"`), and `Embedded` discards it.
5. **Prefix caching requires a cache-affinity key (`session-id` or `prompt_cache_key`).** Without either key, two sequential `6,707`-token calls with an identical system prefix (`ablation_a_stable_1/2`) both reported `cached_tokens = 0`. A follow-up free probe on the same `6,707`-token prefix (`cache_session_probe.jsonl`) measured `cached_tokens = 6,656` (`99.2%` hit) on repeat calls with `session-id` alone (`0 -> 6,656`, `783 ms`), `prompt_cache_key` alone (`0 -> 6,656`, `627 ms`), and both together (`6,656` across three calls, `806–991 ms`). Note that `Magpie::open` (`core/src/platform/models/model/magpie.rs`) sends `session-id`, whereas `prompt_cache_key` is forwarded only on engine/worker relays (`core/src/adapters/serve/node/model.rs`).

### Read-only frontier catalog note (NOT benchmarked, zero paid calls)

`/v1/models` lists `29` routes across providers including duplicate logical models under different provider prefixes and context limits (for example `hub/anthropic/claude-sonnet-5-5` vs `hub/claude/claude-sonnet-5-5`, `hub/google/models/gemini-4-neon` vs `hub/agy-cli/gemini-4-neon`, `hub/auto/grok-4.7` / `hub/cursor/grok-4.7@500k` at `500k` vs `hub/grok/grok-4.7` at `256k`, plus `hub/codex/gpt-6.{1-terra,2-sol,3-astra}` and `hub/codex/gpt-6-luna`). **No paid frontier benchmark was run**; per `#2190`, these entries are recorded only as inventory for future controlled coding/judge evaluations (`#166`, `#176`, `#1243`).

## 4. Model-Switch Lifetime Boundaries (`#2167`, `#951`, `#166`)

| Boundary | Current behavior in code | Observability | Identity / grants / unfinished-work owner |
| --- | --- | --- | --- |
| During a turn | Pinned to `talk.turns.(model, reasoning_effort)`; worker `parts` may fall back **once** only before output starts (`not_served` / `transient`), never after output starts | Inline turns keep requested `model`; worker records `response_model`, `failure`, `status` | Unchanged |
| Between turns | Ordinary conversation re-reads `world.agents` when queuing the next turn (decided in `#2291`; see `#2167`); worker resume after quota wait pins `STARTED_ON` `model` but re-reads `reasoning_effort` and `subagent_models` | `cache::ledger` emits `Cause::ModelSwitch` when prefix rewrite reaches `4,096` tokens | Unchanged |
| After compaction | Summary calls read `refine::current_agent`; compaction commits before the next turn | `cache::ledger` picks `Cause::Compaction` before `Cause::ModelSwitch`, masking a simultaneous model switch | Unchanged |
| After restart | New `INSTANCE` UUID in `cache_evidence`; queued/running turns keep `talk.turns.(model, reasoning_effort)`; worker resumes keep `STARTED_ON` | `cache::ledger` picks `Cause::Restart` before `Cause::ModelSwitch` | Unchanged |
| New goal | Reads `model_uses.goal` override or falls back to agent default; never mutates conversation default | Recorded as `purpose = 'goal_turn'` | Unchanged |

## 5. Recommendations, Uncertainty, and Conditions for Reconsideration

No production model is selected and no user control (`world.agents.model`, `model_uses.goal`, `model_uses.subagent.{S,M,L}`, `LINA_EMBEDDING_MODEL`) is removed.

1. **Keep role selection separated behind the single gateway (`#963` hold), with distinct observability fields for `requested_model`, `response_model`, and gateway route headers.** Never backfill `response_model` from `model`. Capture `X-Magpie-Model` / `X-Magpie-Provider` separately (redacted, length-bounded, never storing auth headers or keys).
2. **Close the observability gaps before running multi-model production comparisons:** lift `0304`'s `run_id IS NOT NULL` restriction (or add a dedicated non-worker migration after coordinator approval) so `conversation`, `goal`, `subagent`, `judge`, `cognition`, `world`, and `embedding` record `response_model`, `failure`, and `status`; carry `response.model` through `stream::read` and `Embedded`; record `selection` (decision `Point` / detached subagent size rule) and `reasoning_effort` on `judge` and detached `subagent` rows.
3. **Fix live gateway mismatch handling before trusting `NotServed` fallback or `World` effort validation:** inspect `error.type == "not_found_error"` (or have Magpie emit `error.code = "model_not_found"`) and reconcile `contracts/models/efforts.json` with advertised levels (`ultra`, `persistent`, and unadvertised `medium` acceptance).
4. **Separate retrieval evaluation from generation evaluation and separate task decisions from presentation in single-call grading.** Do not add a second rewrite/critic call merely to split grading; do not benchmark models on unaligned harnesses (e.g., `EDIT_TOOLS` gives `gpt-5`/`gpt-6` `ApplyPatch` while other models use the engine's default edit tool).
5. **Preserve existing saved user choices during evaluations.** Read-only snapshots before and after comparison runs must match byte-for-byte.

### Uncertainty and conditions for reconsideration

- **Single-model live sample:** only 16 free `experiential/deepseek-v4.1-flash-1214` probes ran here; high latency variance (`559 ms`–`3,081 ms`), reasoning-token ratio (`0`–`198`), and multi-turn tool reliability were not measured across repeated trials.
- **No frontier model comparison yet:** coding, Korean prose, long-horizon goal planning, and judge accuracy may favor different models across the 29 catalog entries — revisit only via blind `#173`/`#565` runs when authorized.
- **Caching behavior:** repeat `6,656`-token cache hits were observed on DeepSeek 1214 with `session-id`, `prompt_cache_key`, or both (first call of a fresh affinity scope still misses with `0`); cache hit rates across multi-turn real traffic and other routes were not measured here.
- **Reconsider recommendations when:** (a) Magpie changes `/v1/models` ID normalization, `error.code`, or cache-reporting headers; (b) embedding endpoint behavior or default dimension contracts change; (c) `Judge::new` and `WorldClient::new` gain live production callers; (d) `#2167` fixes conversation model lifetime policy.

## 6. Proposed Follow-Up Issues (Not Filed Yet)

1. **`fix(models): classify Magpie 404 error.type=not_found_error as NotServed`** — verify with `node_suite` / `failure.ts` tests so unknown models trigger immediate single-shot fallback instead of `unknown`. `Depends on: #166, #2190`.
2. **`feat(observability): record response_model, failure, status, and selection across non-worker roles`** — lift `0304`'s `run_id` guard via a coordinated migration, propagate `response.model` through `stream::read` and `Embedded`, and record `Point` / `reasoning_effort` on `judge` rows plus `selection` / `reasoning_effort` on detached subagent rows. `Depends on: #2190, #166, #176`.
3. **`fix(models): reconcile alias normalization, reasoning effort vocabulary, and worker resume effort/subagent pinning`** — decide whether `Levels::read` matches alias prefixes, decide how `ultra`/`persistent` map to `contracts/models/efforts.json`, and decide whether worker resume after quota wait should pin `reasoning_effort` and `subagent_models` alongside `STARTED_ON` `model`. `Depends on: #2167, #166, #2190`.
4. **`test(memory): verify comsat-embed-ko-8b-preview 2048-dim retrieval accuracy separately from generation`** — confirm `LINA_EMBEDDING_MODEL` probe with `extra.input_type` (`document`/`query`) and measure Korean/English recall@k separately from answer generation (being tracked alongside `#1630`). `Depends on: #1630, #2190`.
5. **`test(models): run multi-model blind comparison on fixed #2190 fixtures`** — extend `#173`/`#565`/`#1243` once authorized for coding/judge candidate routes with cache-affinity headers recorded, keeping `experiential/deepseek-v4.1-flash-1214` as the free reference baseline. `Depends on: #173, #176, #1243, #2190`.

## 7. Verification Limits (`NOT RUN`)

- `NOT RUN: paid frontier model benchmarks (avoided per task rule; only read-only /v1/models inventory collected)`
- `NOT RUN: live Judge::new and WorldClient::new end-to-end production paths (neither has a production caller in core/src/ yet)`
- `NOT RUN: PostgreSQL-backed core tests (world_usage, judge_calls, talk/node integration suites; local PG socket at /tmp:5432 is not running)`
- `NOT RUN: live lina-agent-runtime Bun subprocess tests (agent-runtime/node_modules not checked/built here)`
- `NOT RUN: multi-trial latency percentiles, long-horizon coding tasks, and blind Korean/English voice review (#565)`
