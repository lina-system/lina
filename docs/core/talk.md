# Talk

Migration `0034_core_turns.sql` adds `memory.conversations`, `memory.turns` and `memory.messages.turn_id`.

| Table | What it holds |
| --- | --- |
| `memory.conversations` | one conversation of an agent, with the system prompt it was created with; `kind` is `app` (the owner's conversation with the agent), `goal` (the conversation of one goal) or `part` (an agent's conversation in a goal it does not own). The partial unique index `conversations_one_app` allows one `app` conversation for each agent |
| `memory.turns` | one turn of a conversation and its state: `queued`, `running`, `complete`, `failed` or `interrupted`. A unique index allows one `running` turn for each conversation |
| `memory.messages.turn_id` | the turn that a message written by the core belongs to; NULL on every other row |

Every statement of a talk request runs in `Store::scoped` for the agent in the path, so a turn sees only that
agent's rows.

## How a turn is stored

The system prompt is assembled when the conversation is created and never changes after: the base text
(`crates/lina-core/src/base.md`), then the agent's name, its field and its persona. Each request to magpie is that
prompt plus the stored messages of the conversation up to the turn's own, in order: every owner's message, every row
of a complete or interrupted turn, and every row of the turn that is running. A call with no stored result is left
out of the request, and so is a row that then holds neither text nor a call. The message of a turn that waits behind it is not in
the request. A conversation runs one turn at a time. A turn row starts `queued`, becomes `running` when every turn
before it has ended, and ends `complete`, `failed` or `interrupted`. A message that arrives while a turn runs is answered
`talk.started` at once, and its turn runs next. The owner's message is written when the turn is queued and stays
when the turn fails, so the next request carries it. A reply splits into messages at a line that holds only
`[next]`; the marker is not stored, and each message is one row, written when the turn completes. The core writes
its rows with `source = 'agent'`, uid `agent:<agent>:<hex>` and the `turn_id` of their turn. The history,
`GET /api/lina/agents/{agent}/talk`, also shows the messages that point ([point.md](point.md)).

## The stop path

`POST /api/lina/agents/{agent}/talk/stop` ends the agent's running turn, and every turn that waits behind it, as
`interrupted`; it answers 204 at once, whether or not a turn was running. The handler takes no lock and makes no
store call: it tells the turns of that agent, and each ends itself. A stopped turn is dropped where it waits, on the
model's stream, on a running tool or on a store statement, so a tool it was running ends with it. A connection
whose transaction did not end is closed and never used again, and the statement it left on the server is cancelled,
so the locks of that transaction go at once. A schedule's turn is a turn of the same conversation and ends the same
way. One transaction then ends the turn: its staged calls
become `unknown`, and each of them that may have had an effect gets a tool row with the `outcome_unknown` error, so
every later request tells the model that the call may have run. A staged call that only reads gets no row and so
leaves later requests. Rows the turn had already stored stay, and later requests carry them: the owner's message,
and each finished round with its calls and results. The text of a reply that was still streaming is not stored. The
turn's stream ends with `run.cancelled`, naming the last message of the turn that is stored, then `done`.
