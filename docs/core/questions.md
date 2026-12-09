# Questions

A tool call that needs the person's approval or an answer asks through the app before it runs. A pending question
lives in the core's memory for as long as its turn waits, at most the question limit, so a restart forgets it, and
its turn is interrupted at the next start as any running turn is ([lock.md](lock.md)). Migration
`0090_core_call_questions.sql` keeps what was asked and the answer on the call's row, for
[the history](#in-the-history). A question nobody answered in time is the person's to-do in the work record
([When nobody answers](#when-nobody-answers)).

`lina-core serve` serves these paths of [`docs/api/approval-client.yaml`](../api/approval-client.yaml), each with
`X-Hermes-Session-Token` as the talk paths take it:

- `GET /api/lina/approvals`
- `POST /api/lina/approvals/{request_id}`
- `POST /api/lina/clarify/{request_id}`

## How a call asks

Each tool says which of its calls ask, and what: an approval, with a target and a summary, or a clarify question,
with the choices it offers or none for a free-form answer, `recommend` when the call names one of the choices, and
`judgement` when the call marks the question as one ([work.md](work.md)).
In a round ([tools.md](tools.md#the-tool-round)), after
the calls are staged and before any of them runs, the core puts each question to the person, one at a time and in
the order of the reply. The turn's stream carries `approval.request` or `clarify.request`
([`docs/api/talk-client.yaml`](../api/talk-client.yaml)), and the turn waits for the answer up to the question
limit: 600 seconds, ten minutes, unless `lina-core serve --question-limit <seconds>` sets another.

- An approved call runs. A rejected call never runs, sends no tool frame, and its result is a refusal the model
  reads.
- A decision names the content it was made on by `content_version`, the SHA-256 of the call's name and arguments
  in canonical JSON. A decision for other content is answered 409, the request stays pending, and nothing runs.
- The answer to a clarify question goes to the call, and the call's result carries it to the model.
- `target` and `action_summary` have secrets masked, in the frame, in the list and in the history alike. `code`
  names the terminal danger rule that asked, or is `secret_delete` or `secret_share`, and is absent otherwise. The
  codes are the `code` enum of `Approval` in [`docs/api/approval-client.yaml`](../api/approval-client.yaml).
  `expires_at` is the Unix time the wait ends: when the approval was asked plus the question limit.
- A `delete` and a `share` of the [`secrets`](tools/secrets.md#delete-and-share) tool always ask, and no setting lets
  one through. For them the core writes no words for the card. `target` is the item's title, `action_summary` and
  `code` are `secret_delete` or `secret_share`, and `data` holds the named values the app lays out beside the agent
  that asks: `title` and `vault`, and for a share also `addresses`, `expires_in` and `once`. `data` never holds a
  field's label or a value. No other approval carries `data`.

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

## When nobody answers

A question still open when the question limit runs out is withdrawn: the list no longer holds it and a late answer
on the paths above is answered 404. The turn does not hold on to it.

- The call that asked does not run. Its result tells the model that the person did not answer in time, that the
  question is now on their to-do list and their answer will come as a new message, and not to ask again.
- No later question of the round is asked, and no call of the round runs, not even one already approved or
  answered: each gets a result that says it was not run because the turn ended while a question waited.
- The turn ends as `complete` with no message of its own; the question's to-do is what the person sees.

In the transaction that stores the round's results, the question becomes the person's to-do: an open row of
`work.todos` ([work.md](work.md)) with no goal and no task, kept by the agent whose turn asked. A clarify question
keeps its words, its choices and its `recommend` as the to-do's recommendation, and one marked `judgement` becomes a
judgement; an approval keeps its `action_summary`, masked as the app was shown it, with the options `approve` and
`reject`, and no recommendation, and is a judgement: what it asks cannot be undone or reaches outside, so it is the
person's ground. It also keeps what the approval's card showed, in `work.todos.approval` (migration
`0200_todo_approval.sql`), which the item carries as `todo.approval`
([`docs/api/work-client.yaml`](../api/work-client.yaml)): `target`, masked as the app was shown it, `code` when the
approval has one, and `data` when the approval carried it. The app words the to-do's card from these, never from the
summary. The daily ceiling on judgements never holds an approval back ([goal.md](goal.md#held-judgements)). Its
`once_key` is `question:<conversation>:<approval|clarify>:<content_version>`, so the same call left unanswered twice
in one conversation is one open to-do.

- An answer on `POST /api/lina/work/items/{id}/answer`, an option, free text or `rest: as_recommended` (the
  recommendation as the answer; refused on a judgement), ends the to-do as the person's and, in the same commit, queues
  a new turn of the owner's in that conversation whose message is
  `My answer to "<question>": <answer>`, a blank line and `That answer ended the to-do; it needs no closing.`, stored
  with `native.answers`, the to-do's item id, so the history marks it ([talk.md](talk.md)). The turn runs as a talk
  turn does, behind any turn of the conversation, and no client reads its stream. When the agent that kept the to-do is
  no longer served, the answer ends the to-do and starts no turn.
- `approve` on an approval's to-do also lets that call, same name and same arguments in that conversation, run once
  without asking again, so the model's repeat of it runs. The approval is for the summary the to-do showed: a call
  whose summary has changed since, as a write that would now overwrite a file it was to create, asks again. It is
  used up when the call starts: a round that skips the call, as when a later question of it is left unanswered,
  leaves it for the call's next repeat. This is the process's memory: after a restart the call asks again. A turn on
  the engine reads the approval from the store instead, where it outlives a restart
  ([engine.md](engine.md#the-card)). `reject` and free text start the turn only.
- A message the person posts on the talk route that becomes a turn in that conversation ends each of its open
  question to-dos as the person's, with those words, and is the new turn's message as always. The words are neither
  a yes nor a no, so they let no call run without asking. A message a running turn takes as a steer
  ([talk.md](talk.md#a-message-while-a-turn-runs)) leaves the to-dos open.

A form an MCP server sends during its call is the exception: its question is withdrawn at the limit as at a closed
stream, the form is declined, and no to-do is made ([mcp.md](mcp.md#what-a-server-asks-during-a-call)).

## In the history

When a round puts a question to the person, the call's row in `memory.tool_calls` keeps `question` (its kind, words,
options and recommendation, and for an approval its target, code and `data`) and `asked_at`. The answer adds `answer`
and `answered_at`. No message is stored. A call that an approval given on its to-do lets run is not asked, so it keeps
nothing. A form an MCP server sends during its call is not kept either.

Both history reads of the talk routes ([talk.md](talk.md#how-a-turn-is-stored)) show one entry for each kept
question, after the assistant message that carries its call. Its `role` is `clarify` or `approval`, its `id` the call
id, its `content` the question's words or the approval's masked `action_summary`, and its `timestamp` the time it was
asked. An approval entry also carries `target`, masked as the open approval showed it, `code` when the approval has
one, and `data` when the approval carried it. A clarify entry has none of the three. An approval kept before `target`
and `code` were stored has neither. The entry's `question` holds `options`, `recommend`, `state`, `answer`,
`answered_by` and `answered_at` ([`docs/api/talk-client.yaml`](../api/talk-client.yaml) `AgentTalkHistory`).

| `state` | When |
| --- | --- |
| `answered` | the person answered, in the app or in words on the talk route. `answered_by` is `person` |
| `open` | no answer yet, and the turn is queued or running |
| `unanswered` | the turn ended without an answer: the wait ran out, or the turn was stopped or failed |

An approval's answer is `approve`, `reject` or the person's words. A skill variable's value is never stored
([A secret answer](#a-secret-answer)): its question is `answered` with a null `answer`. A question whose wait ran
out is also the person's to-do ([When nobody answers](#when-nobody-answers)). An answer to that to-do does not change
the entry. A turn on the engine asks by the to-do alone, so there the answer on it is the entry's answer
([engine.md](engine.md#what-the-core-records)).

### A secret answer

A question [`skill_view`](tools/skill_view.md) asks for a skill's variable is secret: it carries the variable's name, in
the question the call's row keeps and at the end of its to-do's `once_key`. Its answer is stored nowhere. The call's row
and the to-do keep a null `answer` with when it came and that the person gave it, the history shows it `answered` by the
person with no value, and the turn the answer starts says the variable is set without quoting it. The value goes to the
conversation's shell in the core's memory only, which that conversation's commands read, the engine's through `open`'s
`env` ([engine.md](engine.md#the-engines-environment)); a restart forgets it. Only two answers set it: the answer on the
card (the items route), and on the core's own loop the answer given while the turn still waited. A value shorter than 8
characters is refused on the card with `400 secret_too_short`, which says why, nothing is stored and the card stays
open: a command's output is masked by matching the value exactly, and a shorter one would mask the same characters in
every result. The choice `Skip` gives no value, and the skill is not asked for it again until a restart. Words the
person types into the conversation never answer a secret question: they answer the conversation's other open questions
as before, and the secret one stays open on its card. A value typed there is the person's message, stored as any message
is, and sets nothing.
