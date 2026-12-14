# Routine results

> Architecture: [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

A scheduled check and a run started from the automation controls use the same routine tools. Each tool reports on the current run. The core supplies the agent, conversation, and turn. The first failure report wins, and a quiet request never replaces a failure.

| Tool | When to call it | What the person sees |
| --- | --- | --- |
| `routine_no_update {}` | The check finished and has nothing to report. | The conversation and its unread mark stay unchanged, even if the model adds a sentence, the run fails, or the turn is stopped, cut off, or fails afterwards. When the turn ends, the run appears as `quiet` in the automation history only if every other call of the turn returned a result that did not fail. Otherwise it appears as `failed`, and the reason names the first call that failed or had no result. |
| `routine_report_failure {"reason":"The source timed out."}` | The check could not finish. Give a short explanation without private values. | The history shows `failed` and the reason, even when the engine finishes normally or the run asked to finish quietly. A reply remains visible unless the run asked to finish quietly. |

A routine that has news can reply as usual. A person who writes during the check gets a separate turn. A routine's reply does not answer the person's earlier messages: a message that no reply followed is carried by the person's next turn. A quiet request leaves approval requests in place. Work one agent returns to another stays in the linked goal. The agent responsible for the main goal can still report its result.

## Monitors

To check a condition on a schedule, pass `condition` to `routine_set` along with the schedule and the action in `prompt`. The agent checks the condition at each scheduled time and on a manual run. It performs the action if the condition holds, reports `quiet` if it does not and reports `failed` if it cannot check. The agent page shows the condition and the next check time. The action stays private.

The scheduler stores the single-line condition in a versioned header of the routine prompt. An update that omits `condition` keeps it. An empty condition turns the monitor back into a routine. Both changes keep the same ID and fire history.

## Run history

`GET /agents/{agent}/automations` returns the ten most recent runs of each routine in `fires`. Each entry keeps `slot`, `missed`, `turn`, and `at`. A reported result adds `outcome`. Only `failed` adds `reason`. An older run or a run without a report omits both fields. A missing result does not establish success.

The scheduler keeps these results in `public.fires`. The engine records whether the turn itself finished, failed, or stopped separately. An engine failure can leave a partial reply in the execution record. That text does not count as a new message.
