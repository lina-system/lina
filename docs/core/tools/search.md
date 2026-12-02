# `search`

`search` finds what was said earlier in the agent's own conversations and in the messages shared with every agent
(`scope = 'agents'`); another agent's private rows are never among its hits. The query is split at white space, and a
word matches a text that holds it as a substring after both are put in NFC and lower case, so two Korean characters
match inside a compound word. One trailing Korean particle is removed from a word when two characters or more remain.
Rows holding more of the words come first, then the newest. A call returns up to 10 hits, `limit` up to 50, each
with its `ref` (`msg:<uid>`), kind, date, grade and a 240-character excerpt. Tool rows are not searched.

The agent's own summaries of older turns ([refine.md](../refine.md)) are searched beside its messages and ranked with
them by the same rule. Such a hit has the ref `sum:<id>`, kind `sum`, the date the summary was made and its grade;
[`open`](open.md) on it gives what it stands for. A leaf is made from every row of its turns, tool rows included, so
a summary hit may hold what a tool returned.

Migration `0057_memory_search.sql` adds `memory.grams`, every one- and two-character window of the folded text, a GIN
index on it over `memory.messages`, and `memory.search`, which runs with the store owner's rights so that the index
serves it and filters every row to the caller's own and the shared ones itself. Migration `0068_memory_summaries.sql`
adds the same GIN index over `memory.summaries` and replaces `memory.search` to return their hits; message hits come
out as before.
