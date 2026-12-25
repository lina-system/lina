# Mock gateway (`lina-mock-magpie`)

LINA requires a Magpie model gateway to run. `lina-mock-magpie` (`tests/mock-gateway`) stands in for the Magpie gateway during local development and automated tests by serving scripted OpenAI, Anthropic, and Responses SSE streams at `MAGPIE_BASE_URL` (`--play` reads per-request scripts on loopback).

## Script steps (`script.json`)

| Step | Effect |
| --- | --- |
| `{"say": [...]}` | streams text chunks (`[next]` splits chat bubbles) |
| `{"call": [{"name", "arguments"}]}` | emits `call_<step>_<idx>` tool calls |
| `{"slow": {"chunks", "pause_ms"}}` | pauses between chunks (for steer/stop tests) |
| `{"fail": <status>}` / `{"refuse": {status, body, headers?}}` | HTTP error (`408`/`429`/`5xx` retry up to 3x; `400` fatal) |
| `{"parts": {"parts", "usage?", "model?"}}` / `{"hold": [...]}` / `"cut"` | ordered mixed deltas (each chunk names `model` when given), open hang, or premature EOF |

Embeddings (`/embeddings`) return `404` on CLI; engine tests set `LINA_MOCK_MAGPIE`. A test sets the vectors with `embeddings`, the `usage` a reply carries with `embedding_usage`, and reads every request with `embedding_requests`. The core reads `/magpie/quotas` on a timer, so it takes no scripted reply: it returns `404` until a test sets the answer with `quotas`, and `quota_requests` lists its requests. `/magpie/accounts`, which every quota read asks for, returns `404` until a test sets the answer with `accounts`.

## `scripts/mock-core.sh`

Starts a throwaway PostgreSQL (`pgvector`) instance, runs migrations, and launches `lina-mock-magpie` plus `lina-core serve --engine <lina-agent-runtime>` (passing `LINA_CORE_URL`, `LINA_APP_TOKEN` and `LINA_STORE`, the store's socket folder, to an optional wrapped command and cleaning up on exit). The store uses the C locale, so the script starts under any `LANG`. CI runs it for `apps/web/tests/core-talk.spec.ts` ([CI](../development/ci.md)):

```sh
scripts/mock-core.sh -- npm --prefix app run dev
```
