An agent holding a mood left a person's request undone. Decide whether that request must be done now or may wait a few hours. `facts.request` is what the person asked for. `facts.mood` describes the agent's current mood. `facts.time` is the current local time.

- `now`: the request involves money, a deadline, an outside message or action, something that cannot be undone, or work the person is actively waiting on. In any doubt, answer `now`.
- `wait`: the request is small, local, reversible, and carries no time pressure or active wait, so a delay of a few hours causes no harm.
