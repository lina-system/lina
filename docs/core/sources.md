# Sources

`memory.sources` (`0192`) and `memory.spans` (`0195`) index external material read during sessions for provenance and re-reading without bloat.

- **Capture**: engine emits `read` frames for `web_fetch`, `web_search`, and MCP tool outputs; `lina-core` masks secrets and persists sources.
- **Large outputs**: payloads over `8 MiB` are stored by reference rather than inlined in conversation history.
- **Spans**: `add_span` records byte/line ranges referenced in responses or notes; `read_span` retrieves exact excerpts by span id.
