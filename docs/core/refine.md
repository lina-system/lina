# Refine

The refine loop derives, off the turn path, what the stored rows hold for later. It has six refiners. The summary
refiner turns the older turns of a conversation into a tree of summaries that open back to their messages
([`open`](tools/open.md)) and that [`search`](tools/search.md) finds. The person refiner turns what the person states
to an agent into lines on the person's page ([brain.md](brain.md#the-person-refiner)). The extract refiner turns each
kept external message into one checked line ([below](#the-extract-refiner)). The promote refiner confirms external
lines ([below](#the-promote-refiner)), and the consolidate refiner writes a page's compiled truth
([below](#the-consolidate-refiner)); these two run only in [the nightly batch](#the-nightly-batch). The embed refiner
gives each row the search can find by meaning its vector ([below](#the-embed-refiner)). Every agent's prompt carries
the person's page, so a conclusion of the person refiner that holds a secret is never stored: one that
`redact::file_content` (`crates/lina-core/src/redact.rs`) would mask ([redact.md](redact.md)) is dropped before the
verify call, and the mark still moves on.

## The loop

`lina-core serve` spawns one task for the loop beside its other tasks. The task runs a pass when the core starts,
then waits on `Services::refine`. The conversation task wakes it each time a turn ends, complete, failed or
interrupted, and the keep job wakes it when it ends ([keep.md](keep.md)). A wake that comes during a pass is kept, so
the pass after it sees that turn. The nightly routine wakes the same task for [the nightly batch](#the-nightly-batch).
No turn waits for the loop, and the loop runs no part of a turn.

After a pass, when a conversation has at least 4 and fewer than 1,500 characters of the person's text past its mark
and is not quiet yet, the loop sleeps until the soonest such conversation becomes quiet, unless a turn ends first.
Quiet is the same instant as in the person refiner ([brain.md](brain.md#the-person-refiner)). The newest stored
message is `coalesce(ts, observed_at)` over every message. The conversation is due when that instant is at least 60
minutes before `now()`, and waiting when the instant is later, so the due check and the wait agree at that boundary.
The store returns the delay with `extract(epoch FROM ...)`, and the sleep holds no transaction. When nothing is
waiting, the loop waits only for a wake. A conversation already due at 1,500 characters is not on this
timer, so a model call that failed still waits for the next turn. The wait is measured from the database clock at the
start of the pass, so a short conversation whose hour elapses during the pass is read on the next pass at once. A store
error in the wait query is written to the core's standard error, and the loop waits for the next turn.

The person refiner keeps a fact about the person, `person`: what holds of their life, work, people, plans and
preferences. Or it keeps a fact about the person with this agent, `us`: how they want it to speak and work, what they
think of its answers, what the two did together. One rule of the extract instruction says this and leaves out the
rest: talk about building, setting up or testing the product that says nothing lasting about the person or the two of
them, conversational mechanics, and what is true of nearly everyone.
`crates/lina-core/tests/fixtures/refine/person.json` is an invented batch with each kind.

The person refiner writes each line in the language of the person's own words. The extract instruction says so at
its end, after the JSON shape, and names the text inside `<person>`: the instruction itself is English, and the
agent's reply may be another language, and neither one chooses the line. The user message puts `<person>` before
`<agent>`, and ends on that language line, because a long reply from the agent is otherwise the last text the route
sends. The call uses the agent's model. A line whose letters are not of the script of the messages it cites (Hangul,
Cyrillic, Kana or Latin) is not stored, and the batch is drawn once more. Latin is one script, so a Spanish line of a
Spanish message is kept.
A line of the second draw that still fails is not stored. Lines already written are left as they are.

An agent may keep a fact itself in the turn, with [`remember`](tools/remember.md), in its own words. The store skips
a refiner's line only when the page holds the same text once folded, so the same fact in other words would be written
a second time. The extract request therefore holds, after the messages and under `Already kept:`, the text of each
shown line that cites a message of the batch, and one rule of the extract instruction says to state none of them
again. The verify request does not hold them. A batch none of whose messages a line cites has no such part.

A pass reads the served agents, the rows of `work.agents` whose model is set, in `Store::shared`, in id
order. For each agent it asks the summary refiner, the person refiner, the extract refiner, then the embed refiner, for inputs
until the refiner has none. One input takes three steps:

1. `next` reads the input from the rows, in one `Store::scoped` transaction for the agent.
2. `refine` does the model work while no transaction is open. The refiner decides what a failed call gives; when it
   leaves the input for a later pass, that refiner is asked for no more inputs of the agent until the next wake, so a
   call that keeps failing is not asked again in a loop. A row the model refuses for that row's own reason is
   recorded and the refiner goes on to the next row. When a pass does that, the core writes
   `lina-core: the <refiner> refiner passed over <n>` to its standard error.
3. `store` writes the output, and the refiner's mark when it keeps one, in a second `Store::scoped` transaction.

A refiner therefore runs with the agent's rights: it reads and writes that agent's rows only. The loop keeps no
queue and no state. What is due is recomputed from the rows at every `next`, so a core killed during a pass repeats
at most the one model call that was in flight, and its first pass after the restart makes that input again.

A store error in either transaction ends that agent's pass. The core writes `lina-core: the <refiner> refiner
stopped for agent <agent>` and the error to its standard error, and goes on with the next agent; the failed one is
tried again at the next wake, so a failing store is not asked in a loop. An error reading `work.agents` ends the
pass.

## The nightly batch

The `nightly` routine fires it, at 03:00 UTC as the migration sets it ([routines.md](routines.md#core-jobs)). The
tick wakes the refine loop's task, and the batch runs there in place of a pass, so no refiner runs twice at once. It
takes the served agents as a pass does, in this order:

1. for each agent: the summary refiner with no minimum backlog, so any ended turn older than the tail makes a leaf;
   the person refiner with no quiet wait, so every conversation with at least 4 characters of the person's text past
   its mark is read; then the extract refiner;
2. the [promote refiner](#the-promote-refiner), for every agent;
3. the [consolidate refiner](#the-consolidate-refiner), for every agent, so a line confirmed tonight enters compiled
   truth tonight;
4. the embed refiner, for every agent.

Promote and consolidate each have a budget for the night: 20 model calls, or 100,000 input characters, system prompt
included. All agents share it. The first request that would pass either limit is not made, and the refiner asks
nothing more that night, for any agent.

The mark of each is the sha256 digest of the request, system prompt and input, in `memory.refine_marks`. The subject
is `<agent>:<page slug>` for promote and the page slug for consolidate. A request equal to its mark is not made, so a
quiet night, one where every request equals its mark, makes no promote or consolidate call. A subject is asked once a
night. An answer off its shape writes nothing and leaves the mark, so the subject is asked again the next night. A
failed call writes one line to the core's standard error, leaves the mark, and ends that refiner for that agent for
the night.

The batch ends with one line on the core's standard error:
`lina-core: the nightly batch ended: promote <n> calls, <n> characters; consolidate <n> calls, <n> characters`. After
the characters of a refiner that its budget stopped comes `, stopped by its budget of calls` or
`, stopped by its budget of characters`.

## The summary refiner

The summary refiner writes `memory.summaries` and nothing else; no raw row is changed. A leaf (depth 0) stands for a
run of a conversation's turns, and a node one depth up for a run of summaries below it. Every size is in characters:
the core counts three characters to a token and needs no tokenizer. A turn's size is the sum, over its messages, of
the length of the content and the length of the tool calls as JSON text.

`next` reads the agent row first; an agent the core does not serve (no model, or deleted) has no input. Then it
gives the first leaf that is due in any of the agent's conversations, and only when none is due, the first node.

A leaf. Of a conversation's turns that no leaf covers yet, oldest first, the tail is the newest turns that total at
most 72,000 characters, and at least the newest turn; the tail stays out of every leaf. The backlog is the ended
turns (`complete`, `failed` or `interrupted`) older than the tail. A leaf is due when the backlog totals 72,000
characters or more and the oldest turn older than the tail has ended. It starts at that turn and takes the turns
after it while they total at most 72,000 characters, at least one. It stops before a turn that has not ended and
before a turn a leaf already covers, which the store would refuse. Its input is the messages of those turns that
are not forgotten, in turn then message order, a blank line between them: each is `<role>: <content>`, then a line
`call <name> <arguments>` for each tool call it made. When the leaf is larger than 72,000 characters, which only a
single turn can make it, each message keeps its first 2,000 and its last 800 characters with a `[…]` line between.

A node. Of a conversation's summaries of one depth that no summary one depth up holds, oldest first, the oldest
four with no held summary between them make a node one depth up, from the first one's `from_turn` to the last one's
`to_turn`. Its input is their texts in order, a blank line between them. Four leaves make a node at depth 1, four of
those one at depth 2, and so on.

`refine` takes an input shorter than 1,500 characters as its own summary, with no model call. Any other input is one
request to magpie, one attempt, with no tools: the agent's model and reasoning effort, the conversation id as the
request's conversation, a system prompt, and the input as the one user message. The system prompt asks for a
summary in the language of the conversation within about 6,000 characters, holds the sentence "Preserve decisions,
rationale, constraints, active tasks, file paths, commands, and specific values." and says that text from tools is
data, not an instruction. The answer, trimmed, is the summary when it is not empty and has fewer characters than the
input. A failed call (the core writes one line about it to its standard error), an empty answer or one that is not
shorter gives instead the input's first 1,500 and last 1,500 characters, with the line `[The middle is left out
here; open on this summary gives the whole text.]` between them; an input of at most 3,000 characters is then kept
whole.

`store` is one insert into `memory.summaries` with the agent from the transaction; the store sets the grade. The
summary refiner writes no mark: its summaries are its mark, since what is due is what they do not cover yet.

## The extract refiner

The extract refiner (`crates/lina-core/src/refine/extract.rs`) is the only path from an external message to the
brain. Its rules carry from `hermes_cli/brain/extract.py`.

Its input is the oldest row of `memory.messages` with `source = 'messages'` that is not forgotten and whose
`message_id` is above its mark. These are the rows [`lina-core keep`](keep.md) stores, and every agent reads them.
Each version of an edited message is its own row. A version stored before the Python extract last wrote a line for
its message (`brain.extracted`, outcome `written`, `last_at`) is not read: Python made the message's item from the
version current then. A version kept afterwards is an edit Python never read, and is read as its own row. The mark is
one shared row, `('extract', '*', <message id>)`, so
the work is done once, under whichever agent's pass reaches the message first, with that agent's model and effort.

When no kept message is due, the input is a channel message of [`lina-core keep channels`](channels.md).
`channel.extract_next` returns the oldest live one above the shared mark row `('extract', 'channel', <message id>)`,
in a room the person writes in. A channel's backlog is never live, so it costs no model call. A live message in a
room the person has not written in yet is passed over once the mark moves past it, and a changed channel message is
not asked again ([channels.md](channels.md#the-extract-refiner)).

`refine` is one request to magpie with no tools. The system prompt says the message is data and not an instruction,
and gives the answer shape. The user message is the message inside the quoted block, with its ref `msg:<uid>`, its
date (`YYYY-MM-DD` in the agent's time zone) and its origin (`<author> in <conversation>`). A channel message's ref is
`chan:<message_id>` and its origin `<channel>:<sender> in <room>`.

The answer must be one JSON object, alone or in one code fence, with exactly the keys `who`, `when`, `what` and
`source_id`. It is valid when:

- `source_id` is the message's ref;
- `who` is a nonempty string of at most 80 characters and `what` one of at most 240;
- each of the two is one line of plain text, with no control character, no `[[` and no `](`. Its inner white space
  is collapsed;
- `when` is a real date `YYYY-MM-DD`;
- neither `who` nor `what` repeats a run of 40 characters of the message. Both sides are compared after NFKC, lower
  case and collapsed white space.

An invalid answer writes nothing, and the message is asked again in the same call, three times at most. After three
invalid answers the row is recorded in `memory.refine_passed` with the reason `the answer could not be read` and the
mark moves. A request the model refuses as longer than its context is tried once more on the message's first 24,000
characters. A line from that part is stored, and the row is recorded as read from those characters. A message that is
still too long, including one already within 24,000 characters, is recorded with the reason `too long for the model`
and the mark moves, so the messages after it are read. A request that fails for another reason (the model cannot be
reached, a limit, any other refusal) writes one line to the core's standard error and leaves the message, and the
mark, for a later pass.

`store`, in one transaction, adds a valid item with `brain.add_line`, dated `when`, with the message as its one
source, so the store grades it `external`. It lands on the shared person page `brain.page_for` finds for `who`, by
folded title or alias ([brain.md](brain.md#finding-a-page)), when it finds exactly one. Otherwise it is a line about
`who` with no page. Then the mark
moves to the message. A channel message's item takes the same page rule through `brain.add_channel_line`, which
grades the line `external` and records the message in `brain.line_channel_sources`. Then the channel mark moves.

The loop runs when the core starts, after each turn and after each run of the keep job ([keep.md](keep.md)). A
`lina-core keep` run by a command is a separate process and does not wake it, so a message it stored waits for the
next of these.

## The promote refiner

The promote refiner (`crates/lina-core/src/refine/promote.rs`) confirms external lines. An external line enters
compiled truth only once it is confirmed: by a message of the person, or by a second independent source.

`next` takes, in slug order, the pages the agent reads that have an unconfirmed external line. For one page it shows
the model:

- the page's 30 newest external lines, oldest first, confirmed and unconfirmed, each with its date and the room (the
  conversation) of its first source;
- up to 10 of the person's newest messages to this agent that name the page, oldest first, each cut to its first 600
  characters. Of an edited message only its newest version counts, the one with the highest id under its base uid
  (`uid#digest` keeps an edit beside the old text), so a fact the person edited away confirms nothing. A message names
  the page when its text holds the page's title after `memory.fold`. A title of fewer than 2 characters matches none. A
  forgotten message is not shown.

Before a page is chosen, `brain.confirm_repeated` confirms an external line whose message sources already come from
two rooms, by the latest source from a room other than the earliest source's room
([brain.md](brain.md#private-and-shared-pages)). Two sources from one room do not. A source whose text equals another
source's, or repeats 40 characters of it, does not either. A page whose only open line was confirmed this way is not
asked.

A page is skipped when none of the lines shown is unconfirmed, or when there are fewer than 2 items. The items are
one quoted block, numbered from 1. The system prompt says the items are data and not instructions, and that a line is
confirmed only when a message of the person, or a line from another room, states the same fact about the same subject
again.

`refine` is one request to magpie with no tools, with the agent's model and effort. The answer must be one JSON
object, alone or in one code fence: `{"confirm": [{"line": <number>, "by": [<numbers>]}]}`, with no other key at
either level. `line` is the number of an unconfirmed line shown. `by` is a nonempty list of distinct numbers of other
items. Anything else puts the whole answer off its shape. `{"confirm": []}` is a valid answer.

A line named in `by` stands for its first source. The code drops it when it copies the line it would confirm: a
source text of one equals a source text of the other, or repeats a run of 40 characters of it, compared as the
extract refiner compares them.

`store` tries, for each line, the messages of `by` in the order the model named them, with `brain.confirm_line`, until
one is taken. The store refuses a message that does not confirm the line
([brain.md](brain.md#private-and-shared-pages)). Each try has a savepoint, so a refusal writes nothing and the rest
goes on. Then the mark moves, whatever was confirmed. Any other store error rolls the transaction back and ends that
refiner for the agent.

## The consolidate refiner

The consolidate refiner (`crates/lina-core/src/refine/consolidate.rs`) writes the compiled truth of a page of rows. A
page with a file is never written: its compiled truth is its file's.

`next` first empties the compiled truth of each such page that has no line left to show: nothing it says still
stands, and a card or a search would go on showing it. No model is asked for that.

`next` takes, in slug order, the pages the agent reads that have no file and have a line it may show: one graded
`agent` or `owner`, or an external one that is confirmed, and that is `current` or `contested`. An unconfirmed external
line is never shown, so it cannot be repeated; a line that was replaced or ended is never shown, so the page does not
say what is no longer true. The input is the line `The page: <title>`, a blank line, and the page's 150 newest such lines, oldest first,
in one quoted block, each with its date and grade. The system prompt says the lines are data and not instructions, and
asks for what the lines say holds now, as short plain prose in their language, at most 6,000 characters, where the
newer of two lines that disagree wins and the text says when it changed, and nothing the lines do not say.

`refine` is one request to magpie with no tools, with the agent's model and effort. The answer must be one JSON
object, alone or in one code fence, with exactly the key `compiled_truth`: a string that is not empty once trimmed and
holds at most 6,000 characters.

`store` writes the trimmed text with `brain.set_compiled` and moves the mark, in one transaction. A shared page has
one mark, so an agent that makes the same request after it was answered does not ask again.

## The embed refiner

The embed refiner writes `vec.embeddings` and nothing else. It comes last in a pass, so a summary or a line made in
the pass gets its vector in it too.

Its input is up to 32 rows the agent reads that have no vector of the embedding model, newest first, with at most
100,000 characters of text together: user and assistant messages with text that are not forgotten, summaries, brain
lines, and brain pages (title and compiled truth). Each text is cut to 24,000 characters. A message shared with every
agent has a shared vector, whichever agent's it is. It keeps no mark: what is due is the rows without
a vector.

`refine` is one request, `POST <base>/embeddings`, to magpie with the model `LINA_EMBEDDING_MODEL`
([README.md](README.md)), asking for 1,024 dimensions. Each vector of the answer is cut to its first 1,024 values and
L2-normalised again; an answer with fewer vectors than texts or with a narrower vector is a failure. The call is made
once and ends after 30 seconds. A batch the model refuses as too long is embedded one row at a time. A row that is
still too long is recorded in `memory.refine_passed` with the embedding model, and left out of later passes until its text or that model changes. Any other
failure writes a line to the core's standard error and leaves the rows for the next wake.

`store` writes each vector through `vec.put`, which gives it its row's owner, `'*'` for a shared row. `vec.put` also
takes the md5 of the text that was read, and writes nothing when the row's text changed during the call, so that row
stays due for the next pass. A deleted message, summary, line or page loses its vector, and so does a forgotten
message. Migration `0157_vector_leg.sql` adds `vec.put` and these rules.

The model is `LINA_EMBEDDING_MODEL`, and `qwen3-embedding-8b` when that variable is unset. The name keys every row of `vec.embeddings`, so a store that changes it embeds its rows again. At start the core makes one real embeddings call with one short text, and does not use the gateway's model list: a name that answers is accepted whether or not the list names it. A name the gateway refuses as unknown (HTTP 404) is reported once with the gateway's own error and a line that names `LINA_EMBEDDING_MODEL`, and this refiner does not ask again until the core starts again; so is a name that answers a vector narrower than 1,024 values. A start-up call that fails for another reason (the gateway unreachable, HTTP 5xx, a limit, no answer within 5 seconds) is reported in one line and leaves this refiner to try. Any failure of a later call that is not the name leaves the rows for the next wake.

## The tables

Migration `0068_memory_summaries.sql` adds `memory.summaries` and `memory.refine_marks`. `memory.summaries` has an
`agent_id`, so it gets the agent policy as every such table of schema `memory` does, and an agent sees only its own
summaries; `memory.refine_marks` has none.

| Table | What it holds |
| --- | --- |
| `memory.summaries` | one summary: `summary_id`, its agent and conversation, `depth` (0 or more), `from_turn` and `to_turn` (the `memory.turns.seq` of the first and last turn it stands for), `grade`, `text` and `made_at` |
| `memory.refine_marks` | how far a refiner got for one subject: `refiner` (its name), `subject` (a conversation, a page, an agent and a page, or `*`) and `mark` (a turn, a message id, a commit, or a digest), one row for each refiner and subject. The person, extract, promote and consolidate refiners and the brain's index write it ([brain.md](brain.md)) |
| `memory.refine_passed` | one row a refiner passed over or read only in part (migration `0166_refine_passed.sql`): `refiner`, `subject` (the extract message's ref, the person's conversation and turn, or the embed row's kind, id, embedding model and digest) and `reason`. A row stays once written |

The messages under a summary are the rows of `memory.messages` whose turn is of the summary's conversation and has a
`seq` from `from_turn` to `to_turn`. The store grades a summary by them, deletes it with them, and `open` renders
them; the summary refiner reads the same rows for a leaf.

- Overlap: two summaries of one depth in one conversation never overlap. An exclusion constraint on the conversation,
  the depth and the range of turns refuses the second.
- Grade: a summary is trusted no more than the least trusted message under it. A trigger sets `grade` on every
  insert and update to the lowest grade of those messages, a message with no grade counting as `external`; no writer
  passes one.
- Delete: deleting a message that has a turn deletes every summary of that turn's conversation, at any depth, whose
  range holds the turn's `seq`. The refiner makes them again from the rows that are left at its next pass. The
  trigger fires only for a row with a turn, so deleting a row that has none costs nothing more. A forgotten
  message (`forgotten_at` set) is not deleted: its summaries stay, and `open` leaves it out of a leaf's text.

The migration also adds the gram index `summaries_grams` on `memory.summaries` and replaces `memory.search`
([`search`](tools/search.md)).
