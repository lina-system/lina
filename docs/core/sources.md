# Sources

A source is an original an agent read outside the conversation: a web page, a file, a tool's result. The store keeps
it whole, used in the answer or not, so a later answer can cite it, a figure can be checked against it, and a changed
extraction rule can run again over it. A line of the brain can cite an exact passage of a source, a span, and the
store checks that passage by digest each time it is read. Migration `0192_sources.sql` adds the sources and
`0195_spans.sql` the spans and their functions.

## What a turn keeps

A tool that read an outside original leaves it beside its result, and the round ([talk.md](talk.md)) keeps it in
the transaction that stores the call's tool row, with that row as its `message_id`. The model, the hooks and the
stored tool row read the result as before: the original is never part of it. The code is
`crates/lina-core/src/sources.rs`.

| Tool | `kind` | `origin` | What is kept |
| --- | --- | --- | --- |
| [`read_file`](tools/read_file.md) | `file` | the path the file was found at | the whole text its pages are cut from, with no line numbers, masked as a page is. A UTF-16 file and a notebook are kept as the text their pages show |
| a fetch tool of an MCP server (`web_fetch_exa`, `web_fetch`) | `web_page` | the addresses of its `urls` or `url` argument, joined by a space | the text the server answered |
| any other MCP tool | `tool_result` | the tool's name as the model calls it | the text the server answered, or its structured content when it has no text |
| [`terminal`](tools/terminal.md), [`search_files`](tools/search_files.md) | `tool_result` | the tool's name | the result as the model would read it with no budget |

- A long result is shortened for the model ([tools.md](tools.md)); the source holds it whole. A page of a file is
  2,000 lines; the source holds the file.
- A file above 8 MiB is hashed as it is read and kept by reference, with the digest of its bytes.
- A call that failed (a result with an `error`), a call the core answered without running it, and an empty file or
  result keep nothing. A fetch call that names no address is kept as a `tool_result`.
- A NUL character in an original is kept as U+FFFD, since a text column holds none.
- On a turn on the engine ([engine.md](engine.md#a-turn-on-the-engine)), the engine's `read` keeps each file and page
  it read, and an MCP server's tool keeps what the server answered by the rules of the two MCP rows above, both through
  the engine's `read` frame. The text is masked as a file's is, and every secret value of the turn's MCP servers
  (their env and header values and stored sign-in) is masked too, in the text and in the origin. An answer that is only
  links to what the tool made keeps those links as the model reads them, and structured content that is a list
  or a single value is kept as the JSON the model reads.
- `search`, `open` and the other tools read LINA's own store or write, so they keep nothing. A reference in a
  message (`@file:`, `@url:`) and the person's own words are stored whole in the message itself and are not kept a
  second time. Nothing writes the kinds `pasted_text` and `channel_message` yet.

## The tables

| Table | What it holds |
| --- | --- |
| `memory.sources` | one original read in a turn: `source_id`, `agent_id`, `turn_id`, `message_id` (the stored message that carried it into the conversation), `kind`, `standing`, `origin`, `read_at`, `sha256`, `bytes` and `body` |
| `memory.spans` | one passage of a source: `span_id`, `source_id`, `agent_id`, `start_char`, `end_char` (Unicode characters counted from 0, the end excluded) and the `sha256` of the selected text |

- `kind` is `web_page`, `file`, `tool_result`, `pasted_text` or `channel_message`.
- `origin` is where it came from: the address, the path, or the tool's name.
- `standing` is who stands behind the original: `official`, `first_hand`, `secondary` or `anonymous`. It is NULL until
  something judges it.
- `sha256` and `bytes` are those of the original's UTF-8 bytes. A turn keeps an original once: the same `kind`,
  `sha256` and `origin` in one turn is one row.
- Both tables carry the agent policy, as `memory.messages` does: an agent reads only its own rows.
- `lina_app` may read, insert and delete a source, and never update one, so a stored original does not change. It
  reads spans and writes none.

## The 8 MiB rule

An original of 8 MiB or less is kept in `body`. A larger one has no body: its row holds `origin`, `sha256` and `bytes`
as its reference, until the large-file store holds the original ([README](README.md#storage)). The table refuses a row
whose `body` is NULL unless `bytes` is above 8 MiB (8388608), and the reverse. A span of a source kept by reference
cannot be made, and reading one gives `not_held`.

## The functions

| Function | What it does |
| --- | --- |
| `memory.add_span(source, start_char, end_char)` | the only writer of spans. It makes the span of that range of one of the caller's own sources and returns its id. It refuses another agent's source, a source kept by reference, a source whose body no longer matches its `sha256`, and a range that is empty or outside the body. The same range again returns the same span. The store takes the digest from the stored body, so the caller cannot make a span say what the source does not |
| `memory.read_span(span)` | returns `(state, text)` with the caller's rights, so a span of another agent gives no row. `state` is `ok` when the body still matches the source's `sha256` and the selected text still matches the span's; `mismatch` when either differs; `not_held` when the source is kept by reference. `text` is the selected text only when `ok`, else NULL: a changed original never returns other text |

Characters are counted in Unicode characters, not bytes, so an offset means the same for Korean text as for ASCII.

## The delete rule

Deleting a source is forgetting it. The delete removes its spans, and a line that cites a span of it goes with that span,
as a line goes with its message ([brain.md](brain.md#private-and-shared-pages)). A line that cites only a message stays.
Deleting the message that carried the source deletes the source the same way.

A line cites a span in `brain.line_sources.span_id` and carries a `use_state` ([brain.md](brain.md#the-tables)).
