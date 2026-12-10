# Context compression

Conversation context tracking lives in `memory.conversations` (`0071_conversation_context.sql` columns: `cover`, `place`, `place_running`, token/turn counters).

## Triggers

Compression triggers when:
1. Context usage exceeds `3/4` of the model's context window.
2. Cached state is marked `stale`.
3. Engine turn fails with HTTP `400`/`413` `context_length_exceeded` (triggers synchronous retry after compression).

## Cover and Place

- **Cover**: keeps a sliding tail up to `72,000` tokens intact while summarizing evicted history prefix.
- **Place**: maintains workspace/location orientation summary; gated by `compact` / `place_running` to avoid duplicate concurrent runs.
