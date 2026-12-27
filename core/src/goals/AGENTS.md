# Goals

The work record: goals, tasks, runs, to-dos, decisions and outward acts, plus the driver that wakes goal sessions and checks results. Read the [core guide](../../AGENTS.md) first, then the [goals page](../../../docs/core/goals.md) for the behaviour you change.

The module root is `core/src/goals.rs`. It holds the shared writer helpers and the re-exports.

## STRUCTURE

| Folder | Holds |
| --- | --- |
| `activity/` | Masking of a run's activity lines |
| `check/` | The stored evidence of a typed check |
| `drift/` | Parser that turns a decision's sentence into a rule `drift.rs` can compare |
| `run/` | Node placement and the wake of a waiting node |
| `sizing/` | Capacity a node reports and what a run reserves |
| `spend/` | Budget cards, metered judgments, settlement |
| `verify/` | Verification of code runs |

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Open, pause, stop or finish a goal | `goal.rs`, `end.rs` |
| Driver rules: when a goal wakes, retries or gets stuck | `drive.rs` |
| Goal session, its digest and its notes | `session.rs`, `fit.rs` |
| Instructions the goal session's model reads | `session.md` |
| Tasks and plan changes | `plan.rs`, `handoff.rs` |
| Whether a step may start | `steps.rs`, `access.rs` |
| Run states, claims and notes to a running worker | `run.rs` |
| Verify a finished run | `verify.rs`, `check.rs`, `run_result.rs` |
| To-dos, questions and their answers | `todo.rs`, `answers.rs` |
| Acts outside LINA and their approval | `acts.rs`, `outward.rs` |
| Types the node also uses | `contract.rs` |
| Read-only views for clients | `read.rs`, `board.rs` |
| Agent tools that call this module (`plan`, `verify`, `goal_set`) | `core/src/adapters/tools/` |
| Routes for clients and nodes | `core/src/adapters/serve/`, `contracts/openapi/goals.yaml` |

## CONVENTIONS

- **The caller owns the transaction.** Writers take `&Transaction`, so a change commits together with its message and its event.
- **Lock first.** A writer calls `lock` in `core/src/goals.rs` before its first row write. This prevents deadlocks and keeps event order equal to commit order.
- **Forget lock before the events lock.** A transaction that may wake a goal first takes the memory domain's forget lock to prevent deadlocks.
- **Emit an event for a change the driver or a client must see.** Use `emit` or `event`. The driver finds changed goals through events with source `goals`.
- **Move `changed_at` with the `changed_at!` macro.** A transaction can wait for the lock, so a plain `now()` can be older than a change that is already committed.
- **Standing of many goals:** run the query through `query_standing`, which reuses the plans of the step functions.
- **Prompt homes.** Worker prompts are in `agents/prompts/workers/`. The goal session's instructions are `session.md` in this folder. See the [Psyche source snapshot](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300) for work kits and their proofs.

## ANTI-PATTERNS

- **Naming a `talk.` table, or importing any `talk` module but `crate::talk::goals`.** `scripts/ci/check_domain_boundaries.py` fails. Add what you need to `core/src/talk/goals.rs`.
- **Giving the node a type outside `contract.rs`.** The same check allows the node only that path into goals.
- **Changing the JSON shape of a contract type.** Old and new nodes run side by side during an upgrade. `core/tests/goals_contract.rs` holds recorded payloads.
- **A second rule for starting a step.** Every path asks the SQL functions `goals.step_blocks` and `goals.step_ready`. `core/tests/goals_suite/multi_step.rs` covers them.
- **Putting the person's answers in a brief.** They travel in their own claim field, and a run that has not read one is not accepted. `core/tests/goal_suite/run_answers.rs` covers it.
- **Reading a missing act report as a failure.** The act may have taken effect, so it is `outcome_unknown` and is not repeated without proof or the person's word. See `acts.rs`.
- **Growing `session.md` without cutting.** `core/tests/prompt_contract.rs` caps it at 10,000 characters, and it is close to that.
- **Showing internal references in titles or to-dos.** Tools refuse them through `internal_refs.rs`. `core/tests/goal_suite/goal_meta.rs` covers it.

## COMMANDS

Once [core tests can run again](../../../docs/development/not-running-yet.md), run from the repository root. Two test targets have similar names:

```sh
# Both targets start the node binary in some tests.
cargo build --locked --bin lina-node --features lina-node/test-tools
# Record and API rules. Needs no engine build.
cargo test --locked --package lina-core --test goals_suite
# Driver, sessions and runs. Needs the engine binary.
LINA_AGENT_RUNTIME=<absolute path to lina-agent-runtime> \
  cargo test --locked --package lina-core --features engine --test goal_suite
```

[Build the engine](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#build) before the second target. A new file in `core/tests/goal_suite/` also needs a `mod` line in `core/tests/goal_suite.rs`.
