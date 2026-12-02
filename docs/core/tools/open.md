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
