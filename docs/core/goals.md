# The goals record

Shared across all agents (`goals.*` tables carry no agent RLS; `crates/lina-core/src/goals.rs`). Every state transition takes the events advisory lock and appends `{source: "work", kind, id}` to `public.events`.

## Tables & views

| Table / View | Purpose |
| --- | --- |
| `goals.machines` | Joined runners (`name`, `keeper`, SHA-256 join code/token, `facts`, `failing`, `removed_at`) |
| `goals.goals`, `goals.goal_titles` | Goals (`purpose`, `area`, `direction`, `open\|stopped\|done`, `task_id` for linked goals, title history) |
| `goals.tasks` | Planned tasks (`n`, `purpose`, `done_when`, `code\|other`, `repo`, `brief`, `after`, `doer`, `needs`, `skills`, `secrets`, `planned\|done\|dropped`) |
| `goals.runs` | Attempts (`queued\|running\|checking\|unverified\|proven\|accepted\|rejected\|cancelled`, unique live index, `line`, `gpu`) |
| `goals.artifacts` | Task outputs (`name`, `sha256`, `size`, `repo`, `commit`, `accepted_at`, `large`) |
| `goals.todos` | Person/agent to-dos (`what`, `why`, `options`, `recommend`, `opened_by`, `judgement`, `shown_at`, `once_key`, `same_as`, `answer`, `note`, `answer_source`) |
| `goals.decisions`, `goals.retros` | Goal decisions (`person\|agent\|default`, tier `1..3`, `why`, `data`) and completion retros |
| `permissions.secret_uses`, `permissions.connections` | Audit trail of vault item reads/writes (no values/hashes) and last vault check per item |
| `goals.routines`, `goals.fires`, `talk.notices`, `goals.machine_asks`, `goals.run_notes`, `permissions.pairings`, `goals.area_repos` | Scheduled prompts/core jobs, notices, machine restart/sign-in asks, live run notes, paired devices, persistent areas |
| `goals.goal_stand` | Live goal state (`done\|stopped\|not_started\|stuck\|running\|waiting`, `detail`, `waits`) |
| `goals.items` | Unified `goal`/`task`/`todo` rows served by `GET /api/lina/work/items` |
| `world.agent_list` | Live non-deleted agents (`id`, `name`, `specialty`, `last_message_at`, `model`, `effort`) |

## Items, to-dos & decisions

- **Web writes**: `POST /work/items` (adds `opened_by = person`), `POST /work/items/{id}/answer` (`{option}`, `{text}`, or `{rest: "as_recommended"}` skipping judgements), `POST /work/items/{id}/reopen` (`ended_by = person` only). Empty `todo.endable` ticks work on own to-dos or choiceless non-judgement agent to-dos outside open goals.
- **Agent writes**: `todo_open` deduplicates matching choice sets via `same_as` groups and updates unclosed same-task `what` to-dos in place; `todo_close` requires `source` (`this_turn`, `earlier`, `evidence` — `this_turn` required for judgements).
- **Decisions**: goal-linked to-do answers and `plan.decided` append immutable `goals.decisions` rows; ending a goal opens `keep`/`change` judgement to-dos (`once_key = decision:<id>`) for tier-3 agent decisions (`goal.md`).
- **Areas**: lowercase repo slugs excluding `inbox` and `brain` (`400 invalid_area`); persisted in `goals.area_repos`.

## A task's secrets

`goals.tasks.secrets` validates `env` (`[A-Z0-9_]+`), forbids subagents/handed parts, verifies vault titles at `plan` time without reading values, re-reads at runner claim, and logs rows to `permissions.secret_uses`.

## The record of secret uses & connections

Every vault `use`/`add`/`change`/`archive`/`delete`/`share` writes `permissions.secret_uses` (titles/ids/labels only); `terminal`/`claim` record per-item health in `permissions.connections` (`GET /connections`).
