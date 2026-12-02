# `open`

`open` returns the text behind the `ref` of a [`search`](search.md) hit, `msg:<uid>`, with its role, date and grade,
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
(`YYYY-MM-DD`), grade, its page's ref `page:<slug>` (null for a line no page claims yet), its text, and `sources`, the
`msg:` refs of its sources that the agent may read and that are not forgotten. A `page:<slug>` ref opens a brain page
and returns its kind `page` and title; its text is the page's compiled truth, then a blank line and its lines, oldest
first, each as `[line:<id>] <date> <grade> <text>`. Both are paged as a message is. Another agent's private line or
page answers that it is not readable.
