# The Rust core (`lina-core`)

`crates/lina-core` is **LINA server**'s (`lina-server`) core binary. Agent-scoped data uses `Store::scoped` (`SET LOCAL lina.agent_id`); cross-agent work/dispatch uses `Store::shared` where Postgres RLS hides agent-private tables.

## Storage

- **DB**: Postgres (`LINA_STORE_DSN` for `lina_app` in `serve` / `storage check`; `LINA_STORE_OWNER_DSN` for `migrate` / `storage backup` / `keep` / `PATCH /agents/{agent}`).
- **Forge**: `--forge <git url with {repo}>` stores Desk repos (areas, `inbox`, `brain`) as git blobs up to 8 MiB (64 MiB without S3).
- **Large-file store**: `--large-files <S3 url>/<bucket>` (`--large-files-app`, `--large-files-region`, `LINA_LARGE_FILES_KEY_ID`, `LINA_LARGE_FILES_SECRET`) stores files > 8 MiB in `<bucket>` (work) and `<bucket>-brain` (brain) behind 1-hour presigned URLs.
- **Local `LINA_HOME`** (default `~/.lina`): staging (`artifacts/`, <= 4 GiB), caches (`desk/inbox/`, `status/`), scratch (`forge/` cleared on startup; `tool-results/` and `scratch/` TTL 30d), and setup (`mcp.json`, `mcp-tokens/`, `skills/`, `person/`, `profiles/`). Run backups with `lina-core storage backup` and check consistency with `storage check` ([storage.md](storage.md)).

## Updating a store

`lina-core migrate` applies pending SQL files from `services/store/migrations` via `LINA_STORE_OWNER_DSN` cleanly and refuses out-of-order lower numbers.

## `lina-core serve`

`lina-core serve --listen <addr> --engine <lina-engine>` serves `/api/lina/*` (`docs/api/{talk,work,board,push,settings,desk}-client.yaml`, `runner.yaml`):
- **Required env**: `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `LINA_APP_TOKEN` (`X-Hermes-Session-Token` or paired device token), `MAGPIE_API_KEY`.
- **Model and embedding env**: `MAGPIE_BASE_URL` (default `http://127.0.0.1:3425/v1`), `LINA_EMBEDDING_MODEL` (default `qwen3-embedding-8b`, probed on start and disabled cleanly on 404 or short vector), `LINA_HOME`, and optional `LINA_PUSH_VAPID_PRIVATE_KEY`.
- **Flags**: `--owner-agents`, `--owner-devices`, `--owner-login`, `--tailscale`, `--cors-origin`, `--forge`, `--large-files*`, `--hold` (`1800s`), `--spool` (`keep` every 5m via owner DSN), `--secrets` + `LINA_SECRETS_TOKEN` (`op` vault, `StandIn` when `LINA_CORE_STAND_IN` is set under `test-tools`), `--goal-driver off`.

## Parts

- [agents.md](agents.md): agent configuration and `lina-core agent set`
- [pages.md](pages.md): memory pages: the wiki index, pages, lines, and person refiner
- [channels.md](channels.md): `keep channels`, passes, and roster linking
- [compress.md](compress.md): turn compaction triggers and summaries
- [desk.md](desk.md): Desk forge APIs and draft/final workflows
- [devices.md](devices.md): work machine restart and sign-in actions
- [engine.md](engine.md): JSON-line protocol between core and `lina-engine`
- [events.md](events.md): WebSocket event ticket and live stream
- [goal.md](goal.md): goal sessions, driver loop, and goal tools
- [keep.md](keep.md): external message collector (`lina-core keep`)
- [lock.md](lock.md): single-core advisory lock and crash recovery
- [mcp.md](mcp.md): `LINA_HOME/mcp.json`, per-agent filters, and OAuth trust
- [mock.md](mock.md): `lina-mock-magpie` scripted gateway and `scripts/mock-core.sh`
- [notices.md](notices.md): one-line non-card agent notices (`talk.notices`)
- [pairing.md](pairing.md): device pairing codes and token management
- [point.md](point.md): card/report pointing messages in talk history
- [push.md](push.md): Web Push subscriptions and VAPID delivery
- [questions.md](questions.md): clarify, approval, and secret cards
- [redact.md](redact.md): exact and pattern secret redaction rules
- [refine.md](refine.md): summary, extract, promote, consolidate, and embed loops
- [reports.md](reports.md): `goals.report_items` reads
- [routines.md](routines.md): `lina-core routine set`, ticks, and nightly jobs
- [runner.md](runner.md): `lina-runner` polling, GPU matching, leases, and secrets
- [secrets.md](secrets.md): `op` vault backend and `lina-core secrets check`
- [settings.md](settings.md): versioned `public.settings` and device checks
- [sources.md](sources.md): immutable external originals and line citations
- [storage.md](storage.md): `storage backup` and `storage check`
- [talk.md](talk.md): talk routes, turns, briefing, references, and stop path
- [telegram.md](telegram.md): `lina-telegram` bridge client
- [tools.md](tools.md): host tool table and contracts
- [verify.md](verify.md): run verification, artifact storage, and plain subagent
- [voice.md](voice.md): `lina-core voice check` persona evaluation
- [goals.md](goals.md): the goals record: `goals.*` tables, functions, and `goals.items`
