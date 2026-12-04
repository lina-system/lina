# Refine

The refine loop derives, off the turn path, what the stored rows hold for later. It has two refiners. The summary
refiner turns the older turns of a conversation into a tree of summaries that open back to their messages
([`open`](tools/open.md)) and that [`search`](tools/search.md) finds. The person refiner turns what the person states
to an agent into lines on the person's page ([brain.md](brain.md#the-person-refiner)). Every agent's prompt carries
that page, so a conclusion that holds a secret is never stored: one that `redact::file_content`
(`crates/lina-core/src/redact.rs`) would mask, a known token or key, a credential in a URL or a header, or a
secret-named assignment, is dropped before the verify call, and the mark still moves on.

## The loop

`lina-core serve` spawns one task for the loop beside its other tasks. The task runs a pass when the core starts,
then waits on `Services::refine`. The conversation task wakes it each time a turn ends, complete, failed or
interrupted. A wake that comes during a pass is kept, so the pass after it sees that turn. No turn waits for the
loop, and the loop runs no part of a turn.

A pass reads the agents of `work.agents` in `Store::shared`, in id order. For each agent it asks the summary refiner,
then the person refiner, for inputs until the refiner has none. One input takes three steps:

1. `next` reads the input from the rows, in one `Store::scoped` transaction for the agent.
2. `refine` does the model work while no transaction is open. The refiner decides what a failed call gives; when it
   leaves the input for a later pass, that refiner is asked for no more inputs of the agent until the next wake, so a
   call that keeps failing is not asked again in a loop.
3. `store` writes the output, and the refiner's mark when it keeps one, in a second `Store::scoped` transaction.

A refiner therefore runs with the agent's rights: it reads and writes that agent's rows only. The loop keeps no
queue and no state. What is due is recomputed from the rows at every `next`, so a core killed during a pass repeats
at most the one model call that was in flight, and its first pass after the restart makes that input again.

A store error in either transaction ends that agent's pass. The core writes `lina-core: the <refiner> refiner
stopped for agent <agent>` and the error to its standard error, and goes on with the next agent; the failed one is
tried again at the next wake, so a failing store is not asked in a loop. An error reading `work.agents` ends the
pass.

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

## The tables

Migration `0068_memory_summaries.sql` adds `memory.summaries` and `memory.refine_marks`. `memory.summaries` has an
`agent_id`, so it gets the agent policy as every such table of schema `memory` does, and an agent sees only its own
summaries; `memory.refine_marks` has none.

| Table | What it holds |
| --- | --- |
| `memory.summaries` | one summary: `summary_id`, its agent and conversation, `depth` (0 or more), `from_turn` and `to_turn` (the `memory.turns.seq` of the first and last turn it stands for), `grade`, `text` and `made_at` |
| `memory.refine_marks` | how far a refiner got for one subject: `refiner` (its name), `subject` (a conversation, a page, or `*`) and `mark` (a turn, a message id, or a digest), one row for each refiner and subject. The person refiner and the brain's index write it ([brain.md](brain.md)) |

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
