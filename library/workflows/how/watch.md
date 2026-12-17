---
sources: [re0-watch]
goal: [1, 2, 4, 5, 7]
---
# Method: watch

1. Name what is watched, the progress or change signal beyond "running", and what counts as done.
2. Set check frequency and stall threshold; if left open, pick sensible defaults and state them in one line without asking.
3. Register the watch or reminder with `routine_set` (name, schedule, time zone, check instruction) so it outlives this turn, and confirm in one line.
4. Alert once per meaningful change and never repeat alerts for an unchanged stall.
5. On a stall, alert and propose a recovery; never recover unattended unless allowed.
6. Turn the routine off with `routine_set` when finished or after a one-time reminder fires, and tell the person.
7. The base rules on asking first hold if watching needs credentials or a new connection.

Stop once the routine is active with `routine_set`. If checking needs a work machine or kit, open a goal with `goal_open` (`how` and `what`) carrying what to watch, done-when, readings to bring, and allowed outward steps. When unsure of the route, take the likelier one and state the assumption in one line.
