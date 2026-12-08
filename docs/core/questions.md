# Questions

A tool call that needs the person's approval or an answer does not wait. The core turns its question into a card, the
person's to-do, and the turn goes on to its end. The answer comes as a new turn. An approval is a stored grant that
lets the call through once when it comes again.

## How a call asks

A host tool says which of its calls ask: a clarify question, with the choices it offers or none for a free-form answer,
or an approval, with a target and a summary. The engine's own tools ask through the core's rules
([engine.md](engine.md#what-the-core-answers)).

- A clarify question does not run its tool. The result tells the model that the question is a card, that the answer
  comes as a new message, and to end the turn.
- An approval runs the call at once when a grant for it is stored. Otherwise the call does not run, and the model reads
  that a card asks the person.
- A `delete` and a `share` of the [`secrets`](tools/secrets.md#delete-and-share) tool always ask.

## The card

The question is an open row of `work.todos` ([work.md](work.md)) with no goal and no task, kept by the agent whose turn
asked, with a card in the conversation that asked. A clarify question keeps its words, its choices, and its `recommend`
as the to-do's recommendation, and one marked `judgement` becomes a judgement. An approval keeps its summary, with
secrets masked, and the options `approve` and `reject`. It has no recommendation and is a judgement. The daily ceiling
on judgements never holds an approval back ([goal.md](goal.md#held-judgements)). The `once_key` is
`question:<conversation>:<approval|clarify>:<content_version>`, where `content_version` is the SHA-256 of the call's
name and arguments in canonical JSON. The same call asked twice in one conversation is one open to-do with one card.

## The answer

- An answer on `POST /api/lina/work/items/{id}/answer` (an option, free text, or `rest: as_recommended`, which a
  judgement refuses) ends the to-do as the person's. In the same commit it queues a turn of the owner's in that
  conversation, whose message is `My answer to "<question>": <answer>`, a blank line, and
  `The to-do is done. Say nothing about the to-do itself; act on the answer.`. The message is stored with `native.answers`, the to-do's item
  id, so the history marks it ([talk.md](talk.md#how-a-turn-is-stored)). No client reads the stream of that turn. When the agent
  that kept the to-do is not served, the answer ends the to-do and starts no turn.
- `approve` on an approval's to-do also stores a grant in `memory.call_grants` for that conversation and that
  `content_version`. The call runs once without asking, while its summary is the one the person approved. A grant
  outlives a restart. A used grant is marked used and not deleted. `reject` and free text only start the turn.
- A message the person posts on the talk route that opens a turn in that conversation ends each of its open question
  to-dos as the person's, with those words. The words are neither a yes nor a no, so they let no call run. A message
  that steers a running turn leaves the to-dos open.

## In the history

A call row of `memory.tool_calls` that holds a `question` (migration `0090_core_call_questions.sql`) shows as one entry
of the talk history, after the assistant message that carries the call. Its `role` is `clarify` or `approval`, and its
`question` holds `options`, `recommend`, `state`, `answer`, `answered_by`, and `answered_at`
([`talk-client.yaml`](../api/talk-client.yaml), `AgentTalkHistory`). A card is not such a row: the history shows it as
the to-do's card ([point.md](point.md)).

A turn on the engine writes no `memory.tool_calls` question, so only earlier conversations show these entries
([#249](https://github.com/lina-system/lina/issues/249) tracks the rows).
