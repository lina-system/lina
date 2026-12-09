# Talk

Migration `0034_core_turns.sql` adds `memory.conversations`, `memory.turns` and `memory.messages.turn_id`.

| Table | What it holds |
| --- | --- |
| `memory.conversations` | one conversation of an agent, with the system prompt it was created with; `kind` is `app` (the owner's conversation with the agent), `goal` (the conversation of one goal) or `part` (an agent's conversation in another agent's goal). The partial unique index `conversations_one_app` allows one `app` conversation for each agent |
| `memory.turns` | one turn of a conversation and its state: `queued`, `running`, `complete`, `failed` or `interrupted`. A unique index allows one `running` turn for each conversation |
| `memory.messages.turn_id` | the turn that a message written by the core belongs to; NULL on every other row |

Every statement of a talk request runs in `Store::scoped` for the agent in the path, so a turn sees only that
agent's rows.
`--cors-origin <origin>` answers CORS for the talk route ([`lina-core serve`](README.md#lina-core-serve)).

## How a turn is stored

The system prompt is assembled when the conversation is created and changes only at a compression
([compress.md](compress.md)) or at the first turn after a pause longer than the cache's life (below), or in a goal's
conversation when the fixed rules change
([goal.md](goal.md#a-turn-stands-alone)): LINA's three base texts, compiled in from `library/base/`
(`how-lina-works.md`, `talking-to-the-person.md`, `cards-and-questions.md`, in that order), then the briefing
([below](#the-briefing)), then the agent's name, its field and its persona; a goal's conversation has the goal section
after the persona. Every line of the base texts is a rule the model reads, and each rule is in one of them only
([The base texts](#the-base-texts)): the base texts come first because they are the same bytes for every agent, and the
persona comes last and adds no rules. The prompt holds no slot to be filled later and no text in braces; a live context
is not in it. What the prompt holds about the person, the agent itself or the other agents the agent knows, and says as
someone who knows it would, never saying that or where it is written. It gives when a fact was so or whose word it is
only when that matters, and addresses the person as its persona does, since the briefing's name says who the person is.
What the prompt does not hold it looks up with `search` and in the note on its goals and to-dos
([goal.md](goal.md#the-one-appended-note)), by the person's name and the thing itself, with other words before it says
it does not know. The stored prompt holds no date and no setup line. The turn gives the model those as notes on its opening message
([engine.md](engine.md#a-turn-on-the-engine)). The agent answers from the setup line what it runs on and who the person
is, and the base text tells it that a route's own additions to a request are not about the person and are never shown
to the person. A conversation keeps the prompt it was stored with until
its next compression, which stores the prompt of the build that compresses it, or until its first turn after a pause:
when none of an app conversation's turns ended within the cache's life (`CACHE_LIFE` in
`crates/lina-core/src/model.rs`: an hour, as a request names none and the gateway writes each cached start for an hour), the
turn's start renders the prompt again with the briefing as it reads then, and stores it when it differs. So a change
to the person's page, the fixed rules or the persona, and a prompt an earlier build stored, reach a running
conversation at its first message after a pause; a turn inside the cache's life never renders. It costs nothing more:
after such a pause the whole cached start is written again anyway. The summary block, `after_turn` and `stale` stay as
they are, and no compression starts. A turn in a goal's conversation stands
alone, so a goal's conversation is never compressed ([goal.md](goal.md)). Every turn runs on the engine, which builds
the request from the conversation's session lines ([engine.md](engine.md#the-sessions-lines)).
A conversation runs one turn at a time. A turn row starts `queued`, becomes `running` when every turn
before it has ended, and ends `complete`, `failed` or `interrupted`. A message that arrives while a turn runs steers
that turn, or waits behind it when the owner marks it 'after this' ([A message while a turn
runs](#a-message-while-a-turn-runs)). The owner's message is written when the turn is queued and stays
when the turn fails, so the next request carries it. A reply splits into messages at each `[next]` outside a
code span or a code block, wherever it stands in a line; the marker is not stored. In a turn the person opened in
their conversation with the agent, a blank line also ends the message, except inside a code block, between the items
of one list or the rows of one table, before an indented line that carries a list on, and after a heading. A goal's
turn, a routine's turn and a turn a goal's end queues split at `[next]` only (`crates/lina-core/src/split.rs`). No
message is empty or starts or ends with whitespace. Each message is one row, written when the turn completes. The core writes
its rows with `source = 'agent'`, uid `agent:<agent>:<hex>` and the `turn_id` of their turn. The history,
`GET /api/lina/agents/{agent}/talk`, also shows the messages that point ([point.md](point.md)), and never a row the
core wrote for the model alone, a goal's digest, a note (`native.note`, [goal.md](goal.md)) or the first message of
the turn a goal's end queues (`native.ended`, [goal.md](goal.md#telling-the-end)). It also shows the
questions stored on call rows ([questions.md](questions.md#in-the-history)). Each of the owner's messages carries `state`, the state of the turn it
opened or steered, so a client that reads the history again draws a turn that waits, runs or was stopped as it drew
it live. While a turn is running, `reply` lists the assistant messages it has said that `messages` does not show
yet: the stored rows of that turn that have text. Each
entry has `id` and `content`. The `id` is the one `message.started` gave, and that same id is in `messages` once the
turn is stored as `complete` or `interrupted`. `reply` is absent when `messages` already shows everything the turn
has said, and after the turn ends. A kill of the core stores none of the stream. `report.card`, which no turn sends
yet ([#257](https://github.com/lina-system/lina/issues/257)), is not an assistant message, so it is not in `reply` and not in the history. A stop or a failure before `report` returns stores no report.
The message of the turn an answer
on a to-do's card queues ([work.md](work.md)) is stored with `native.answers`, the to-do's item id, and the history
carries it as `answers`, so the app draws the answer as that to-do's folded card and not as a message the person
wrote. A message the person writes in the chat is not stored with `native.answers` and ends no to-do because of
where it comes (lina#1790): when it answers one, the agent closes that to-do with `todo_close` and source `this_turn`
([work.md](work.md)). A question's card is the exception: the
person's next message that opens a turn in its conversation ends it ([questions.md](questions.md#the-answer)).

A failed turn stores the text of its failure in `memory.turns.error`, with its `cause` and `resets_at` beside it.
The core logs `lina-core: turn <id> failed (<cause>): <text>`, and `lina-core turn failure <turn-id>` prints it. The
`error` frame and the history carry only the cause and, for a usage limit whose reset is known, `resets_at`, never
the text. The retry rules are in
[engine.md](engine.md#a-turn-on-the-engine).

`POST /api/lina/work/items/{item_id}/talk` talks about one item of the work view. The conversation is the item's
goal's, and the agent is the goal's agent; an item with no goal, a to-do the person added, talks in its keeper's app
conversation. The person's message is stored with `native.ref` pointing at the item, and the body, the steering and
the frames are those of the agent's talk route. `GET` on the same path answers the history of that conversation in
the same shape. An item that is unknown, or an id that is not a uuid, is answered `404 unknown_item`. The stop path
of the agent ends these turns too.

A turn's MCP tools are the engine's, from the servers the agent may use ([mcp.md](mcp.md)). The core runs no shell
hook and sends no webhook ([hooks.md](hooks.md)).

## The model calls

Every model call is one row of `memory.model_calls`. A turn on the engine writes one for each `usage` frame
([engine.md](engine.md#a-turn-on-the-engine)). A request the core sends itself is written where it is sent
(`model/magpie.rs`). A turn's own `memory.turns.usage` is the usage of its last call, which the compression reads.

The caller gives the call's purpose, a required field of the request, so a new caller cannot leave it out: `turn` and
`goal_turn` (with the turn's id), `summary`, `extraction`, `promotion`, `consolidation`, `person`, `sentence` (the
to-do's and the notice's), `subagent` (with the run's id) and `comparison` (the voice check's comparing model, which
belongs to no agent).

A row has the agent (none for a call of no agent), the purpose, the turn or the run, the model, the usage object the
gateway sent last (none when it sent none, as a failed call does), when the request started, its time in milliseconds
until the reply was read whole or failed, the time to the first chunk of text or of a tool call (none when none came,
as when a stream carries only reasoning) and whether it failed. It holds no text of a request or a reply, and no foreign key: a row records spend, and outlives the
turn or run it measured. A row that cannot be written is reported on the core's standard error and never fails the
call. A request dropped while it is in flight, as a stop does to a turn, writes no row.

`GET /api/lina/usage/agents` sums these rows (`docs/api/board-client.yaml`).

## The base texts

`how-lina-works.md` holds whose word counts, the rules nothing overrides and how work runs. `talking-to-the-person.md`
is the one source of the rules for talking to the person, each under an id such as `shape-1`. `cards-and-questions.md`
holds what an agent writes in each slot of a card; the app's layout around those slots is in
[cards.md](../design/cards.md) and not in the prompt.

An id stays with its rule. When rows merge, the merged row keeps one of their ids and the others are not used again;
a rule that moved into section 2 of `how-lina-works.md` carries no id there. lina#1863 merged the rows of the time
before; its pull request has the table of where each went. The voice check names checks and situations, never a rule
id ([voice.md](voice.md)).

A unit test in `crates/lina-core/src/prompt.rs` holds the base texts as the prompt carries them at a number of
characters. A change that makes them longer raises that number and says in its pull request what the added text is
for ([library/TABLE.md](../../library/TABLE.md#the-base-text)).

The core holds three of the rules itself, and each check passes with the sentence removed from the prompt. The plan
items are those of [the plan of the Rust core](https://github.com/lina-system/lina/issues/422#issuecomment-7303072930).

| Rule | Plan item | What the core does |
|---|---|---|
| Reply only when the person addressed you (section 2) | A4 | No turn is answered by an agent the person did not address. |
| Ask before an action that cannot be undone or that reaches outside (section 2) | T11 | A dangerous `bash` command becomes a card and runs only after approval ([engine.md](engine.md#what-the-core-answers)). |
| Say "done" only for a fact that was checked (section 2) | Owner question 1, run reports | A run counts as a success only on facts the core checks itself, and anything else wakes the goal's agent. |

## The briefing

What the stored prompt holds about the person ([design](../design/memory-briefing.md)), rendered by
`crates/lina-core/src/briefing.rs` in a transaction scoped to the agent, so row security limits it to what the agent
may read. It is up to three sections in this order, each left out when it has nothing to show. Caps count characters.
When at least one section is shown, one line opens the briefing: this is what the agent knows of the person, as it
stood when the prompt was last written. That line counts against no cap. With nothing to show, the stored prompt is
the base texts, who the agent is and its persona, as it was before the briefing.

| Section | What it holds | Cap |
| --- | --- | --- |
| `## The person's fixed rules` | the active rules of kind `conduct` in `memory.standing_rules`, scope `all` and then `agent`, each on one line with the date it was said. Rules of a place and filter rules are not rendered: the core has neither yet. Over the cap, the first rules that fit whole are kept and a last line says how many are not shown | 4,000 |
| `## The person` | the page file of type `person` that carries the mark `owner` ([brain.md](brain.md#the-index)): its compiled text, at most 4,500 characters, behind its date and `page:` ref; then the newest lines of the page `person:owner` and of that file that fit, oldest first. With no marked file there are lines alone; with several, one line names them all and none gives its text | 6,000 |
| `## You and the person` | the agent's private page about the person: its compiled text, at most 1,200 characters, then its newest lines that fit | 2,000 |

A compiled text over its limit keeps its whole lines that fit and ends with the page's `page:` ref. A line is written
`- <text> (<date>, line:<id>)`, with `from someone else` before the ref for a confirmed `external` line. The ref is what
`open` takes. A card shows lines of grade `owner` and `agent`, and `external` lines only once confirmed, and only lines that
are `current` or `contested`: a line a newer one replaced, or that ended, is left out. It leaves out
a line that its shown compiled text already says, compared after `memory.fold`. Dates of rules and files are in the
agent's time zone. Room one card leaves free does not go to another.

## A message while a turn runs

No migration: a message that steers waits in the core's memory until the turn takes it. The answer to every message
on the talk route starts with `talk.started`, and its `delivery` says what the core did with the message.

| `delivery` | When | What happens |
| --- | --- | --- |
| `steered` | a turn of the conversation runs or waits, and the body has no `after_this` | the turn that runs takes the message |
| `queued` | a turn of the conversation runs or waits, and the body has `"after_this": true` | the message is stored at once as a turn of its own, which runs when the turns before it have ended |
| absent | no turn of the conversation runs or waits | the message opens a turn that starts at once |

How the running turn takes a steer is in [engine.md](engine.md#a-turn-on-the-engine). A turn that fails leaves the
messages it did not take for the next turn. A stop ends the turn that runs and every turn that waits. A core that dies
forgets the messages no turn has taken: their streams break with no `done`, which tells the client that the message
was not stored.

A routine's turn is queued, and so is a wake of a goal's session ([goal.md](goal.md#the-driver)). A goal's end queues
a turn in the app conversation of the agent that keeps it, whose first message the history hides
([goal.md](goal.md#telling-the-end)).

## Images with a message

No migration. A talk request may carry `images`, the data URLs of the images sent with the message, in order. The owner's message row keeps the content parts in `native.parts`, one `text` part with the first line and the words,
then one `image_url` part for each image, and its content is their summary, the text and an `[image]` line for each
image. The history and `run.started` show that summary. A turn on the engine does not carry the images to the model
yet.

The images of one message are at most 20 MiB together, as data URLs. More is refused with 413 `image_too_large`
before anything is stored: no turn, no message, no model call. So is an entry that is not
`data:image/<type>;base64,<data>`, with 400 `invalid_image`. The message itself is still required and still at
most 4000 characters.

## References in a message

A message may name files and pages for the model to read: `@file:<path>` or `@url:<address>`, where the `@` follows
no letter, digit, `_` or `/`. The value runs to the next space, or is quoted with backticks, double or single quotes
when it holds one. Sentence punctuation right after it is not part of it, nor is a closing bracket the value does not
open, so `(see @file:notes.txt)` names `notes.txt`. The core expands the references once, when the message arrives
and before anything is stored; a routine's turn is not expanded.

A file is read under the core's read rules: a relative path starts at the agent's working
folder, and a device, an environment file such as `.env` and a LINA credential store are refused with the tool's own
sentence. On top of that, the file must lie inside the working folder once both are resolved; an agent with no
working folder, or one whose folder cannot be resolved, reads no file. A file that is not UTF-8 text is not
expanded, and the text of one that is gets the redaction of a file the core reads. A page is one GET of an `http` or
`https` address within 20 seconds; its body is attached as fetched, and a status that is not a success or a failed
fetch is not expanded, naming the status or the cause.

At most 16 references of a message are expanded, in order; each further one is not. Each reference that is not
expanded gets a line `- <reference>: <why>` under `--- References not expanded ---`, and nothing of its file or page
is in the message. The expanded ones follow under `--- Attached Context ---`, each as the reference on its own line
and its text in a fenced code block. A token counts as four bytes, and the expanded texts together may hold half of
the agent's `context_window` ([agents.md](agents.md)). More is refused with 413 `references_too_large` before
anything is stored: no turn, no message, no model call.

The 4000 characters are counted on the message as typed. The expanded message is what is stored, steers or
opens a turn.

## The stop path

`POST /api/lina/agents/{agent}/talk/stop` ends the agent's running turn, and every turn that waits behind it, as
`interrupted`; it answers 204 at once, whether or not a turn was running. A stop sent while a message is still
fetching a reference is kept. The turn that message opens ends as interrupted before the model is called, and its
stream has no `run.started`. The handler takes no lock and makes no store call: it tells the turns of that
agent, and each ends itself. The core passes the stop to the engine as `stop`, and the turn ends as `interrupted`
([engine.md](engine.md#a-turn-on-the-engine)). A routine's turn ends the same way. A tool call still open sends
`tool.failed`. A core killed while a turn runs leaves the turn to the next start, where `memory.recover_turns()`
ends it as `interrupted` (see [lock.md](lock.md)), and the engine closes the open calls when it reopens the session
([engine.md](engine.md#the-sessions-lines)). The
turn's stream ends with `run.cancelled`, naming the last message of the turn that is stored, then `done`.
