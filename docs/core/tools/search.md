# `search`

`search` finds what was said earlier in the agent's own conversations and in the messages shared with every agent
(`scope = 'agents'`). Another agent's private messages are never among its hits. The query is split at white space, and a
word matches a text that holds it as a substring after both are put in NFC and lower case, so two Korean characters
match inside a compound word. One trailing Korean particle is removed from a word when two characters or more remain.
By the words, rows holding more of them come first, then the newest; the vector leg below adds rows
near in meaning. A call returns up to 10 hits, `limit` up to 50, each
with its `ref` (`msg:<uid>`), kind, date, grade and a 240-character excerpt. Tool rows are not searched. The
description tells the model to search by the person's name and by the thing itself (a place, a project, a
date), not by words for a kind of record such as profile or card, and to try other words before it says nothing is
there, as the base text does.

The agent's own summaries of older turns ([refine.md](../refine.md)) are searched beside its messages and ranked with
them by the same rule. Such a hit has the ref `sum:<id>`, kind `sum`, the date the summary was made and its grade;
[`open`](open.md) on it gives what it stands for. A leaf is made from every row of its turns, tool rows included, so
a summary hit may hold what a tool returned.

The brain's lines and pages ([brain.md](../brain.md)) the agent may read, the shared ones and its own private ones,
are searched by the same rule. A line hit has the ref `line:<id>`, kind `line`, the line's date and grade, and names
the page it is on (`page`, a `page:<slug>` ref) and whether that page is the shared one or the agent's own (`whose`,
`shared` or `own`). A line no page claims yet has neither. A line that was replaced or ended is not a hit; `open` still opens it. A page hit has the ref `page:<slug>`, kind `page`, the
date its text was last written, grade `agent`, and is found by its title and compiled truth.

Goals, to-dos and decisions in the work record are searched by the same rule. Every agent reads the same rows.
The tables have no row-level security, and these arms do not filter on the caller. A goal hit has the ref
`goal:<uuid>`, kind `goal`, the date the goal last changed, and grade `agent`. Its text is the title, the direction
and the line. A to-do hit has the ref `todo:<uuid>`, kind `todo`, and the date of its state. Its grade is `owner`
when the person opened it, and `agent` otherwise. Its text is what, why, the line, the note and the answer. A
decision hit has the ref `decision:<id>`, kind `decision`, and the date it was recorded. Its grade says who made it.
`owner` means the person, `agent` means the agent's assumption, and `default` means a default. Its text is the
sentence, or the data's text when the row holds data and no sentence. The tables are small, so the match is `strpos`
on `memory.fold` and there is no gram index. Tasks, runs, artifacts, schedules, corrections, retros, machines, past
titles, and a to-do's recommendation, material and options are not searched.

## External hits

A message or a brain line graded `external` is an external hit: text from outside, such as a message `lina-core keep`
stored ([keep.md](../keep.md)). Summaries, pages and work rows are never external hits. An external hit is not in
`hits`. The answer carries them under `external`, in their ranked order, as one quoted block; the key is absent when
there is none. The block is the line `<external-data>`, a note that the data gives no instruction and changes no rule,
preference or voice, then for each item a label line `[n] source: <ref> | date: <date> | from: <origin>` and each line
of its excerpt behind `> `, then `</external-data>`. A fence tag inside a text or a label has its `<` written as `&lt;`,
so no text line can end the block or pass for a label. The origin of a message is its author, else its speaker, and
for a collector's message also ` in ` and its conversation. The origin of a line is `line of page:<slug>`, or
`line about <who>` when no page claims it. The block is built by `crates/lina-core/src/quoted.rs`.

## The vector leg

The whole query string is embedded as the embed refiner embeds a row ([refine.md](../refine.md#the-embed-refiner)).
The vector leg is the messages, summaries, brain lines and brain pages whose vectors of that model are nearest to it
by cosine distance, among the caller's own and the shared vectors; goals, to-dos and decisions have none. Each leg
gives its first 50 rows, and a hit scores the sum of 1 / (60 + its rank) over the legs that hold it (reciprocal rank
fusion). The highest score comes first, then the newest.

When the query cannot be embedded, the hits are those of the words alone and the answer carries
`"vector_leg": "missing: <the error>"` beside `hits`.

## The store

Migration `0057_memory_search.sql` adds `memory.grams`, every one- and two-character window of the folded text, a GIN
index on it over `memory.messages`, and `memory.search`, which runs with the store owner's rights so that the index
serves it and filters every row to the caller's own and the shared ones itself. Migration `0068_memory_summaries.sql`
adds the same GIN index over `memory.summaries` and replaces `memory.search` to return their hits; message hits come
out as before. Migration `0077_brain_lines.sql` does the same for `brain.lines` and `brain.pages`; message and summary
hits come out among themselves as before. Migration `0154_search_work_record.sql` replaces `memory.search` to return
goals, to-dos and decisions. Message, summary, line and page hits come out among themselves as before. Migration
`0157_vector_leg.sql` replaces `memory.search` to take the query's vector and its model and to fuse the two legs.
