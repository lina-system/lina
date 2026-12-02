# The Rust core (`lina-core`)

`crates/lina-core` is the Rust core. No Python code reads or writes the core's columns and tables, except that two
Python paths read `memory.messages.turn_id` to leave the rows of a core turn alone ([lock.md](lock.md)).

Rust code reaches an agent's rows only through `Store::scoped` (`crates/lina-core/src/store.rs`): one transaction
on a `lina_app` connection that sets `lina.agent_id` for that transaction only.

The work functions run in `Store::shared`: one transaction on a `lina_app` connection with no `lina.agent_id` set.
It commits and rolls back as `Store::scoped` does; every table with the agent policy shows no row in it.

## `lina-core serve`

`lina-core serve --listen <addr>` serves these, nothing else:

- `GET /api/lina/agents/{agent}/talk` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `POST /api/lina/agents/{agent}/talk` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `POST /api/lina/agents/{agent}/talk/stop` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `GET /api/lina/approvals`, `POST /api/lina/approvals/{request_id}` and `POST /api/lina/clarify/{request_id}`
  ([questions.md](questions.md))
- `POST /api/lina/events/ticket` ([events.md](events.md))
- the events socket ([events.md](events.md))
- `POST /api/lina/runner/poll`, `POST /api/lina/runner/runs/{run}/end` and
  `PUT /api/lina/runner/runs/{run}/artifacts/{name}` of [`docs/api/runner.yaml`](../api/runner.yaml), with a machine
  token ([runner.md](runner.md), [judge.md](judge.md))
- `GET /api/lina/runs/{run}/artifacts/{name}` of [`docs/api/work-client.yaml`](../api/work-client.yaml)
  ([judge.md](judge.md))

`lina-core serve` reads `LINA_STORE_DSN` (the `lina_app` role), `LINA_APP_TOKEN`, `MAGPIE_API_KEY`,
`MAGPIE_BASE_URL` (default `http://127.0.0.1:3425/v1`) and `LINA_HOME`, where the core's credential stores live
(default `~/.lina`); a missing or empty one of the first three stops it with a message that names the variable.
Every request to the talk paths carries `X-Hermes-Session-Token` equal to `LINA_APP_TOKEN`, else it is answered
`401 unauthorized`.

## Parts

Each part of the core has its own file. A new part adds its file and one line here, in file-name order.

- [agents.md](agents.md): the agent rows and `lina-core agent set`
- [events.md](events.md): the events socket and the events the core appends
- [judge.md](judge.md): judging an ended run, its report, the files of a run and the plain subagent
- [lock.md](lock.md): one core for each store, recovery at start, and the two Python paths that leave core rows alone
- [mcp.md](mcp.md): the MCP servers of `LINA_HOME/mcp.json` and how their tools reach the model
- [point.md](point.md): messages that point at a work item or a report, and their writer
- [questions.md](questions.md): approval and clarify questions to the person, and their answer paths
- [reports.md](reports.md): the view `work.reports` and the reads of reports
- [runner.md](runner.md): the runner protocol of a work machine, the lease and the lost-machine rule
- [schedules.md](schedules.md): `lina-core schedule set` and the scheduler's tick
- [settings.md](settings.md): the table `work.settings` and the reads of the work settings
- [talk.md](talk.md): the talk route, how a turn is stored, and the stop path
- [telegram.md](telegram.md): `lina-telegram`, the thin Telegram test client of the talk route
- [tools.md](tools.md): the tool round, and the links to each tool's file
- [work.md](work.md): the work record: its tables, functions, views, and the item read
