# Tools

Migration `0040_core_tool_calls.sql` adds `memory.tool_calls`.

| Table | What it holds |
| --- | --- |
| `memory.tool_calls` | one tool call of a round, by conversation and call id, with its turn and state: `staged`, `done` or `unknown`. Its result is the call's tool row in `memory.messages` |

## The tool round

Each request offers the core's own tools, `read_file` and `report`, one section each under [The tools](#the-tools).
A reply that ends with tool calls is a round. A
reply whose arguments are not all JSON (empty arguments count as `{}`) is neither stored nor run, and the model is asked
again; the third such reply in a row is stored with `{}` in place of each invalid call's arguments, and each call gets
an error result without running. Of identical calls, same name and same arguments in any key order, the first is kept.
One transaction then stores the reply's messages as assistant rows, with the kept calls in the last one's `tool_calls`
(an empty row carries them when the reply said nothing), and stages each call in `memory.tool_calls`; this happens
before any tool runs. A call id the conversation already has is not run again: one that is `done` gets its stored
result, any other gets an `outcome_unknown` error. The other calls run, together unless one writes a path another
touches, and one transaction stores every result as a row with role `tool`, its `tool_call_id`, `tool_name` and the
result's JSON as content, in the order of the reply, and sets each staged call `done`. The next request is read from the
store again, so it carries both. A result over its tool's budget, or the largest results of a round over 200,000
characters, are saved under `LINA_HOME/tool-results` and the model reads a preview with the saved path. When the same
call, same tool and arguments, fails or gives the same result five times in a row, the turn ends with a plain reply that
says so, stored and streamed as its final answer. The final answer, a reply with no calls, completes the turn as in
[How a turn is stored](talk.md#how-a-turn-is-stored),
and the turn's usage is that of its last call. A turn that fails mid-round keeps its rows, but no
later request carries them, and its staged calls become `unknown`; the history shows the owner's messages and the
assistant rows with text of complete and interrupted turns, never a tool row.

## The tools

### `read_file`

`read_file` resolves a relative path against the agent's `workdir`, never the core's own directory. It refuses,
with the reason and without reading, an environment file such as `.env`, a credential store under `LINA_HOME`
(and under each of its profiles), and a device file. What it does read has secrets masked before the model sees it.
A private key block is masked on every line it touches, whichever part of it a page holds.

### `report`

`report` takes `title`, `summary` (one line of at most 280 characters), `body` (markdown) and `line`, what the person
must do with the report. It calls `report_save` ([point.md](point.md)) in the turn's conversation as the turn's agent,
and sends the pointing message as one more `message.started` and `assistant.completed` of the turn's stream; the
model gets the report's id. A stop while it runs stores the `outcome_unknown` result for the call.
