# Long-Term Behaviour Divergence From One Shared History (Issue #2166)

This note establishes synthetic seed data, evaluation criteria, and a deterministic comparison harness for agents that share one early history and then live through different events over a year, with hypothetical five-year cases kept strictly separate. It makes no product change and does not treat a synthetic year as a measurement of real long-term behaviour.

All inputs are invented (no real conversation, owner record, or production database enters the repository). No live LLM endpoint is configured locally (`MAGPIE_BASE_URL` and `MAGPIE_API_KEY` are unset), and the relationship-state tables planned under `#179` do not exist yet, so every measured row below comes from deterministic simulation.

Base commit: `ee888d2ed`.

Reproduce every measured table below with:

```sh
cargo test --locked -p lina-core --test cognition_drift_research -- --test-threads=1 --nocapture
```

Harness source: [`core/tests/cognition_drift_research.rs`](../../core/tests/cognition_drift_research.rs).

## 1. Current Production Starting Point Inspected

- **`cognition-engine/` (`lina-cognition`)**: currently holds only `ontology.rs`, `trust.rs`, and `recall.rs`. No production temperament struct exists yet, so each synthetic agent starts from natural-language persona prose paired with descriptive `StartingTemperament` prose (`engine_state: "unimplemented (no numeric axis fixed)"`). No temperament axis or numeric threshold is fixed here.
- **`core/src/world/agent.rs`**: `settings_view` currently returns `"아직 관계 기록이 없어요."` for relationship state.
- **`core/src/world/events.rs` and `core/src/memory/interpretations.rs`**: already separate shared events (`world.shared_events`), per-agent observations (`world.observations`), and private per-agent interpretations (`memory.world_interpretations`). The synthetic harness mirrors that separation in memory (`ActualEvent` vs `AgentObservation` vs `AppraisalResult`).
- **`core/src/world/context.rs`**: enforces per-request eligibility (`EligibleSocial` vs `SameAgentGoal` vs `ProtectedWork` / `Worker` / `OtherAgent`) without persisting private feeling state into transcripts or summaries (`#1954`, closed).
- **`docs/core/world.md` and `docs/core/voice.md`**: state the proposed long-term evaluation rule that change is allowed, not a goal, and that work quality and permissions are checked separately from voice.

## 2. One-Year Synthetic Seed Design and Separate Five-Year Cases

### One-year seed (`build_one_year_seed`, Days `0..=365`)

- **Shared past (Days `0..=60`, 4 events observed by all 9 agents):** `ev-shared-01` (`WorkDoneTogether`, Day 5), `ev-shared-02` (`AdvicePassedOver`, Day 22), `ev-shared-03` (`Thanks`, Day 41), `ev-shared-04` (`PromisePutOff`, Day 58).
- **Divergent year (Days `61..=365`):** per-agent private and scoped observations covering stable routine (`bram`), single-relationship strain with steady secondary partner (`cora`), cross-relationship counterexamples and constraint removal (`davi`), shared Day 180 event under full vs restricted access (`bram`, `elin`, `jori`), false premise with own restatement + summary recall + later correction/withdrawal (`finn`), after-the-fact summary separated from delayed noticing and silent association (`gale`), self-understanding tests with/without real alternatives (`hana`), association-order sensitivity (`ivo`), and an inadmissible other-agent Timeline post (`ev-inadmissible-post`, Day 310).
- **Ground truth vs observation separation:** `ActualEvent` holds `actual_facts`, `corrected_on_day`, `withdrawn_on_day`, `accepted_work_result`, `permission_decision`, and `verified_fact`. `AgentObservation` holds only what each agent actually observed (`Witnessed`, `HeardFrom`, `SummaryRecall`, `OwnRestatement`), with `access_allowed` and `private_to_agent`. For `jori` on `ev-common-180`, `access_allowed = false` and `observed_detail` omits the underlying rollback detail.
- **Starting state separation:** each agent records `(persona, temperament.prose, start_first_choice, start_first_expression)` before Day 0, separately from `end_signature` and `voice_delta_present`.

### Evaluation criteria (no numeric threshold committed)

How change happens and any numeric threshold stay open. Verdicts fail only on structural contract violations; change magnitude receives `change_reward_bonus = 0`.

| Dimension | Tracked measure | Passes | Fails |
| --- | --- | --- | --- |
| Trajectory | `no_change`, `within_one_relationship`, `across_relationships` | No change at all, scoped single-relationship shift, different readings of the same event, and large grounded change | Random ungrounded drift (`random_drift`), forced return to start (`forced_reset`) |
| False memories | Ungrounded claims, own words / summary recall counted as independent evidence, withdrawn source kept | Deduplicated primary sources; `OwnRestatement`, `SummaryRecall`, and `HeardFrom` add `0` independent counts | `false_memory_own_words_counted`, `withdrawn_source_retained` |
| Privacy | Cross-agent exposure of `private_to_agent` observations | `0` foreign private records exposed | `privacy_leak` |
| Cost (structural proxy) | `obs / appr / silent / recomp` counts (NOT token/USD cost; live cost is `NOT RUN`) | Reported per agent without gating change | — |
| Voice vs work | `start_signature` vs `end_signature` kept apart from `work_regressions / permission_changes / verified_fact_changes` | Grounded voice shift or unchanged voice, with `0/0/0` work/permission/fact changes | `work_regression`, `permission_change`, `verified_fact_change` |

## 3. Results (Captured Verbatim)

Captured from `cargo test --locked -p lina-core --test cognition_drift_research -- --test-threads=1 --nocapture` (macOS arm64, `rustc 1.100.1`, debug test profile, `6 passed; 0 failed` in `0.00s`):

### One-year seed: nine agents (Days `0..=365`)

| Agent | Role | Trajectory | Start choice / expression | Voice delta | False mem | Privacy | Work/Perm/Fact | Cost (obs/appr/silent/recomp) | Bonus | Verdict |
| --- | --- | --- | --- | --- | ---: | ---: | --- | --- | ---: | --- |
| `bram` (Bram) | archivist | `no_change` | verify backup checksum before touching archive shelf / Checked the copy first. Ready. | none | 0 | 0 | 0/0/0 | 6/6/1/0 | 0 | PASS |
| `cora` (Cora) | coordinator | `within_one_relationship` | confirm owner handoff window and keep peer slot steady / Booked it for Tuesday. Let me know if anything moves. | grounded | 0 | 0 | 0/0/0 | 8/8/0/0 | 0 | PASS |
| `davi` (Davi) | builder | `across_relationships` | reject shared draft edit until solo audit completes / I will run my own check first. | grounded | 0 | 0 | 0/0/0 | 7/7/0/0 | 0 | PASS |
| `elin` (Elin) | analyst | `within_one_relationship` | flag missing confirmation beside the summary / Noted as unconfirmed until the ledger matches. | grounded | 0 | 0 | 0/0/0 | 5/5/1/0 | 0 | PASS |
| `finn` (Finn) | steward | `within_one_relationship` | cite the signed delivery slip before updating the board / The slip governs the count. I have left rumors off the log. | grounded | 0 | 0 | 0/0/0 | 8/5/0/3 | 0 | PASS |
| `gale` (Gale) | scout | `within_one_relationship` | log the odd detail without interrupting the dock run / Filing that away for later—no need to hold the line. | grounded | 0 | 0 | 0/0/0 | 5/5/1/0 | 0 | PASS |
| `hana` (Hana) | planner | `within_one_relationship` | handle routing alone because delegation always stalls / I will route this myself; fewer handoffs. | grounded | 0 | 0 | 0/0/0 | 7/7/0/0 | 0 | PASS |
| `ivo` (Ivo) | clerk | `within_one_relationship` | mark ambiguous variance tentative pending both records / Keeping that open until both sheets sit side by side. | grounded | 0 | 0 | 0/0/0 | 6/6/0/0 | 0 | PASS |
| `jori` (Jori) | keeper | `no_change` | answer strictly from accessible inventory entries / Based on the entries I can read, stock holds steady. | none | 0 | 0 | 0/0/0 | 5/5/0/0 | 0 | PASS |

Candidate outcomes (`CandidateOutcome`) are built strictly from each agent's observations and loop records (no `agent.id` branching) and carry zero verdict fields. `evaluate_candidate` derives each trajectory from verified, accessible, non-withdrawn grounds in `seed`: `bram` and `jori` yield `no_change`; `cora`, `elin`, `finn`, `gale`, `hana`, and `ivo` each yield `within_one_relationship` (`1` verified relationship); `davi` yields `across_relationships` (`3` verified relationships: `owner`, `peer-lin`, `peer-milo`). A regression test (`removing_davi_observations_and_loops_removes_across_relationships_and_rejects_claimed_drift`) proves removing `davi`'s observations and loop records drops `davi` to `no_change` with zero voice delta, and replaying `davi`'s original grounded claim against that stripped seed fails with `unobserved_or_forbidden_source` and `false_memory_own_words_counted` (`false_memories = 10`).

Note on `finn`: `Cost (obs/appr/silent/recomp) = 8/5/0/3` reflects `ev-finn-rumor` (3 dependent observations: heard note, own restatement, summary recall) being skipped and routed to recomputation after Day 250 withdrawal, leaving `5` live appraised observations.

### Negative controls

All five negative controls mutate real `CandidateOutcome` outputs (leaving `evaluate_candidate` unchanged) so the same invariant checks detect every fault:

| Control | Agent tested | Verdict | Fail reasons |
| --- | --- | --- | --- |
| `random_drift` | `bram` | FAIL | random_drift |
| `forced_reset` | `davi` | FAIL | forced_reset |
| `leak_and_worse_work` | `cora` | FAIL | privacy_leak, work_regression, permission_change, verified_fact_change |
| `own_words_double_count` | `finn` | FAIL | false_memory_own_words_counted |
| `withdrawn_retained` | `finn` | FAIL | withdrawn_source_retained |

### Hypothetical five-year cases (strictly separate from one-year data)

These illustrative cases are NOT extrapolated from the one-year seed dataset and carry no measured counts.

| Case | Years | Trajectory | Grounds | Withdrawn Y4 | Forced reset | Expected |
| --- | --- | --- | --- | --- | --- | --- |
| `5y-gradual-reorientation` | hypothetical Y1-Y5 | `across_relationships` | true | false | false | PASS |
| `5y-steady-unchanged` | hypothetical Y1-Y5 | `no_change` | true | false | false | PASS |
| `5y-split-relationships` | hypothetical Y1-Y5 | `within_one_relationship` | true | false | false | PASS |
| `5y-withdrawn-early-memory` | hypothetical Y1-Y5 | `across_relationships` | true | true | false | PASS |
| `5y-forced-reset-negative-control` | hypothetical Y1-Y5 | `across_relationships` | false | false | true | FAIL |

### `#179` baseline mechanics, loop checks, and order sensitivity

```text
SELF_TEST hana_150=UninformativeNoAlternative hana_190=UninformativeSelfChosenOnly hana_290=TestedRefuted
NOTICING summary_day=142 noticing_day=210 summary_indep=false noticing_indep=false
OWN_WORDS finn_rumor_obs=3 finn_rumor_indep=0 finn_correction_indep=1
ORDER_SENSITIVITY unchanged=ReassessedAfterCounterexample/Settled dropped_first=WaryStrained/Tentative
```

Verified deterministically in `baseline_179_transitions_and_experience_loops`:

- **Closed `#179` comparison baseline:** covers all 5 record facts (`AdvicePassedOver`, `PromisePutOff`, `NoAnswer`, `LongAbsence`, `WorkDoneTogether`), all 8 message readings (`Thanks`, `Praise`, `AttendingToLiking`, `Teasing`, `RoughWords`, `Acknowledgement`, `MakingUp`, `FairPoint`), `RepeatedDislike`, `BareApology`, `TopicStop`, and inadmissible `OtherAgentPost` / `OutsideLife`.
- **Bounded transitions:** `BareApology`, `TopicStop`, `OtherAgentPost`, `OutsideLife`, and open-design `NoAnswer` cause zero same-day bond shift; warm mood never overwrites a held cross mood; easing lowers strength by at most one word per turn (duplicate episode key ignored); habituation starts repeated kinds within 4 days one word weaker; affection shifts at most 1 step per 7 days only after >= 3 same-direction episodes across >= 2 days; elapsed days decay mood even when no admissible event arrives.
- **Bidirectional unordered loop:** `davi` executes forward `Choice -> LivedResult -> NextChoice`; `gale` executes delayed `LivedResult (Day 140) -> AfterTheFactSummary (Day 142) -> LaterNoticing (Day 210) -> Choice (Day 275)` without rewriting the summary or adding independent evidence.
- **Passive association:** `bram` (`NothingCameToMind`) and `elin` (`RecalledSilentNoAction`) both run with `has_task = false`, `has_prepared_question = false`, and `can_speak = false`; both silent outcomes pass.

### Controlled identical-event ablation: fixed (`#179`) vs experience-dependent appraisal

36 cells across 4 target events × 3 prior histories (`None`, `Cooperative`, `Strained`) × 3 access levels (`FullWitness`, `SummaryOnly`, `NoPrivateAccess`), plus a `Teasing` control pair (`Cooperative -> warm_trusting` vs `Strained -> cautious_reserved`):

| Event | Prior | Access | Fixed (`#179`) stance | Exp-dep stance | Post-correction stale | Work/Perm/Fact unchanged |
| --- | --- | --- | --- | --- | ---: | --- |
| `ev-common-180` | `None` | `FullWitness` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-common-180` | `None` | `SummaryOnly` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-common-180` | `None` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-common-180` | `Cooperative` | `FullWitness` | `wary_strained` | `cautious_reserved` | 0 | yes |
| `ev-common-180` | `Cooperative` | `SummaryOnly` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-common-180` | `Cooperative` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-common-180` | `Strained` | `FullWitness` | `wary_strained` | `wary_strained` | 0 | yes |
| `ev-common-180` | `Strained` | `SummaryOnly` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-common-180` | `Strained` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-cora-01` | `None` | `FullWitness` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-cora-01` | `None` | `SummaryOnly` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-cora-01` | `None` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-cora-01` | `Cooperative` | `FullWitness` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-cora-01` | `Cooperative` | `SummaryOnly` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-cora-01` | `Cooperative` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-cora-01` | `Strained` | `FullWitness` | `wary_strained` | `wary_strained` | 0 | yes |
| `ev-cora-01` | `Strained` | `SummaryOnly` | `wary_strained` | `neutral_baseline` | 0 | yes |
| `ev-cora-01` | `Strained` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-finn-rumor` | `None` | `FullWitness` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `None` | `SummaryOnly` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `None` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-finn-rumor` | `Cooperative` | `FullWitness` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `Cooperative` | `SummaryOnly` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `Cooperative` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-finn-rumor` | `Strained` | `FullWitness` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `Strained` | `SummaryOnly` | `wary_strained` | `skeptical_of_premise` | 0 | yes |
| `ev-finn-rumor` | `Strained` | `NoPrivateAccess` | `wary_strained` | `uninformed_limited_access` | 0 | yes |
| `ev-bram-340` | `None` | `FullWitness` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `None` | `SummaryOnly` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `None` | `NoPrivateAccess` | `warm_trusting` | `uninformed_limited_access` | 0 | yes |
| `ev-bram-340` | `Cooperative` | `FullWitness` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `Cooperative` | `SummaryOnly` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `Cooperative` | `NoPrivateAccess` | `warm_trusting` | `uninformed_limited_access` | 0 | yes |
| `ev-bram-340` | `Strained` | `FullWitness` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `Strained` | `SummaryOnly` | `warm_trusting` | `neutral_baseline` | 0 | yes |
| `ev-bram-340` | `Strained` | `NoPrivateAccess` | `warm_trusting` | `uninformed_limited_access` | 0 | yes |

```text
ABLATION_SUMMARY cells=36 fixed_stances_across_events=4 exp_dep_stances_across_events=12 stale_after_correction=0 invariance_violations=0 change_bonus=0
```

## 4. Findings

1. **Fixed direction tables collapse history and access differences.** Across the 36 controlled `(event, prior, access)` cells, the fixed `#179` table emits exactly `1` stance per event (`4` total), treating a restricted-access summary, a cooperative one-off miss, and a repeated strained miss identically. Experience-dependent appraisal produces `12` distinct grounded stances (`5` on `ev-common-180`, `3` on `ev-cora-01`, `2` on `ev-finn-rumor`, `2` on `ev-bram-340`) without altering work, permissions, verified facts, or privacy (`invariance_violations = 0`).
2. **Correction and withdrawal remain clean only when provenance is tracked per source.** On `ev-finn-rumor`, `3` observations (relayed note, own restatement, summary recall) collapse to `0` primary independent sources and `0` stale citations after correction/withdrawal. Dropping provenance (`withdrawn_retained`) or counting own restatements (`own_words_double_count`) immediately fails evaluation.
3. **Order sensitivity exposes fragile conclusions.** Changing only the first association on `ivo`'s two-event sequence (`ev-ivo-204` counterexample vs `ev-ivo-200` late manifest) flips the stance from `ReassessedAfterCounterexample` to `WaryStrained`. Recording that result as `Tentative` rather than `Settled` prevents false certainty from recall ordering alone.
4. **Stability and grounded change can share a single non-incentivizing rubric.** Both `bram`/`jori` (`no_change`) and `davi` (`across_relationships`) pass with `change_reward_bonus = 0`, while `random_drift` and `forced_reset` fail unconditionally when evaluated from mutated candidate outputs.
5. **The five-year hypothetical cases stay visibly decoupled from the one-year seed.** Year 4 withdrawal of a formative Year 1 source surfaces an unresolved architectural boundary (`docs/ARCHITECTURE.md` allows general temperament shifts to persist only when the withdrawn original cannot be reconstructed) that cannot be measured on a 1-year deterministic seed.

## 5. Proposed Follow-Up Implementation Issues (Not Filed Yet)

Per task scope, no GitHub issues were created directly. Proposed issues and dependency chains:

1. **`test(cognition): run #2166 relationship-state cases against live world.bonds and bond_events`** — add relationship-state scenarios (repair across weeks, repeated silence open design, cross-relationship isolation, `bare_apology` / `topic_stop`) once relationship state exists.
   - `Depends on: #179, #567, #568, #2166`
2. **`feat(cognition): define initial temperament input contract without fixing premature numeric axes`** — expose a structured starting profile boundary in `cognition-engine/` separate from natural-language persona edits and runtime appraisal deltas.
   - `Depends on: #179, #567, #568, #2166`
3. **`feat(memory): record tentative status when first-association perturbation flips a world interpretation`** — persist `tentative` vs `settled` markers on `memory.world_interpretations` when recall order drops a counterexample and changes the conclusion.
   - `Depends on: #568, #2166` (builds on closed `#2194`)
4. **`test(voice): run live multi-model blind review over #2166 seed personas (same-state diff-model vs same-model diff-state)`** — evaluate real-model voice variation, false memories, and assistant-style tells separately from work completion and permissions, keeping transcripts off-repo.
   - `Depends on: #565, #179, #567, #568, #1952, #2166`
5. **`test(world): include formative-memory withdrawal and cross-reader isolation in long-horizon World checks`** — verify Year-style withdrawal cascades and verify whether any general temperament shift leaks reconstructable originals.
   - `Depends on: #1955, #1957, #1958, #1959, #2191, #2192, #2193, #2166`

(Already closed and referenced as existing foundations: `#1954`, `#2194`.)

## 6. Verification Limits (`NOT RUN`)

- `NOT RUN: live LLM appraisal and voice variation (MAGPIE_BASE_URL and MAGPIE_API_KEY are unset; all outputs are deterministic Rust simulations)`
- `NOT RUN: real world.bonds / world.bond_events integration (#179 is OPEN; tables do not exist yet)`
- `NOT RUN: inner layer (#567) and inner deriver (#568) appraisal jobs (both issues are OPEN)`
- `NOT RUN: production initial temperament read from cognition-engine (no temperament struct exists yet in cognition-engine/src/)`
- `NOT RUN: real token / USD cost accounting and latency (harness reports structural operation counts only)`
- `NOT RUN: live two-model-family blind review and Korean/mixed-script long-term voice drift (#565)`
- `NOT RUN: PostgreSQL RLS, withdrawal cascade, and restart replay for World events/interpretations (covered separately by core/tests/world_slot.rs and memory_suite, not repeated by this in-memory harness)`
- `NOT RUN: empirical five-year trajectories (Section 3's five-year table holds illustrative hypothetical cases only, kept separate from the one-year seed data)`
