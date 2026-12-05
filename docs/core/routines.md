# Routines

`lina-core routine set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>] [--state on|off]` creates
or changes the agent's routine `name` in the agent's app conversation, made when the agent has none. It connects
with `LINA_STORE_DSN` (the `lina_app` role), because the work module is the only writer of `work.routines`. A flag
that is not given keeps the stored value. A new routine needs `--cron` (five fields), `--zone` (an IANA name) and
`--prompt`, and is `on` unless `--state off` is given. Every set computes the next due time from now, so a resumed
routine does not fire for the slots it was off.

`lina-core serve` runs the routines' tick every 10 seconds, the first at start. Each agent's routine that is `on` and
due fires in one transaction of its keeper: the guarded move of `next_due` to the first slot after now, the fire row of
the latest due slot with the earlier due slots counted in `missed`, and the queued turn in the routine's
conversation. So downtime is caught up with one fire. Of two ticks that race, one fires; the primary key of
`work.fires` also refuses a second fire of a slot. The turn's first message is `[LINA routine]`, the time in the
agent's zone, a blank line and the prompt, with speaker `gateway`; the turn then runs in the conversation's queue as
a talk turn does. A fire whose turn a restart cut off is not run again: the turn ends `interrupted`, and the routine
stays `on` and fires at its next slot.

## Automations

The app lists an agent's automations and acts on them. Today an automation is a routine; a monitor joins the list
with lina#1905. All five routes need the token, and the four writes also pass the owner-device gate. An unknown agent
is answered `unknown_agent`, and an id that is not a live routine of that agent (a bad uuid, another agent's, a core
job, a removed one) is answered `unknown_automation`.

| Route | What it does |
| --- | --- |
| `GET /agents/{agent}/automations` | The agent's routines by name: `id`, `kind` (`routine`), `name`, `when` (`0 9 * * * Asia/Seoul`), `state` (`on` or `off`), `next_run` (epoch seconds, null while off) and the last ten `fires` (`slot`, `missed`, `turn`, `at`), newest first. |
| `POST .../{id}/pause` | `on` to `off`. The tick skips the routine. A routine that is already off is answered as it is, with nothing written. |
| `POST .../{id}/resume` | `off` to `on`, due at the first slot after now, so no slot of the pause fires. A routine that is already on is answered as it is. |
| `POST .../{id}/run` | One fire for the slot of now and one queued turn with the prompt, in the routine's conversation, as the tick does. It works on or off and leaves `next_run` alone. |
| `DELETE .../{id}` | Answers 204. |

Each call answers the routine's line, except the delete. Removing a routine sets its state to `removed`: its fires
reference it, so the row stays and keeps them, and every read and the tick skip it. The name is then free, and
`routine set` with it makes a new routine with a new id and no fires. Core jobs have no keeper and are never listed.
Every change that writes is one `work` event of kind `routine`, as a fire is.

## Core jobs

A routine may run a job of the core instead of a turn. Its column `job` names the job, `keep` or `nightly`, one
routine for each, and it has no keeper, conversation or prompt. The same tick fires it: the guarded move of `next_due`
to the first slot after now, once for all due slots. It starts no turn and is not the person's work, so it writes no
fire row and no event. A run that fails or that a restart cuts off is not repeated before the next slot.

| `job` | Cron and zone | What a fire does |
| --- | --- | --- |
| `keep` | `*/5 * * * *`, `UTC` | runs [`lina-core keep`](keep.md) on the spool of `serve --spool` |
| `nightly` | `0 3 * * *`, `UTC` | wakes the refine loop for [the nightly batch](refine.md#the-nightly-batch) |

Migration `0173_nightly_batch.sql` adds the column and the two rows, both `on`. `routine set` does not change them.
The store owner changes a time with one `UPDATE` of `cron`, `zone` and `next_due`. The tick does not recompute
`next_due` from a new `cron` before it fires, so the statement gives the next time itself:

```sql
UPDATE work.routines SET cron = '30 4 * * *', zone = 'Europe/Berlin', next_due = '2027-01-01 04:30 Europe/Berlin'
WHERE job = 'nightly';
```
