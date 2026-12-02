# Questions

A tool call that needs the person's approval or an answer asks through the app before it runs. No migration: a
pending question lives in the core's memory for as long as its turn waits, so a restart forgets it, and its turn
is interrupted at the next start as any running turn is ([lock.md](lock.md)).

`lina-core serve` serves these paths of [`docs/api/approval-client.yaml`](../api/approval-client.yaml), each with
`X-Hermes-Session-Token` as the talk paths take it:

- `GET /api/lina/approvals`
- `POST /api/lina/approvals/{request_id}`
- `POST /api/lina/clarify/{request_id}`

## How a call asks

Each tool says which of its calls ask, and what: an approval, with a target and a summary, or a clarify question,
with the choices it offers or none for a free-form answer, and `recommend` when the call names one of the choices.
In a round ([tools.md](tools.md#the-tool-round)), after
the calls are staged and before any of them runs, the core puts each question to the person, one at a time and in
the order of the reply. The turn's stream carries `approval.request` or `clarify.request`
([`docs/api/talk-client.yaml`](../api/talk-client.yaml)), and the turn waits with no time limit.

- An approved call runs. A rejected call never runs, sends no tool frame, and its result is a refusal the model
  reads.
- A decision names the content it was made on by `content_version`, the SHA-256 of the call's name and arguments
  in canonical JSON. A decision for other content is answered 409, the request stays pending, and nothing runs.
- The answer to a clarify question goes to the call, and the call's result carries it to the model.
- `target` and `action_summary` have secrets masked, in the frame and in the list alike. `expires_at` is
  253402300799, the last second of the year 9999, because the contract requires the field and the wait has no
  limit.

`GET /api/lina/approvals` lists the pending approvals in the order they were asked. A pending clarify question is
on the talk stream only.

A call of an MCP server's tool may also ask while it runs: a form the server sends becomes clarify questions
([mcp.md](mcp.md#what-a-server-asks-during-a-call)). A stop then withdraws the question, and the call gets an
`outcome_unknown` row, since it had started.

## An answer typed on the talk route

While a question is open in a conversation, the core takes the next message the person posts on the talk route as
the answer to that question, whatever the message says, unless it carries images
([talk.md](talk.md#images-with-a-message)). The app posts the message as it posts any other, so every client behaves
the same, and a tile still answers on the paths above. The answer to the post is `talk.started` with
`delivery` `answered` and no `message_id`, then `done`: the words become the result of the call that asked, not a
message row, because a message never stands between a call and its result.

- A clarify question gets the words as its answer, as `POST /api/lina/clarify/{request_id}` gives it.
- An approval gets neither a yes nor a no. The core does not read the words as a decision. The call does not run,
  and its result tells the model that the person answered in words and carries them in `said`, so the model reads
  them and acts.

A message the person marks 'after this' is not an answer. It is queued behind the turn
([talk.md](talk.md#a-message-while-a-turn-runs)).

## A stop while the person is asked

A stop on the stop path ([talk.md](talk.md#the-stop-path)) ends the turn as `interrupted` and withdraws its
question: the list no longer holds it and a late answer is answered 404. For a question asked before its call runs,
no call of the round has run by then, so none gets an `outcome_unknown` row. A form an MCP call asks while it runs is
the exception ([How a call asks](#how-a-call-asks), last paragraph): that call has started and gets the row. The
owner's message and the reply that carries the calls stay.
