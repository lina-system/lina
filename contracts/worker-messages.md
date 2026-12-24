# Messages to a running worker

> Related: [Shared contracts](README.md) · [Notes to a running worker](../docs/core/goals.md#notes-to-a-running-worker)

This page states the rules for a message to a worker that is already running, and says which of them the product keeps today. It adds no field and changes no behavior. The API files define the fields. These rules follow the message rules of FAP. This replaces the sentence in lina#1658 that called FAP a design reference only.

## Existing fields

| Path | Fields | Defined in |
| --- | --- | --- |
| The core hands a note to a node | `notes`: `run`, `words`, `note_id`; for a person's answer also `answer` and `answered` | [platform-node.yaml](openapi/platform-node.yaml) |
| The node reports what happened to a note | a text activity `run_note:<note_id>` with an outcome: `taken`, `queued` or `refused`; the core itself records `not_known`, and `refused` for a note it never handed over | [platform-node.yaml](openapi/platform-node.yaml), `goals.run_notes` |
| The node reports which answers reached the tool | `read` in the run's end report | [platform-node.yaml](openapi/platform-node.yaml) |
| The core receives a request, before any worker runs | `IntakeRequest`: `request_key`, `source`, `sender`; for an outside party `outside.who` | [platform.yaml](openapi/platform.yaml) |

## Rules

| Rule | Kept today |
| --- | --- |
| [Sender](#sender) | Partly |
| [Key](#key) | Requests yes, notes partly |
| [Target](#target) | Notes yes, requests not yet |
| [Ended task](#ended-task) | Partly |
| [States](#states) | Partly |
| [Cancel](#cancel) | Not yet |

### Sender

Each message names who sent it.

- **Requests, partly:** `source` is required and says whether the owner, an agent or an outside party sent the request. For an owner or an agent, `sender` names the party, but the schema does not require it. For an outside party, the core uses `outside.who` instead.
- **Notes, not yet:** `notes` has no sender field. The goal session (`core/src/adapters/tools/run_note.rs`) and the core's own reminder to a silent run (`core/src/goals/stall.rs`) leave notes the same way, so the fields do not tell a worker which of them wrote. For a person's answer, `answered` says who gave it.

### Key

A resend carries the same key, and each new request has a key of its own.

- **Requests, yes:** a second request with the same `request_key` gets the first decision back with `deduplicated: true` and starts nothing new (`core/src/application/intake.rs`).
- **Notes, partly:** `run_note` makes a new `note_id` on every call, so a resend cannot carry the same key and the worker can get the same words twice. A person's answer has a stable key: `answer` is the same for the same version of the answer.

### Target

A message names the task it is for.

- **Notes, yes:** the goal session names the task. The core stores the note for that task's running run, and `run` names it to the node.
- **Requests, not yet:** `IntakeRequest` has no field for a task. A request can point to an open goal through `thread_key`. A request from the owner or an agent can also point to a goal or a to-do through `reply_to` or an ID in its text. Otherwise the core chooses where it goes. The response names the result in `route` and `target_id`.

### Ended task

A message to a task that has ended is refused and returned to its sender. A note written for one run is never passed to another run. A person's answer belongs to the task, not to one run, so the task's next run gets it ([The person's answers and the runs they reach](../docs/core/goals.md#the-persons-answers-and-the-runs-they-reach)).

- **Refused, yes for notes from `run_note`:** the tool refuses a task without a running run, and a task whose tool cannot take notes while it runs. If the run ends or goes back to the queue before a note is handed over, the note becomes `refused`. The run does not get that note when it resumes, and neither does a later run. So `refused` does not prove that the task has ended.
- **Returned, partly:** the caller gets a refusal at once when no run is running. A note refused later only shows its `note_id` and outcome in the task's run details, where the goal session has to look for it.
- **Requests, partly:** an agent's reply to a question from a goal session is refused with an error if that goal is no longer open (`core/src/application/intake/exchange.rs`). For other requests, the core does not check whether a goal named by ID has ended (`core/src/application/intake.rs`). An owner's request that names one is still delivered to that goal's session. An agent's request can be delivered there only if the agent it is addressed to owns the goal; if not, no session gets it and its delivery record says `filed`. If the two agents have passed their round-trip limit, no session gets it either and the record says `held`. An ID in an outside party's text is ignored. The thread of an ended goal no longer leads a request to that goal, so the other rules decide where it goes. None of these other requests is returned to its sender because the goal ended.

### States

Received, read and finished are three separate states, and none implies the next.

- **Received, yes for LINA's own worker:** `taken` means the words joined the current turn, and `queued` means they wait for the next one. Neither says that the worker followed them. A tool that cannot acknowledge a note ends with `not_known`, which means only that nobody can say whether the note arrived.
- **Read, not yet:** no field says that the model read a note. Despite its name, `read` in the end report says that the note with a person's answer was written to the tool's input, so it means received.
- **Finished, not yet for a note:** a run's result says how the run ended, not whether a note was acted on.
- **Requests, partly:** a message from one agent to another has a delivery record with `delivered_at`, `read_at` and `answered_at` (`core/src/application/intake/delivery.rs`). `read_at` is set when the turn that carries the message starts, or when the message joins a running turn. It does not show that the model read it. `IntakeDecision` returns none of these times.

### Cancel

**Proposal:** lina#2575 asks for a cancel rule but does not set its details. The details below may change before this is built.

The sender cancels a note by its `note_id` or a request by its `request_key`. A request counts as handed over once a turn that carries it has started, or once it has opened work such as a goal or a to-do. The sender is told which of these happened:

- **Not handed over yet:** the message is cancelled and the worker never gets it.
- **Already handed over:** it is too late to cancel. The message stays as it is, and a correction is a new message with a key of its own.
- **Task ended:** there is nothing left to cancel, and the sender gets the message's last state.

Cancelling a message does not stop the task. Stopping the task is a separate act.

- **Not yet:** neither a note nor an `IntakeRequest` can be cancelled by its key. Words that take a request back are a new request. Stopping a run closes its open notes as `refused` or `not_known`, but that ends the work too. Two related actions use other IDs: `lina-core consult cancel` closes a question to another agent by its consultation ID, and `/agents/{agent}/talk/stop` stops the pending reply to a chat message by its `message_id`. Neither takes a `request_key`.

## External agents

This page does not promise that a running omo can be steered or continued. lina#1821 covers supervision of external runs and tests both.
