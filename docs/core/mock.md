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
scripts/mock-core.sh -- npm --prefix apps run dev
```

### Browser specs that need a core

The specs in `apps/web/tests/` listed below skip themselves unless given a live core. Build the web app first (`npm --prefix apps run build`), build `lina-agent-runtime` (or set `LINA_AGENT_RUNTIME`), and pass `--workers=1` because Playwright projects share the core. Specs that mutate rows or consume a mock script in order (`goal-limit`, `goal-plan`, `notice-reply-core`, `core-report`) should run against a fresh core per run or project; `todo-detail-core` consumes `todo-detail-core.mock.json` across `--project=wide --project=phone` in order on one core.

```sh
scripts/mock-core.sh apps/web/tests/todo-detail-core.mock.json -- \
  sh -c 'cd apps && npx playwright test -c web/playwright.config.ts --project=wide --project=phone --workers=1 core-work.spec.ts -g todo-detail-core'
```

| Spec | Mock script | Extra requirements |
| --- | --- | --- |
| `core-talk.spec.ts` | matching script in `apps/web/tests/`: `reload-steer.mock.json`, `reload-stream.mock.json`, `attach-reply.mock.json`, `safe-retry.mock.json` | `scripts/mock-core.sh` (`LINA_CORE_URL`, `LINA_APP_TOKEN`, `LINA_STORE`) |
| `core-talk-goal.spec.ts` | `safe-retry.mock.json` | `scripts/mock-core.sh` (without a core, runs on HTTP fixtures) |
| `core-work.spec.ts` | default script; `todo-detail-core.mock.json`, `goal-limit.mock.json`, `state-word-once.mock.json`, or `stuck-card.mock.json` for those groups | `scripts/mock-core.sh` |
| `goal-plan.spec.ts` | default script | `scripts/mock-core.sh` |
| `core-activity.spec.ts` | default script | `scripts/mock-core.sh` |
| `core-report.spec.ts` | `report.mock.json` | `scripts/mock-core.sh` |
| `notice-reply-core.spec.ts` | `notice-reply-core.mock.json` | `scripts/mock-core.sh` |
| `core-settings.spec.ts` | default script | **owner's device** (`--owner-login`, `--owner-devices`, `--tailscale` whois stand-in); `LINA_DISPOSABLE_SETTINGS=1` (sends `X-Forwarded-For: 100.64.0.1`) |
| `core-nodes.spec.ts` | default script | **owner's device** (`--owner-login`, `--owner-devices`, `--tailscale` whois stand-in); `LINA_NODE_BIN` (built `lina-node`), `LINA_OWNER_DEVICE_FILE`, `LINA_KEEPERS=first,second` (two agents with `person.lina_agent` set to the first) |
| `numbered-reply.spec.ts` | none (`owner-core.ts`) | **Docker**; runs `cargo test --locked -p lina-core --test goals_suite` directly, which starts its own Postgres container and owner-device core |
| `oauth.spec.ts` | none (`owner-core.ts`) | **Docker**; runs `cargo test --locked -p lina-core --test goals_suite` directly, which starts its own Postgres container and owner-device core |
