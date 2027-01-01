# Multi-step goals

> Documentation map: [Core domains](../README.md#core)

[Design notes](README.md) · [Goals](../core/goals.md#when-a-step-starts-and-what-a-retry-uses) · [Issue #675](https://github.com/lina-system/lina/issues/675)

A goal is the multi-step run, a task is a step, and a run is one attempt at a step. There is no second workflow model. This note follows the rules under [Authority and recovery](../README.md#authority-and-recovery): PostgreSQL holds what is needed to go on, one core at a time holds the [exclusive core lock](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#shared-core-platform), and a restart alone never repeats a send or a change.

## Invariant

1. **A run names its plan.** Each plan change that adds or drops a step saves the whole step graph as a new row of `goals.plan_versions`, in the same transaction. The application can add versions and cannot change them. A run records the version it was queued under. A plan change never edits a saved step: a changed step is a new task that names the old one in `replaces`. Dropping a step cancels its queued or running attempt.
2. **One rule starts a step.** `goals.step_ready` decides whether a step starts, and `goals.step_blocks` says what in the plan holds it. The driver, the to-do hold rule and the goal's card ask them. Every path that queues a run asks `goals.step_blocks`, and `goals.run_blocks` is asked again before a queued run is given to a node.
3. **A restart repeats nothing uncertain.** The driver works on one goal at a time under the event lock, at startup, on events and on a timer. It reads the ready steps from the store, so a new core goes on where a killed one stopped. An outward act whose outcome is unknown is not sent again. The steps after it wait until a receiver check or the person settles it, and after "do it again" until a later attempt has done it.
4. **A retry uses the current plan.** It runs the newest task in the step's replacement chain. A removed step, or one whose kind changed after work had started, does not run. The goal's card names it with the reason, and the steps that do not depend on it go on.
5. **A step keeps the input it was given.** When an earlier step finishes, `goals.step_inputs` records which run's files the waiting step takes. A retry that the goal session or the person asks for moves to the current one, and an automatic retry does not. `goals.run_inputs` keeps the files of each attempt with their SHA-256. The application can add these rows and cannot change them.
6. **An output is checked, not believed.** A step can declare typed fields, which the core reads from `outputs.json`. A later step can start on a condition over one of them, evaluated in the store with no model call. Once a correction voided the result it was read from and another one stands for it, the condition is judged again on that one. A step that names an earlier result in `uses` must repeat the value, or the SHA-256 of the file, that its run was given. The order of the steps and the word of the worker are no proof.

### Owner decisions

The owner decided these three rules on 2026-12-28. The [design map](../DESIGN-MAP.md) has a card for each. The first two are worked out at each read and store nothing.

| Question | Decision | Rejected | In the code |
| --- | --- | --- | --- |
| What does a step skipped by a false condition mean? | It counts as finished for the goal, and the steps that depend on it are skipped too. The goal can then end as done. | The steps after it run anyway, or the goal stays open until someone drops it. | This is what `goals.step_skipped` does. |
| What stops after a failed sign-in, a missing permission or a missing program? | Only the steps that need the lost access wait, and the others go on. After a failed sign-in that includes every step on the same tool. The wait is never silent: [the person is asked](#asking-for-lost-access). | The rule of lina#2000: a goal linked to an owner request stops as a whole, and any other goal holds nothing. | `core/src/goals/access.rs` holds the steps. The request to the person is not confirmed. |
| What may a part handed to another agent do? | It returns typed outputs, and a later step can start on a condition over them with no checking step between. | It only makes later steps wait, and a step that uses its result needs a checking step with a typed verdict. This was the earlier default. | **Not built.** `core/src/goals/steps.rs` still follows the earlier default. |

The core checks the fields and types of what another agent returns, as it does for any step. A well-formed value is still no proof that the goal's result is right, so [completion](../decisions/0003-conversation-opens-goals.md) keeps its own evidence.

### Asking for lost access

When a sign-in fails or a permission is missing, the core must ask the person to sign in or to settle the permission, and notify them. Once that is done, the steps that waited go on.

Today the goal's card names the failed step, the held steps and the reason. A goal linked to an owner request is also listed under `needs_me` while no run is under way ([Lost access](../core/goals.md#lost-access)). The code in `access.rs` and the request ledger opens no question and sends no notification for this. A held step goes on when a retry of the failed step ends another way, when that step is dropped or when the goal is resumed.

Before this counts as built, tests on a running core must show that:

- one failed sign-in or missing permission reaches the person as one request and one notification, also while independent steps still run and for a goal with no linked request;
- the held steps start after the person has settled it, and no step that already finished runs again.

### Limits

- The core knows a use only when the plan declares it. A repeated value or hash shows which version the step had, not that the result made from it is right.
- Until handed parts return typed outputs, a checking step sees the closing line of the other agent's goal, not its files. The core trusts the verdict its worker writes.
- Runs from before the migration name version 1 when their step was still in the plan, and otherwise no version. Steps planned before `uses` existed run as before and are not compared.
- `goal.waits[].why` carries the reason a step is held or skipped. No screen shows it yet (lina#1668).

## Forcing failure

[Issue #675](https://github.com/lina-system/lina/issues/675) asked for steps that neither stall in silence nor go on from a stale copy. Before it, the start rule compared only the task numbers in `after` with the finished tasks:

- **Silent stall.** A step after a dropped task never started, even when another task had replaced that one. The goal's card did not list the waiting step or say why.
- **Stale input.** When a correction replaced a finished step, the steps after it still started, on the files of the old one. No row said which files an attempt was given, or which plan it came from.
- **Uncertain write.** The rule did not look at outward acts, so a step could start after one whose write nobody had confirmed.
- **Unchecked use.** Nothing compared a result with the earlier one it was meant to use.

## Proof

These tests [cannot run yet](../development/not-running-yet.md). They return with the new core, and cover the code as it is, not the two parts above that are missing.

The tests start their own PostgreSQL container. Set `LINA_AGENT_RUNTIME` to a [built `lina-agent-runtime`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md), and build the node first:

```sh
cargo build --locked --bin lina-node --features lina-node/test-tools --bin lina-telegram
cargo test --locked -p lina-core --features engine --test goals_suite -- multi_step::
cargo test --locked -p lina-core --features engine --test goal_suite -- multi_step::
cargo test --locked -p lina-core --features engine --test node_suite -- a_write_whose_reply_was_lost
cargo test --locked -p lina-core --features engine --test todo_suite -- a_removed_step_whose a_queued_run_whose
cargo test --locked -p lina-core --features engine --test memory_suite -- the_multi_step_migration
```

`goal_suite` kills a real core between steps and checks that each ready step starts once. `node_suite` loses the reply to an accepted write and checks that the receiver records one write while the next step waits. `todo_suite` removes a step and withdraws its vault item. `memory_suite` upgrades a store that holds a queued run.
