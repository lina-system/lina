# The work record

Shared across all agents (`work.*` tables carry no agent RLS; `crates/lina-core/src/work.rs`). Every state transition takes the events advisory lock and appends `{source: "work", kind, id}` to `memory.events`.

## Tables & views

| Table / View | Purpose |
| --- | --- |
| `work.machines` | Joined runners (`name`, `keeper`, SHA-256 join code/token, `facts`, `failing`, `removed_at`) |
| `work.goals`, `work.goal_titles` | Goals (`purpose`, `area`, `direction`, `open\|stopped\|done`, `task_id` for linked goals, title history) |
| `work.tasks` | Planned tasks (`n`, `purpose`, `done_when`, `code\|other`, `repo`, `brief`, `after`, `doer`, `needs`, `skills`, `secrets`, `planned\|done\|dropped`) |
| `work.runs` | Attempts (`queued\|running\|checking\|unverified\|proven\|accepted\|rejected\|cancelled`, unique live index, `line`, `gpu`) |
| `work.artifacts` | Task outputs (`name`, `sha256`, `size`, `repo`, `commit`, `accepted_at`, `large`) |
| `work.todos` | Person/agent to-dos (`what`, `why`, `options`, `recommend`, `opened_by`, `judgement`, `shown_at`, `once_key`, `same_as`, `answer`, `note`, `answer_source`) |
| `work.decisions`, `work.corrections`, `work.retros` | Goal decisions (`person\|agent\|default`, tier `1..3`, `why`, `data`), corrections, and completion retros |
| `work.secret_uses`, `work.connections` | Audit trail of vault item reads/writes (no values/hashes) and last vault check per item |
| `work.routines`, `work.fires`, `work.notices`, `work.machine_asks`, `work.run_notes`, `work.pairings`, `work.area_repos` | Scheduled prompts/core jobs, notices, machine restart/sign-in asks, live run notes, paired devices, persistent areas |
| `work.goal_stand` | Live goal state (`done\|stopped\|not_started\|stuck\|running\|waiting`, `detail`, `waits`) |
| `work.items` | Unified `goal`/`task`/`todo` rows served by `GET /api/lina/work/items` |
| `work.agents` | Live non-deleted agents (`id`, `name`, `specialty`, `last_message_at`, `model`, `effort`) |

## Items, to-dos & decisions

- **Web writes**: `POST /work/items` (adds `opened_by = person`), `POST /work/items/{id}/answer` (`{option}`, `{text}`, or `{rest: "as_recommended"}` skipping judgements), `POST /work/items/{id}/reopen` (`ended_by = person` only). Empty `todo.endable` ticks work on own to-dos or choiceless non-judgement agent to-dos outside open goals.
- **Agent writes**: `todo_open` deduplicates matching choice sets via `same_as` groups and updates unclosed same-task `what` to-dos in place; `todo_close` requires `source` (`this_turn`, `earlier`, `evidence` — `this_turn` required for judgements).
- **Decisions**: goal-linked to-do answers and `plan.decided` append immutable `work.decisions` rows; ending a goal opens `keep`/`change` judgement to-dos (`once_key = decision:<id>`) for tier-3 agent decisions (`goal.md`).
- **Areas**: lowercase repo slugs excluding `inbox` and `brain` (`400 invalid_area`); persisted in `work.area_repos`.

## A task's secrets

`work.tasks.secrets` validates `env` (`[A-Z0-9_]+`), forbids subagents/handed parts, verifies vault titles at `plan` time without reading values, re-reads at runner claim, and logs rows to `work.secret_uses`.

## The record of secret uses & connections

Every vault `use`/`add`/`change`/`archive`/`delete`/`share` writes `work.secret_uses` (titles/ids/labels only); `terminal`/`claim` record per-item health in `work.connections` (`GET /connections`).
