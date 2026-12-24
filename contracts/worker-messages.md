# Messages to a running worker

> Related: [Shared contracts](README.md) · [Notes to a running worker](../docs/core/goals.md#notes-to-a-running-worker)

This page states the rules for a message to a worker that is already running, and says which of them the product keeps today. It adds no field and changes no behavior. The API files define the fields. The rules follow the message rules of FAP, which lina#1658 named only as a design reference.

## Existing fields

| Path | Fields | Defined in |
| --- | --- | --- |
| The core hands a note to a node | `notes`: `run`, `words`, `note_id`; for a person's answer also `answer` and `answered` | [platform-node.yaml](openapi/platform-node.yaml) |
| The node reports what happened to a note | a text activity `run_note:<note_id>` with an outcome: `taken`, `queued` or `refused`; the core itself records `not_known`, and `refused` for a note it never handed over | [platform-node.yaml](openapi/platform-node.yaml), `goals.run_notes` |
| The node reports which answers reached the tool | `read` in the run's end report | [platform-node.yaml](openapi/platform-node.yaml) |
| The core receives a request, before any worker runs | `IntakeRequest`: `request_key`, `source`, `sender` | [platform.yaml](openapi/platform.yaml) |

## Rules

| Rule | Kept today |
| --- | --- |
| [Sender](#sender) | Partly |
| [Key](#key) | Requests yes, notes not yet |
| [Target](#target) | Notes yes, requests not yet |
| [Ended task](#ended-task) | Partly |
| [States](#states) | Partly |
| [Cancel](#cancel) | Not yet |

### Sender

Each message names who sent it.

- **Requests, partly:** `source` is required and says whether the owner, an agent or an outside party sent the request. `sender` names the party, but the schema does not require it.
- **Notes, not yet:** `notes` has no sender field. The goal session (`core/src/adapters/tools/run_note.rs`) and the core's own reminder to a silent run (`core/src/goals/stall.rs`) leave notes the same way, so the fields do not tell a worker which of them wrote. For a person's answer, `answered` says who gave it.

### Key

A resend carries the same key, and each new request has a key of its own.

- **Requests, yes:** a second request with the same `request_key` gets the first decision back with `deduplicated: true` and starts nothing new (`core/src/application/intake.rs`).
- **Notes, not yet:** `run_note` makes a new `note_id` on every call, so a resend cannot carry the same key and the worker can get the same words twice.

### Target

A message names the task it is for.

- **Notes, yes:** the goal session names the task. The core stores the note for that task's running run, and `run` names it to the node.
- **Requests, not yet:** `IntakeRequest` has `agent`, `thread_key` and `reply_to`, but no field for a task. The core chooses where the request goes and returns that in `route` and `target_id`.

### Ended task

A message to a task that has ended is refused and returned to its sender. It is never passed to another run.

- **Refused, yes:** `run_note` refuses a task without a running run. If the run ends before the note is handed over, the note becomes `refused`. A note belongs to one run, so a later attempt does not get it.
- **Returned, partly:** the caller gets a refusal at once when no run is running. A note refused later only shows its `note_id` and outcome in the task's run details, where the goal session has to look for it.

### States

Received, read and finished are three separate states, and none implies the next.

- **Received, yes for LINA's own worker:** `taken` means the words joined the current turn, and `queued` means they wait for the next one. Neither says that the worker followed them. A tool that cannot acknowledge a note ends with `not_known`, which means only that nobody can say whether the note arrived.
- **Read, not yet:** no field says that the model read a note. Despite its name, `read` in the end report says that the note with a person's answer was written to the tool's input, so it means received.
- **Finished, not yet for a note:** a run's result says how the run ended, not whether a note was acted on.

### Cancel

The sender cancels a message by its key and is told which of these happened:

- **Not handed over yet:** the message is cancelled and the worker never gets it.
- **Already handed over:** it is too late to cancel. The message stays as it is, and a correction is a new message with a key of its own.
- **Task ended:** there is nothing left to cancel, and the sender gets the message's last state.

Cancelling a message does not stop the task. Stopping the task is a separate act.

- **Not yet:** neither a note nor an `IntakeRequest` can be cancelled by its key. Words that take a request back are a new request. Stopping a run closes its open notes as `refused` or `not_known`, but that ends the work too.

## External agents

This page does not promise that a running omo can be steered or continued. lina#1821 covers supervision of external runs and tests both.
