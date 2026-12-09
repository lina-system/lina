# Tools

A turn has two sets of tools. The core offers host tools, which keep the record, and runs them itself. The engine runs
its own file, shell, and search tools, and asks the core before each call
([engine.md](engine.md#what-the-core-answers)).

## Host tools

`Tools::host` builds the table for each kind of turn.

| Turn | Host tools |
| --- | --- |
| App conversation | `clarify`, `goal_open`, `goal_tell`, `open`, `remember`, `report`, `routine_set`, `search`, `secrets`, `skill_view`, `skills_list`, `todo_close`, `todo_open`, `work_list` |
| Goal | `goal_set`, `notice`, `open`, `plan`, `report`, `run_note`, `search`, `secrets`, `todo_close`, `todo_open`, `verify`, `work_list` ([goal.md](goal.md#the-tools)) |
| Voice check | the card tools ([voice.md](voice.md#on-the-engine)) |
| Subagent run | `artifact` ([engine.md](engine.md#a-subagent-run-on-the-engine)) |

`secrets` is in a voice check's table only with a vault. A `tool_call` runs its tool once, and its result is the
result object as JSON ([engine.md](engine.md#what-the-core-answers)). A call that needs the person does not wait
([questions.md](questions.md)).

## The tools

Each host tool with its own page has a file under `tools/`. A new tool adds its file and one line here, in name order.
The goal tools are described together in [goal.md](goal.md#the-tools).

- [`clarify`](tools/clarify.md)
- [`goal_open`](goal.md#the-tools)
- [`goal_set`](goal.md#the-tools)
- [`goal_tell`](goal.md#the-tools)
- [`notice`](tools/notice.md)
- [`open`](tools/open.md): opening a person's shared page names the caller's own page about the same person when it exists, and the other way round
- [`plan`](goal.md#the-tools)
- [`remember`](tools/remember.md): one line about the person, sourced by the core to the person's message of the turn; a similar line comes back unwritten, and `replaces` or `keeps` says what to do with it
- [`report`](tools/report.md)
- [`search`](tools/search.md): a line hit names the page it is on, the shared one or the agent's own
- [`secrets`](tools/secrets.md)
- [`skill_view`](tools/skill_view.md)
- [`skills_list`](tools/skills_list.md)
- [`todo_close`](goal.md#the-tools): `source` is required, `this_turn`, `earlier` or `evidence`; only `this_turn` stores the person's message of the turn as the answer ([work.md](work.md))
- [`todo_open`](goal.md#the-tools): `recommend` is left out when the agent has no real ground for it; with options, it opens nothing while the agent keeps an open to-do with the same set of choices, and answers with `held`, those to-dos with their ids, `what` and place, and an `error`; the agent calls again with `same_as` (a to-do id) or `different: true` ([work.md](work.md)); with the `what` of a to-do the agent keeps open, or closed with no answer, it changes that to-do in place; `own` true, offered only in a conversation with the person, records it as the person's own
- [`verify`](goal.md#the-tools)
- [`work_list`](goal.md#the-tools): the agent's open to-dos and the goals that are not done, one line each, as the work view has them. `closed_days` and `done_days` add closed to-dos and done goals of that many days. Past 20 of either, the rest is a count. A line is cut at 180 characters, keeping the goal id, the state, and a closed mark, so the result stays within what the turn reads. `every` asks for every agent's goals, and only the agent that watches all goals may ask
