# `open`

`open` returns the text behind the `ref` of a [`search`](search.md) hit, `msg:<uid>`, with its role, date and grade,
at most 25,000 characters per call. `at` is a character position; while text remains, `next` is the position to pass
for the rest, and the pages join to the whole text. The row is read with the agent's rights, so a message that is
neither the agent's own nor shared answers that it is not readable.
