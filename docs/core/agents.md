# Agents

Migrations `0034_core_turns.sql`, `0035_agent_roster.sql`, `0038_agent_workdir.sql` and
`0063_agent_context_window.sql` add the settings of `memory.agents`, `0190_agent_color.sql` adds `color`, and
`0201_agent_mcp_servers.sql` adds `mcp_servers`.

| Table | What it holds |
| --- | --- |
| `memory.agents` | one row for each agent; `model`, `reasoning_effort`, `persona`, `timezone`, `display_name`, `color`, `specialty`, `workdir`, `role`, `context_window` and `mcp_servers` are its settings. The core serves an agent whose row has a model and no `deleted_at`. `lina_app` reads its own agent's row and cannot write it |

`lina-core agent set <agent> [--model <name>] [--reasoning-effort <effort>] [--persona <text>] [--timezone <zone>]
[--display-name <text>] [--specialty <text>] [--workdir <absolute path>] [--role <role>] [--color <#rrggbb>]
[--mcp-servers <name,name>]` writes or updates one agent row with the
owner's connection string. A flag that is not given keeps the stored value. A time zone that `pg_timezone_names`
does not list is refused. A write that sets `--model` or `--reasoning-effort` reads the gateway's `GET /models`.
When that list can be read and does not hold the model the row would hold, the write is refused. When it lists the
model with `reasoning_levels` and the effort the row would hold is not one of them, the write is refused and names
the levels. The effort the row would hold is the table's default, `medium`, when no effort was ever set. A gateway
that cannot be read (no `MAGPIE_API_KEY`, no answer) refuses neither the model nor the effort. A model listed with
no levels takes any effort. A turn sends the stored effort as it is and never replaces it. `display_name` is the name the agent goes by (its id when empty) and `specialty` its
field; both default to empty. `workdir` is the agent's working directory, the only base of a relative path its
tools read; it must be absolute, and NULL, the default, means a relative path is refused. `role` is the agent's role
in the work-instruction skills: the skills index, the skill tools and a run of the agent's goal offer only the skills
its role may start ([skills_list.md](tools/skills_list.md), [runner.md](runner.md)). It defaults to empty, a role that
starts only the skills open to every role. `context_window` is the
context window of the agent's model in tokens, 200000 by default; the references of one message may hold half of it
([talk.md](talk.md#references-in-a-message)). No flag sets it.
`color` is the colour the app paints the agent with, `#` and six hexadecimal digits; it is unset by default and
`GET /agents` shows it as `color`, null when unset.
`mcp_servers` are the names in `mcp.json` of the MCP servers the agent may use ([mcp.md](mcp.md)), none by default.
`--mcp-servers` takes them separated by commas and replaces the stored list; `--mcp-servers ''` clears it. No HTTP
route reads or writes it.

One function checks every write, for `agent set` and for `PATCH /agents/{agent}`, so both refuse the same values: an
empty `--display-name`, a colour that is not `#rrggbb`, a time zone `pg_timezone_names` does not list, a model the
gateway does not list, an effort outside `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`, and an effort
the model does not offer. A write that sets at least one field, from
either path, appends one `agents` event in that transaction, with the agent as its id. A refused write changes
nothing and appends nothing.

`PATCH /agents/{agent}` writes `display_name`, `color`, `specialty`, `model`, `reasoning_effort` and `timezone` of an
agent that exists, from the owner's devices and agent machines only, through the owner's connection
(`LINA_STORE_OWNER_DSN`, which `lina-core serve` requires). It never writes the persona, the working directory or the
role, and a body with any other key is refused as `invalid_agent`. A key left out keeps its value, and a JSON null
clears nothing. It answers the agent as `GET /agents` shows it, and 404 `unknown_agent` for an id with no row or a
deleted one: it never adds an agent. The serving core wakes every events socket after the patch commits.
`agent set` appends the same event. It runs in its own process, so an open core sees that row on its next read of
the events table.

For example:

```sh
lina-core agent set alpha --model <model> --display-name Alpha --specialty "research" --persona "<the agent's voice>"
```

`lina-core agent list` prints one line for each agent that is not deleted: its id, model (`-` when none) and effort,
separated by tabs. When the list can be read and does not hold the model, a fourth field says the gateway does not
list it. When the gateway lists the model with levels that do not include the effort, the fourth field says so and
names the levels.

Adding an agent is adding its row: a running core serves it on the next request, with no restart and no code
change.
