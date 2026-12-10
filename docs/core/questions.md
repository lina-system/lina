# Questions

Non-blocking tool prompts (`clarify` and `ask` policy approvals) convert into open `goals.todos` cards (`once_key = question:<conv>:<approval|clarify>:<sha256>`) anchored to the asking turn (`native.asked_in`) so turns settle without blocking.

## The card & answer

- `clarify` stores options (`<= 4`), optional `recommend`, and `judgement` flag (`tools.md#clarify`). Policy approvals set `approve`/`reject`, masked summary, `judgement: true`, empty `recommend`, plus structured `goals.todos.approval` (`target`, `code`, `data` per `0200_todo_approval.sql`).
- Answering via `POST /goals/items/{id}/answer` closes the to-do (`rest: as_recommended` refuses judgements) and queues an owner turn carrying `native.answers`. `approve` writes a persistent single-use `permissions.call_grants` entry (`ssh` approvals also grant the host's matching danger rule for that conversation).
- Stopping the asking turn resolves its open questions (`ended_by = core`) and notifies the model on the next turn. A normal talk message opens a turn that closes open clarify cards (never secret cards) with that text.

## In the history

Talk history reads emit `clarify` / `approval` entries after the calling assistant message with `target`, `code`, `data`, `options`, `recommend`, and `state` (`answered|open|unanswered`).

### A secret answer

`skill_view` asks unset `required_environment_variables` via secret cards (`Secret` values never persisted to DB/logs/history; min 8 chars -> `400 secret_too_short`; stored only in conversation in-memory shell `env`, cleared on restart; `Skip` opts out until `ask` requests it or restart).
