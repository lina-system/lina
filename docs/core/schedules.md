# Schedules

`lina-core schedule set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>] [--state on|off]` creates
or changes the agent's schedule `name` in the agent's app conversation, made when the agent has none. It connects
with `LINA_STORE_DSN` (the `lina_app` role), because the work module is the only writer of `work.schedules`. A flag
that is not given keeps the stored value. A new schedule needs `--cron` (five fields), `--zone` (an IANA name) and
`--prompt`, and is `on` unless `--state off` is given. Every set computes the next due time from now, so a resumed
schedule does not fire for the slots it was off.

`lina-core serve` runs the scheduler's tick every 10 seconds, the first at start. Each schedule that is `on` and due
fires in one transaction of its keeper: the guarded move of `next_due` to the first slot after now, the fire row of
the latest due slot with the earlier due slots counted in `missed`, and the queued turn in the schedule's
conversation. So downtime is caught up with one fire. Of two ticks that race, one fires; the primary key of
`work.fires` also refuses a second fire of a slot. The turn's first message is `[LINA schedule]`, the time in the
agent's zone, a blank line and the prompt, with speaker `gateway`; the turn then runs in the conversation's queue as
a talk turn does. A fire whose turn a restart cut off is not run again: the turn ends `interrupted`, and the schedule
stays `on` and fires at its next slot.
