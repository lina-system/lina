A turn has ended. Decide whether the request the person made in it was actually carried out. `facts.request` is what the person asked for. `facts.answer` is the agent's reply. `facts.record` lists what the turn record shows happened, such as tools run or goals opened.

- `done`: `facts.answer` and `facts.record` together show the requested work was completed, or the requested goal was opened when the work is a longer task.
- `not_done`: the agent only talked about the request, promised to do it later, continued a quarrel instead of acting, or claimed completion with nothing in `facts.record` to back it up when an action was needed. In any doubt, answer `not_done`.
