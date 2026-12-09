# The mock model

`lina-mock-magpie` (`crates/lina-mock-magpie`) serves scripted OpenAI/Anthropic/Responses SSE streams for `MAGPIE_BASE_URL` tests and dev sessions (`--play` reads per-request step specs over stdin-bound loopback).

## Script steps (`script.json`)

| Step | Effect |
| --- | --- |
| `{"say": [...]}` | streams text chunks (`[next]` splits chat bubbles) |
| `{"call": [{"name", "arguments"}]}` | emits `call_<step>_<idx>` tool calls |
| `{"slow": {"chunks", "pause_ms"}}` | pauses between chunks (for steer/stop tests) |
| `{"fail": <status>}` / `{"refuse": {status, body, headers?}}` | HTTP error (`408`/`429`/`5xx` retry up to 3x; `400` fatal) |
| `{"parts": {"parts", "usage?"}}` / `{"hold": [...]}` / `"cut"` | ordered mixed deltas / open hang / premature EOF |

Embeddings (`/embeddings`) return `404` on CLI; engine tests set `LINA_MOCK_MAGPIE`.

## `scripts/mock-core.sh`

Starts throwaway Postgres (`pgvector`), runs migrations, boots `lina-mock-magpie` + `lina-core serve --engine <lina-engine>` (with optional wrapped command receiving `LINA_CORE_URL` and `LINA_APP_TOKEN`, cleaned up cleanly on exit/SIGTERM):
```sh
scripts/mock-core.sh -- npm --prefix app run dev
```
