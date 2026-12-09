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
secrets masked, and the options `approve` and `reject`. It has no recommendation and is a judgement. It also keeps what
the approval's card showed, in `work.todos.approval` (migration `0200_todo_approval.sql`), which the item carries as
`todo.approval` ([`docs/api/work-client.yaml`](../api/work-client.yaml)): `target`, masked as the card shows it, `code`
when the approval has one, and `data` when the approval carried it. The app words the to-do's card from these, never
from the summary. The daily ceiling on judgements never holds an approval back ([goal.md](goal.md#held-judgements)).
The `once_key` is `question:<conversation>:<approval|clarify>:<content_version>`, where `content_version` is the SHA-256
of the call's name and arguments in canonical JSON. The same call asked twice in one conversation is one open to-do with
one card.

The card's message keeps the turn whose call asked, as `native.asked_in`. The history lists the card in that turn's
place, after the message of the person that opened the turn and before what the turn said next: the engine's answer
that carries the call is stored after the card. A call asked again while its to-do is open keeps the first card, in
the first turn's place.

## The answer

- An answer on `POST /api/lina/work/items/{id}/answer` (an option, free text, or `rest: as_recommended`, which a
  judgement refuses) ends the to-do as the person's. In the same commit it queues a turn of the owner's in that
  conversation, whose message is `My answer to "<question>": <answer>`, a blank line, and
  `The to-do is done. Say nothing about the to-do itself; act on the answer.`. The message is stored with `native.answers`, the to-do's item
  id, so the history marks it ([talk.md](talk.md#how-a-turn-is-stored)). No client reads the stream of that turn. When the agent
  that kept the to-do is not served, the answer ends the to-do and starts no turn.
- `approve` on an approval's to-do also stores a grant in `memory.call_grants` for that conversation and that
  `content_version`. The call runs once without asking, while its summary is the one the person approved. A grant
  outlives a restart. A used grant is marked used and not deleted. A card of a command sent over `ssh` to one machine
  also grants its rule on that machine until the conversation ends ([engine.md](engine.md#the-card)). `reject` and free
  text only start the turn.
- A message the person posts on the talk route that opens a turn in that conversation ends each of its open question
  to-dos as the person's, with those words, except a secret question ([A secret answer](#a-secret-answer)). The words
  are neither a yes nor a no, so they let no call run. A message that steers a running turn leaves the to-dos open.

## A stop

A stop on the stop path ([talk.md](talk.md#the-stop-path)) closes each open to-do that a call of the stopped turn asked
for, as the core's and with no answer, in the commit that ends the turn as `interrupted`. A later answer on that to-do
is refused with `409 not_open`, so it stores no grant and starts no turn. The conversation's next turn tells the model
in its notes that those questions were withdrawn, no answer will come, and not to ask them again unless the person
brings them up ([engine.md](engine.md#the-card)).

## In the history

A call row of `memory.tool_calls` that holds a `question` (migration `0090_core_call_questions.sql`) shows as one entry
of the talk history, after the assistant message that carries the call. Its `role` is `clarify` or `approval`, and its
`question` holds `options`, `recommend`, `state`, `answer`, `answered_by`, and `answered_at`
([`talk-client.yaml`](../api/talk-client.yaml), `AgentTalkHistory`). A card is not such a row: the history shows it as
the to-do's card ([point.md](point.md)).

Both history reads of the talk routes ([talk.md](talk.md#how-a-turn-is-stored)) show one entry for each kept
question, after the assistant message that carries its call. Its `role` is `clarify` or `approval`, its `id` the call
id, its `content` the question's words or the approval's masked `action_summary`, and its `timestamp` the time it was
asked. An approval entry also carries `target`, masked as the card shows it, `code` when the approval has one, and
`data` when the approval carried it. A clarify entry has none of the three. An approval kept before `target` and `code`
were stored has neither. The entry's `question` holds `options`, `recommend`, `state`, `answer`, `answered_by` and
`answered_at` ([`docs/api/talk-client.yaml`](../api/talk-client.yaml) `AgentTalkHistory`).

| `state` | When |
| --- | --- |
| `answered` | the person answered on the card or in words on the talk route. `answered_by` is `person` |
| `open` | no answer yet, and the turn is queued or running |
| `unanswered` | the turn ended without an answer (it completed, was stopped, or failed) |

An approval's answer is `approve`, `reject` or the person's words. A skill variable's value is never stored
([A secret answer](#a-secret-answer)): its question is `answered` with a null `answer`. When the person answers the
to-do, on the card or in words on the talk route, the entry gets that answer
([engine.md](engine.md#what-the-core-records)).

### A secret answer

A question [`skill_view`](tools/skill_view.md) asks for a skill's variable is secret: it carries the variable's name, in
the question the call's row keeps and at the end of its to-do's `once_key`. Its answer is stored nowhere. The call's row
and the to-do keep a null `answer` with when it came and that the person gave it, the history shows it `answered` by the
person with no value, and the turn the answer starts says the variable is set without quoting it. The value goes to the
conversation's shell in the core's memory only, which that conversation's commands read, through `open`'s `env`
([engine.md](engine.md#the-engines-environment)); a restart forgets it. Only the answer on the card (the items route)
sets it. A value shorter than 8 characters is refused on the card with `400 secret_too_short`, which says why, nothing
is stored and the card stays open: the rule and its reason are the ones a vault item's value has
([the secrets design](../design/secrets.md#a-run)). The choice `Skip` gives no value, and a skill viewed again does not open its card
until a restart, unless the call names the variable in `ask`, a list of the skill's variable names: a skipped variable
named there is asked on its card again, an answer sets it and `Skip` keeps it skipped. The note a skipped variable
adds to the skill's result says so, so a person who wants to give the value later tells the agent, which views the
skill again with `ask`. A name that is not one of the skill's variables, or is already given, changes nothing. Words the person types into the conversation never answer a secret question: they answer the
conversation's other open questions as before, and the secret one stays open on its card. A value typed there is the
person's message, stored as any message is, and sets nothing.
