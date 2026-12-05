# `open`

`open` returns the text behind the `ref` of a [`search`](search.md) hit. A `msg:<uid>` ref returns the message, with its role, date and grade,
at most 25,000 characters per call. `at` is a character position; while text remains, `next` is the position to pass
for the rest, and the pages join to the whole text. The row is read with the agent's rights, so a message that is
neither the agent's own nor shared answers that it is not readable.

A `sum:<id>` ref opens a summary of older turns ([refine.md](../refine.md)) and returns its kind `sum`, its depth,
date (when it was made) and grade. Its text is what the summary stands for, rendered by the store and paged by the
same single character position. At depth 0 it is the messages under the summary that are not forgotten, in turn
then message order, each as a line `[msg:<uid>] <role>` followed by its content and a line `call <name> <arguments>`
for each tool call it made. Above depth 0 it is the summaries one depth down whose range lies inside its range,
oldest first, each as a line `[sum:<id>]` followed by its text. A blank line separates them. Another agent's summary
answers that it is not readable, as a message does.

A `line:<id>` ref opens a line of a brain page ([brain.md](../brain.md)) and returns its kind `line`, its date
(`YYYY-MM-DD`), grade, its page's ref `page:<slug>` (null for a line no page claims yet), its text, and `state` (`current`, `replaced`, `ended` or `contested`), and `sources`, the
`msg:` refs of its sources that the agent may read and that are not forgotten. A replaced line adds `replaced_by`, the
ref `line:<id>` of its successor (absent when the successor was deleted with its source), and `now`, the successor's
text, unless the successor is graded `external`: its own ref opens it inside the quoted block. An ended line adds
`ended_at` (UTC, `YYYY-MM-DDTHH:MM:SSZ`) and `end_reason`, and a contested one `contested_with`, the ref of the line it
disagrees with. A `page:<slug>` ref opens a brain page
and returns its kind `page` and title; its text is the page's compiled truth, then a blank line and its lines, oldest
first, each as `[line:<id>] <date> <grade> <text>`. A replaced line is listed with its state in place of its text,
`[line:<id>] <date> <grade> replaced by line:<id>`, and an ended one as `[line:<id>] <date> <grade> ended <date> <reason>`;
a contested one has `contested with line:<id>` before its text. Opening a person's shared page adds `own`, the ref of the caller's
own page about the same person, when that page exists. Opening the caller's own page adds `shared`, the ref of the
shared page, when that page exists. The value is the ref to pass back to `open`. A page that is not a person's, and a
person's page whose other page does not exist, carries neither. Both are paged as a message is. Another agent's
private line or page answers that it is not readable.

A message or a line graded `external` ([search.md](search.md#external-hits)) has no `text` key. Its page of text is
under `external`, inside the quoted block, labelled with its ref, date and origin; the other keys stay, and `next`
counts characters of the raw text, so the pages still join. A page lists an external line as
`[line:<id>] <date> external` without its text; its own ref opens it inside the block.

A `goal:<uuid>` ref opens a goal and returns its kind `goal`, the date it last changed in UTC (`YYYY-MM-DDTHH:MM:SSZ`),
and grade `agent`. A `todo:<uuid>` ref opens a to-do and returns its kind `todo`, the date of its state, and its grade
(`owner` when the person opened it, otherwise `agent`). A `decision:<integer>` ref opens a decision and returns its
kind `decision`, the date it was recorded, and its grade, which says who made it (`owner` the person, `agent` the
agent's assumption, `default` the default). The text of each is the text search indexes, the whole text, paged as a
message is. Every agent may open every work row. A missing id answers that it is not readable. `goal:` followed by a
title that is not an id opens the goal of that title, under its own `goal:<uuid>` ref; when several goals have that
title it answers with their refs under `goals`. A ref that does not parse answers that it is not a reference, and that
answer names `goal:`, `todo:`, `decision:` and `file:` too.

A `file:<run>/<name>` ref opens a file that a proven or accepted run handed in, by the name its result gives
([goal.md](../goal.md#a-turn-stands-alone)). It returns its kind `file`, its goal's ref `goal:<uuid>`, its size in
`bytes`, and its text, paged as a message is. Only the agent that keeps the run's goal may open it, from the goal's
session or from its conversation with the person; for any other agent, as for a run that was not proven, it is not
readable, and the Desk gives it what is shared there. A file of more than 8 MiB is kept in the large-file store, and
`open` answers with its size and that it is on the Desk. A file that is not UTF-8 text answers that it is not text.
