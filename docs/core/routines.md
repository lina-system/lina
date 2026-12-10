# Routines

`lina-core routine set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>] [--state on|off]` creates or updates a routine in the agent's app conversation (`work.routines`, `LINA_STORE_DSN`).

`lina-core serve` ticks every `10s`: in one transaction per due `on` routine, advances `next_due` past now, records one fire in `work.fires` (`missed` counts skipped slots), and queues a turn prefixed `[LINA routine]` with speaker `gateway`. Interrupted turns stay `on` for the next slot.

## Automations

All five routes require the session token; the four mutations require the owner-device gate (`unknown_agent`, `unknown_automation`).
- `GET /agents/{agent}/automations` — returns routines (`id`, `kind: "routine"`, `name`, `when`, `state`, `next_run`, last 10 `fires`).
- `POST .../{id}/pause` | `resume` | `run` — toggles state (`resume` skips past slots) or queues an immediate turn (`run`).
- `DELETE .../{id}` — marks `removed` (`204`, retains historical `fires`, emits `work` `routine` event).

## Core jobs

Built-in core rows (`0173_nightly_batch.sql`, `job` column, no keeper/conversation/fire rows or missed retries):
- `keep`: `*/5 * * * *` `UTC` — runs [`lina-core keep`](keep.md) on `serve --spool`.
- `nightly`: `0 3 * * *` `UTC` — wakes [the nightly batch](refine.md#the-nightly-batch).
