# Routine results

> Architecture: [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

A scheduled check and a run started from the automation controls use the same routine tools. Each tool reports on the current run. The core supplies the agent, conversation, and turn. The first valid report wins.

| Tool | When to call it | What the person sees |
| --- | --- | --- |
| `routine_no_update {}` | The check finished and has nothing to report. | The run appears as `quiet` in the automation history. The conversation and its unread mark stay unchanged, even if the model adds a sentence or the turn is stopped, cut off, or fails afterwards. |
| `routine_report_failure {"reason":"The source timed out."}` | The check could not finish. Give a short explanation without private values. | The history shows `failed` and the reason, even when the engine finishes normally. A reply remains visible. |

A routine that has news can reply as usual. A person who writes during the check gets a separate turn. A routine's reply does not answer the person's earlier messages: a message that no reply followed is carried by the person's next turn. A quiet report leaves approval requests in place. Work one agent returns to another stays in the linked goal. The agent responsible for the main goal can still report its result.

## Run history

`GET /agents/{agent}/automations` returns the ten most recent runs of each routine in `fires`. Each entry keeps `slot`, `missed`, `turn`, and `at`. A reported result adds `outcome`. Only `failed` adds `reason`. An older run or a run without a report omits both fields. A missing result does not establish success.

The scheduler keeps these results in `public.fires`. The engine records whether the turn itself finished, failed, or stopped separately. An engine failure can leave a partial reply in the execution record. That text does not count as a new message.
