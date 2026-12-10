# LINA's engine

`engine/` is LINA's agent engine: an independent fork of [oh-my-pi](https://github.com/can1357/oh-my-pi) (forked at commit `e8c09171198f8efaff4aefd54c8ce892a529b742`, version `19.4.6`), MIT-licensed (`engine/LICENSE`), maintained directly for LINA with its own bun workspace (`engine/package.json`) and Cargo workspace (`engine/Cargo.toml`).

## Build

From `engine/` after `bun install`:

| Build | Command | Output |
| --- | --- | --- |
| Development | `bun lina/build.ts` | host native add-on (`local` cargo profile) + `packages/coding-agent/dist/lina-engine` |
| Release | `bun lina/build.ts --release` | `release` cargo profile + binary |

Requires bun >= `1.4.4`, rustup (`engine/rust-toolchain.toml`), and cmake. Cross-build targets are not used; each supported target (`darwin-arm64`, `linux-x64`, `linux-arm64`) builds on its own OS.

## The boundary

Core and engine are two processes communicating solely over engine stdin/stdout as UTF-8 JSON-line frames (`<= 64 MiB` per line, `type` string). Engine `stderr` is drained separately (last 4 KiB redacted into core failure logs). Protocol version is `1` (`hello` -> `open`); version mismatches abort with error `version`. Core implementation lives in `crates/lina-core/src/wire/` (`frame`, `session`, `pump`, `lines`, `kept`).

## Frames the engine sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `hello` | `version` | Engine started (always first). |
| `line` | `line` | Append one session line to store immediately. |
| `rewrite` | `from`, `lines`, `size` | Replace lines `[from..]` cleanly with byte-size check. |
| `tool_call` | `id`, `call`, `tool`, `arguments` | Run host tool; core responds with `tool_result`. |
| `ask` | `id`, `call`, `tool`, `arguments`, `tier` (`read\|write\|exec`), `targets?`, `server?` | Gate an engine or MCP tool call; core responds with `verdict`. |
| `mask` | `id`, `texts` | Redact engine tool output texts before model sees them (`masked`). |
| `piece` | `answer` (assistant timestamp ms), `text` | Streaming text delta (`"\n"` between text blocks). |
| `usage` | `model`, `input`, `output`, `cache_read`, `cache_write`, `cost?`, `started_at`, `duration_ms`, `first_token_ms?`, `failed` | Model call usage/timing for every completed, stopped, or failed assistant call. |
| `read` | `tool`, `call`, `kind` (`file\|web_page\|tool_result`), `source`, (`text` or `sha256`+`bytes`) | File/page/MCP/web_search ground record (`<= 8 MiB` inline text, larger digested). |
| `settled` | `says`, `outcome` (`completed\|stopped\|failed`), `error?` (`message`, `status?`, `retry_after_ms?`, `model_call?`, `images?`) | Turn finished; reconciles counted `say`/`retry` frames. |
| `held` | none | Paused cleanly before next top-level model request after `hold`. |
| `error` | `name` (`version\|malformed\|unknown_frame\|failed`), `message` | Fatal engine error; process exits. |

One invented example of each:

```json
{"type":"hello","version":1}
{"type":"line","line":"{\"type\":\"message\",\"role\":\"user\",\"text\":\"Is the build green?\"}"}
{"type":"rewrite","from":0,"lines":["{\"type\":\"message\"}"],"size":19}
{"type":"tool_call","id":"c1","call":"call_1","tool":"search","arguments":{"query":"build status"}}
{"type":"ask","id":"a1","call":"call_2","tool":"write","arguments":{"path":"[release/notes.md]","content":"Ship it."},"tier":"write","targets":["/srv/build/release/notes.md"]}
{"type":"mask","id":"m1","texts":["1:db postgres://reader:invented@db.example/app"]}
{"type":"piece","answer":"1767225600000","text":"The build is "}
{"type":"usage","model":"example-large","input":1200,"output":85,"cache_read":0,"cache_write":0,"cost":0.0049,"started_at":1767225600000,"duration_ms":2300,"first_token_ms":410,"failed":false}
{"type":"read","tool":"read","call":"call_1","kind":"file","source":"/srv/work/notes/plan.md","text":"The plan.\n"}
{"type":"settled","says":1,"outcome":"failed","error":{"message":"429 slow down","status":429,"retry_after_ms":120000}}
{"type":"held"}
{"type":"error","name":"unknown_frame","message":"no frame is named \"pause\""}
```

## Frames the core sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `line` | `line` | Replay stored session line after `hello` and before `open`. |
| `open` | `version`, `system_prompt`, `tools`, `models`, `model`, `effort` (`none..max`), `session`, `mcp_servers`, `tool_limit?`, `env?`, `ended_lines?` | Open session with fixed system prompt, host tool schemas, gateway models, MCP servers ([mcp.md](mcp.md)), and turn env. |
| `say` | `text`, `images?`, `when` (`now\|after`), `notes?` | User input (with `notes` on turn opening only). Images are normalized to `200..1568` px / `<= 500 KiB` when supported. |
| `stop` | none | Abort active turn and queued unstarted `say` frames; settles as `stopped`. |
| `hold` | none | Pause before next top-level model request once background commands finish; responds `held`. |
| `retry` | `images?` (`false`) | Retry failed turn without re-adding user row or re-running completed tool calls. |
| `tool_result` | `id`, `text`, `is_error` | Host tool response. |
| `verdict` | `id`, `verdict` (`allow\|block`), `reason?` | Approval decision for `ask`. |
| `masked` | `id`, `texts` | Redacted strings from `crate::redact` for `mask`. |

One invented example of each:

```json
{"type":"line","line":"{\"type\":\"message\"}"}
{"type":"open","version":1,"system_prompt":"You are the build helper.","tools":[{"name":"search","description":"Searches the notes.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}],"models":[{"id":"example-large","api":"openai-completions","base_url":"http://127.0.0.1:4000/v1","api_key":"invented-key","context_window":200000,"max_output":8192,"reasoning":true,"images":true}],"model":"example-large","effort":"medium","session":"0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d","mcp_servers":[{"name":"notes","command":"notes-mcp","args":["--read-only"],"env":{"NOTES_DIR":"/srv/notes"},"timeout_ms":10000},{"name":"tracker","url":"http://127.0.0.1:4100/mcp","headers":{"Authorization":"Bearer invented-key"}}],"tool_limit":60,"env":{"DEPLOY_TOKEN":"invented-token"},"ended_lines":12}
{"type":"say","text":"Is the build green?","images":["data:image/png;base64,aGVsbG8="],"when":"now","notes":"Today: Thu 2026-01-01."}
{"type":"stop"}
{"type":"hold"}
{"type":"retry","images":false}
{"type":"tool_result","id":"c1","text":"The last build passed.","is_error":false}
{"type":"verdict","id":"a1","verdict":"block","reason":"The folder holds the release."}
{"type":"masked","id":"m1","texts":["1:db postgres://reader:***@db.example/app"]}
```

## Session termination & errors

Closing stdin lets a healthy engine exit cleanly within stop grace before the core kills its process group and child sessions (`SIGTERM`/`SIGINT` kills all live engines). Protocol/process errors: `malformed`, `unknown_frame`, `version`, `out_of_order`, `no_hello` (60s), `exited`, `unsettled` (5s), `engine`, `size`, `reopened` (internal compact reopen), `store`. HTTP 429 failures emit rate-limit metadata.

## The engine's environment

Core spawns engines in an isolated process group inheriting only `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, and `TMPDIR` (set to `LINA_HOME/scratch/<conversation>` for app conversations). Protected credential env vars (`LINA_STORE_*`, `LINA_APP_TOKEN`, `MAGPIE_API_KEY`, `LINA_LARGE_FILES_*`, `LINA_PUSH_VAPID_PRIVATE_KEY`, `LINA_SECRETS_TOKEN`, `OP_*`) stay stripped even from `env`. `LINA_ENGINE_HOME` points to `LINA_HOME/engine`.

## The `lina` entry

`lina-engine` (`engine/lina/bin.ts`) bypasses the interactive CLI, TUI, and mode machinery and requires `LINA_ENGINE_HOME` plus the `lina` subcommand. Tool calls emit `ask` unconditionally (never bypassing policy) except read and noop calls handled locally; the shell tool inherits `tool_limit`; `file_path` arguments resolve relative to the working folder or `TMPDIR` without expanding home shortcuts. `lina-core data lines` backfills historical messages to `memory.session_lines`, and `lina-core data read-back --engine <lina-engine>` validates round-trip decoding.

## Cut over a database

Run these steps once on a database that holds conversations with message rows and no session lines. On a live instance, wait for the owner's yes before you start. The core has no turn loop of its own, so the only way back is the backup of step 2 and the release that ran before ([The way back](#the-way-back)). Steps 2 to 7 use the store owner connection (`LINA_STORE_OWNER_DSN`), because `lina_app` does not see every row.

1. Stop `lina-core` and everything else that writes to the database. Any row written during the cut-over makes the comparison in step 6 fail.
2. Back up the database with `pg_dump --format=custom --file <backup> <database>`. `lina-core storage backup <folder> --forge <git url with {repo}>` writes the same custom-format dump at `<folder>/<UTC date>/db.dump`, along with bundles of the Desk repositories ([storage.md](storage.md)). Keep the binaries and `skills/` of the previous release.
3. Migrate the store with the new release by running `lina-core migrate`. `lina-core serve` does not run migrations, and `lina-core data lines` needs the `memory.session_lines` table.
4. Record the data before backfilling: `lina-core data report before.json`.
5. Backfill session lines: `lina-core data lines`.
6. Compare before and after: `lina-core data report after.json --before before.json`. The command exits `0` only when the verdict is `only additions`.
7. Check every agent's conversation through the real engine: `lina-core data read-back --engine <lina-engine>`. It exits `1` if any check fails.
8. Start `lina-core serve --listen <addr> --engine <lina-engine>` (with the instance's flags) and anything else stopped in step 1.

### The way back

Use this procedure if step 6 or step 7 fails, or if the new release does not serve as expected.

1. Stop `lina-core` and everything else connected to the database. PostgreSQL cannot drop a database with open connections.
2. Drop the database, then restore the backup from step 2 using the owner role (`LINA_STORE_OWNER_DSN`):

   ```sh
   pg_restore --create --dbname postgres <backup>
   ```

   `--create` recreates the database with its grants. Never pass `--no-owner`, so each schema keeps its owner role. Nothing remains of the migrations the new release applied.
3. If the instance uses a Desk forge, run `lina-core storage check --forge <git url with {repo}>` ([storage.md](storage.md)). Commits and large files written after the backup stay in the forge and the object store; the check lists them and they harm nothing.
4. Start the previous release with its previous flags and anything else stopped in step 1.

Every database row written after the backup is lost, including messages, turns, and work created on the new release. Roll back early, or not at all.

## Turns, goals, and subagents

- **App & routine turns**: re-open `memory.session_lines`, prepend calendar/setup/skill/goal notes to the opening `say`, support mid-turn `now` steers and queued `after` turns, persist outputs, and retry transient gateway errors (`429`/5xx/network, dropping images cleanly when refused). Long finished tool results are truncated cleanly using `ended_lines`.
- **Goal turns (`A goal's turn`)**: open empty sessions with library skills only in `notes`; host tools ask via `verdict` (`allow`/`block`) and write decisions/cards/results atomically (`questions.md`).
- **What the core answers**: enforces read/write/exec policy ([redact.md](redact.md)), rejects non-JSON args and file reads above size caps, enforces round/turn output limits, opens approval cards (`ask -> block` ends the waiting tool path cleanly while persisting card state), and records `usage`, `read`, `piece`, `assistant`, and `tool_result` rows.
- **Subagent runs**: start on a claimed task folder, restrict tools to `artifact` + engine tools, reject network/policy violations, stream outputs into the run record, and renew the runner lease until ended.
- **One process per turn**: each turn spawns a dedicated engine process on the shared `LINA_ENGINE_HOME` (so the ~130 MB native add-on is extracted once).

## CI, sign-in bans, and silent startup

- `.github/workflows/engine.yml` builds native add-ons on Linux x64/arm64 + macOS arm64 and runs `bun run check:ts`, `bun test lina/test`, and `ci:test:ts:*` buckets; `ci.yml` runs Rust `engine_contract` and `engine_goal` against the compiled binary.
- **No provider sign-in or outbound startup requests**: models arrive solely via `open` pointing at the configured gateway; `engine/lina/checks/provider-login.ts`, `engine/lina/test/no-provider-login.test.ts`, and `engine/lina/test/startup-requests.test.ts` fail if any OAuth login path, stored provider token, Claude Code header imitation, or pre-call network request appears.
