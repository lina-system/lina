# Agent runtime (`lina-agent-runtime`)

> Architecture: [Agent runtime (Icarus)](../ARCHITECTURE.md#agent-runtime-icarus) · [Shared contracts](../ARCHITECTURE.md#shared-contracts)

`agent-runtime/` contains LINA’s agent runtime, an independent fork of [oh-my-pi](https://github.com/can1357/oh-my-pi) (forked at commit `e8c09171198f8efaff4aefd54c8ce892a529b742`, version `19.4.6`), MIT-licensed (`agent-runtime/LICENSE`), maintained directly for LINA with its own bun workspace (`agent-runtime/package.json`) and Cargo workspace (`agent-runtime/Cargo.toml`).

`lina-core` starts one `lina-agent-runtime` process per conversation turn or goal wake. The processes share `LINA_AGENT_RUNTIME_HOME` so the native add-on extracts once. `lina-node` starts a process for each worker run (#111). The agent runtime separates session state and cancellation. See #163 for worker bundles.

## Who runs a session

Five kinds of agent session meet this protocol, and they differ in which process sees a call, checks repeats and keeps the result. Every engine process is launched through `core/src/adapters/wire/pump.rs`; `core/src/talk/kept.rs` stores a core session's lines in the database through `core/src/talk/lines.rs`, and `core/src/adapters/wire/worker.rs` keeps a node run's lines in a journal file.

| Session | Launcher | Lifetime | Saved state | Call limits |
| --- | --- | --- | --- | --- |
| App turn | Core: `talk::run` through `talk::kept::start` (`core/src/talk/run.rs`) | One engine process per conversation turn. | Core: `talk.session_lines`, replayed into the next turn's engine; engine files under `LINA_AGENT_RUNTIME_HOME/sessions/<conversation>/` ([Process isolation](#process-isolation-and-lina-entry)). | Core: every call is an `ask` judged by the conversation's policy and counted by `talk/repeats.rs`; `tool_limit` from `serve --tool-limit`; no round limit, one round for a reset reply. |
| Goal wake | Core: `talk::run` through `talk::kept::start_fresh` | One engine process per wake. Each wake opens empty, with a fresh `[LINA goal]` digest ([goals.md](goals.md#goal-sessions-and-the-driver-loop)). | Core: the wake's message rows and the goal's records; its lines are not replayed into a later wake. | Core: asks and repeat counts as for an app turn; `round_limit` is what is left of 30 model requests (`goals::ROUND_LIMIT`), three for the final record. |
| Hosted child | The parent engine's `task` tool (`hostedSubagents` in `agent-runtime/lina/host.ts`) | Inside the parent's turn and process; it ends with its result. | None on disk; the parent session keeps the masked `task` result line ([Subagents](#subagents)). | The parent's `open.subagents` (`talk/subagent.rs`: depth 1, 4 at once, 30 answers each, 120 per turn); its calls are asked of whoever runs the parent and count toward the parent's turn. |
| LINA Worker session | Node: `drive::start` hands a `lina-engine` run to `engine::Session::start` (`services/node/src/drive.rs`, `engine.rs`), which launches it through `wire::worker` | One engine process per claim of a run. A later claim of the same run reopens from the journal. | Node: the run journal `<task folder>/<run>/session.jsonl`; at a usage limit it travels to the core with the working files for the next claim ([nodes.md](nodes.md#worker-engine-protocol)). The core gets activity, usage, `PROGRESS.md` and the end report, never session lines. | Node: it answers each `ask` itself, allowing every call except one to an MCP server, and counts no repeats; `round_limit` 30 (`goals::ROUND_LIMIT`); `tool_limit` and subagent limits from the poll reply (`core/src/serve/node/model.rs`); the run's wall time and lease. |
| Separate external tool | Node: the non-engine branch of `drive::start` runs the selected binary, including a [pinned external agent](nodes.md#current-worker-tools-confinement-leases-and-files) when explicitly selected. | One tool process per run. | The tool's own, in the run's private home under the node's `runs/<run>/`, which the sweep removes; the task folder and `RESULT.md` remain. | The tool emits no engine frames. For tools using the [model relay](nodes.md#placement-skills-and-secrets), the core counts requests routed through it in the run's ledger. The node enforces the run's wall time and lease. |

Compaction differs with the session ([Compaction](#compaction)): the core summarises an app conversation between turns, a goal wake shortens long tool text in place and the next wake starts from its digest, a LINA Worker session compacts itself inside its one long turn (`compaction: true`), and a hosted child is not compacted. An external tool compacts by its own rules.

## Build

From `agent-runtime/` after `bun install`:

| Build | Command | Output |
| --- | --- | --- |
| Development | `bun lina/build.ts` | host native add-on (`local` cargo profile) + `packages/coding-agent/dist/lina-agent-runtime` |
| Release | `bun lina/build.ts --release` | `release` cargo profile + binary |

Requires bun >= `1.4.4`, rustup (`agent-runtime/rust-toolchain.toml`), and cmake. Each supported target (`darwin-arm64`, `linux-x64`, `linux-arm64`) builds on its own OS.

Release jobs run `LINA_AGENT_RUNTIME_NATIVE_CARGO_PROFILE=ci bun lina/build.ts`. The `--release` flag always selects the `release` profile.

## Engine state

Stop the server and its engines before switching versions. Back up `LINA_AGENT_RUNTIME_HOME` with its permissions intact. Install the matching core and engine together.

On startup the engine uses `state/lina-agent-runtime` under `LINA_AGENT_RUNTIME_HOME`. If that directory exists, the engine leaves `state/lina-engine` and `state/omp` alone. Otherwise it renames `state/lina-engine` (the name before the program became `lina-agent-runtime`), or else `state/omp`, in place, or creates a new directory on a fresh install. If a move fails, correct the path or permissions and retry. The engine rejects a link or file where it needs a directory.

To roll back, stop the server and engines and back up the current state. If the upgrade moved the directory and the old path is absent, rename `state/lina-agent-runtime` back to the name the previous engine uses (`state/lina-engine`, or `state/omp` before that release) before starting the previous core and engine. If both directories exist, preserve both and check the backups before choosing which state to restore.

## Wire protocol (v1)

`lina-core` and `lina-agent-runtime` communicate solely over engine stdin/stdout as UTF-8 JSON-line frames (`<= 64 MiB` per line, `type` string). Engine `stderr` drains separately (last 4 KiB redacted into core failure logs). Protocol version is `1` (`hello` -> `open`); version mismatch aborts immediately with error `version`. Core implementation lives in `core/src/adapters/wire/` (`frame`, `session`, `pump`, `worker`, `servers`, `landlock`); `core/src/talk/` (`lines`, `before`, `kept`) stores and replays a core session's lines. The frames are defined once on each side: `core/src/adapters/wire/frame.rs` for the core and `agent-runtime/lina/frames.ts` for the engine. `scripts/ci/check_frame_drift.py` (run by the `Lint` job in CI) fails if a frame type or field exists on one side only. `agent-runtime/packages/wire` (`@lina-agent-runtime/wire`) is not this protocol: it holds types the engine's own packages share, such as rich text, a tool call's intent field and shell traces, and the `lina` entry imports no frame from it.

### Frames the engine sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `hello` | `version` | Engine started (always first). |
| `line` | `line` | Append one session line to store immediately. |
| `rewrite` | `from`, `lines`, `size` | Replace lines `[from..]` cleanly with byte-size check. |
| `tool_call` | `id`, `call`, `tool`, `arguments`, `subagent?` (`true`) | Run host tool; core responds with `tool_result`. `subagent` marks a subagent's call ([Subagents](#subagents)). |
| `ask` | `id`, `call`, `tool`, `arguments`, `tier` (`read\|write\|exec`), `targets?`, `server?`, `subagent?` (`true`), `search?` (`true`) | Gate an engine or MCP tool call, or a subagent's host tool call; core responds with `verdict`. `subagent` marks a subagent's call. `search` marks an ask about the files a running search found, which is not a call of its own. |
| `unasked` | `call`, `tool`, `arguments`, `subagent?` (`true`), `id?` | A call that failed before any `ask` or `tool_call` (an unknown tool, arguments its schema refused). A subagent's carries `id`, which the core answers with `counted` once it counted the call; the session's has none and gets no response. |
| `mask` | `id`, `texts`, optional `quote` (`source`, `count`), `files?` | Redact engine tool output texts before model sees them (`masked`). The string values of the tool calls a model writes are masked the same way before the session line and any later request keep them; numbers, booleans, nulls, and the arguments' shape stay as they are, and the tools run with the arguments as written. If the core does not answer within 20 seconds, each of those values is replaced by a note that it is not kept (lina#1157). With `quote`, the first `count` texts are outside text (a web page, a search result, an MCP tool's answer) and come back inside the core's quoted `<external-data>` block, every line marked (lina#575). `files` are the absolute paths the texts came from (a read's file, the files a search shows); the core reads each itself and masks the lines of its private key blocks (lina#297). |
| `piece` | `answer` (assistant timestamp ms), `text` | Streaming text delta (`"\n"` between text blocks). |
| `report_card` | `call`, `previous_call?`, `title`, `line` | The title and action line so far for a report. If the engine repairs a reused ID, the first frame with the new ID carries the old ID in `previous_call` so an interrupted draft stays cancelled. The core sends `report.card` until `message.started` replaces it with the saved report or `tool.failed` clears it. |
| `usage` | `model`, `input`, `output`, `cache_read`, `cache_write`, `cost?`, `started_at`, `duration_ms`, `first_token_ms?`, `failed`, `subagent?` (`true`), `selection?`, `reasoning_effort?`, `compaction?` (`true`), `cache?`, `request?`, `response_model?`, `failure?`, `status?` | Model call usage/timing for every completed, stopped, or failed assistant call, including each request of a subagent the `task` tool starts (`subagent: true`, no `first_token_ms`) and each summary request of the engine's own compaction (`compaction: true`, [Compaction](#compaction)). With `request_ids: true` in `open`, `request` is the UUID the HTTP request was sent under, in the header `x-lina-request`, and each HTTP request is a frame: one the engine sends again with a changed setting after a refusal, or after an empty answer, is a frame beside the one that replaced it. The node keeps the frame under that id; the relay does not pass the header on to the gateway. Without it, a message is one frame however often it was sent. `response_model` is the model id the gateway's response named, only when it named one; it can be the asked `model` echoed back and says nothing of a provider behind the gateway. A failed call carries `failure` (`not_served\|transient\|quota\|sign_in\|refusal\|malformed\|too_long\|unknown`, `agent-runtime/lina/failure.ts`) and `status`, the HTTP status the gateway itself gave. A worker run asks through the core's relay, which answers `502` for most failures and says the gateway's own status in `error.gateway` ([node API](../../contracts/openapi/platform-node.yaml)); `failure` and `status` are read from that for the record only. With no answer of the gateway, as when the relay could not reach it, there is no `status`. `unknown` covers a `429` that names no wait and a `404` without `model_not_found`. |
| `read` | `tool`, `call`, `kind` (`file\|web_page\|tool_result`), `source`, (`text` or `sha256`+`bytes`) | File/page/MCP/web_search ground record (`<= 8 MiB` inline text, larger digested). The first one that is not a `file` marks the turn: `talk.turns.outside_tool` and `outside_call` (lina#575). A subagent's reads arrive under the `call` of the `task` call that started it. |
| `noted` | `note_id`, `outcome` (`taken\|queued`) | The worker admitted a goal note into the active turn or queued it for the next one. |
| `steered` | `ack` | The engine finished queuing (or dropped at hold/stop) a `say` frame carrying `ack`. |
| `settled` | `says`, `outcome` (`completed\|stopped\|failed\|round_limit`), `error?` (`message`, `status?`, `retry_after_ms?`, `model_call?`, `images?`) | Turn finished; reconciles counted `say`/`retry`/`note` frames. |
| `held` | none | Paused cleanly after `hold`: no model request of the session or of any of its subagents will go out. Sent once. |
| `command_declared` | `call` | With `worker_commands: true`, a foreground bash request declared `timeout: 0` before the tool limit replaced it. This alone does not start a wait. |
| `command_started` | `call`, `until` | With `worker_commands: true` in `open`, the first observed live external process of a foreground shell call. `until` is the effective deadline in Unix seconds or `null` for no shell limit. The node matches the original call and bounds the deadline by the run wall time. |
| `detach_task` | `id`, `call`, `label`, `task`, `context`, `agent?`, `agent_prompt?`, `size?` | With `async_jobs: true` in `open`, hand a `detach: true` `task` spawn to the core so it survives the turn and restarts; core responds with `detach_accepted`. |
| `background_delivered` | `ids`, `delivered_at` | Acknowledges that queued `background_result` items were committed at a tool boundary before the next model request. The result of a detached [kernel cell](#code-kernel) takes the same way and is acknowledged under an id the engine made. |
| `subagent` | `id`, `agent`, `state` (`start\|end\|failed`), `model`, `tokens` | A subagent at its start and at its end ([Parts](#parts)). `model` is the id the engine asks, never one a reply named. `tokens` is the subagent's input and output so far. Sent only when `open` has `worker_activity: true`. |
| `subagent_progress` | `id`, `tokens`, `until?` | A running subagent answered a request, finished a tool or declared a long command (lina#1660). `tokens` is its input and output so far. `until` is in Unix seconds: the end of the part's own time budget or, without one and with `worker_commands: true`, the deadline `tool_limit` gives the latest `timeout: 0` command of the part that still runs. It is left out when there is neither. Sent only when `open` has `worker_activity: true`. |
| `retry` | `id`, `from`, `to`, `reason` (`unavailable\|check_failed\|low_confidence`) | The subagent `id` asks the model `to` from its next request on. Sent before that request, and only when `open` has `worker_activity: true`. |
| `error` | `name` (`version\|malformed\|unknown_frame\|failed`), `message` | Fatal engine error; process exits. |

Example frames (verified by `core/tests/engine_local/wire.rs`):

```json
{"type":"hello","version":1}
{"type":"line","line":"{\"type\":\"message\",\"role\":\"user\",\"text\":\"Is the build green?\"}"}
{"type":"rewrite","from":0,"lines":["{\"type\":\"message\"}"],"size":19}
{"type":"tool_call","id":"c1","call":"call_1","tool":"search","arguments":{"query":"build status"}}
{"type":"ask","id":"a1","call":"call_2","tool":"write","arguments":{"path":"[release/notes.md]","content":"Ship it."},"tier":"write","targets":["/srv/build/release/notes.md"]}
{"type":"mask","id":"m1","texts":["1:db postgres://reader:invented@db.example/app"]}
{"type":"piece","answer":"1767225600000","text":"The build is "}
{"type":"report_card","call":"call_plan","title":"Plan","line":"Read the"}
{"type":"usage","model":"example-large","input":1200,"output":85,"cache_read":0,"cache_write":0,"cost":0.0049,"started_at":1767225600000,"duration_ms":2300,"first_token_ms":410,"failed":false}
{"type":"read","tool":"read","call":"call_1","kind":"file","source":"/srv/work/notes/plan.md","text":"The plan.\n"}
{"type":"noted","note_id":"16d38cdc-50be-4cd8-b6bf-32768ca0e9a9","outcome":"taken"}
{"type":"steered","ack":"16d38cdc-50be-4cd8-b6bf-32768ca0e9a9"}
{"type":"settled","says":1,"outcome":"failed","error":{"message":"429 slow down","status":429,"retry_after_ms":120000}}
{"type":"held"}
{"type":"subagent","id":"0-Checker","agent":"research","state":"start","model":"example-small","tokens":0}
{"type":"retry","id":"0-Checker","from":"example-small","to":"example-large","reason":"unavailable"}
{"type":"command_declared","call":"build_1"}
{"type":"command_started","call":"build_1","until":1767225660}
{"type":"error","name":"unknown_frame","message":"no frame is named \"pause\""}
```

`round_limit` sets the maximum number of model requests in an open session. It must be a positive integer. Each retry counts. Before the next request would exceed the limit, the engine returns `round_limit` without an error. Sessions without the field keep their usual behavior. Subagents have separate limits.

Each subagent request writes one `public.model_calls` row on the parent turn, with purpose `subagent`. Its `usage` frame carries `subagent: true`, the actual model and reasoning effort, and the [selection rule or inheritance reason](model-uses.md#choose-a-model-for-a-direct-subagent). It leaves the parent's last usage, retry state and compaction count unchanged.

A `usage` frame carries `cache` only when the gateway reported prompt-cache facts for the request in its `usage.prompt_cache` object, and only the fields it reported: `provider` (where the gateway routed the request), `eligible_prefix_tokens` (the leading context a later request can reuse), `new_suffix_write_tokens` (the part of the cache writes that is new material), `write_micro_usd_per_mtok` (the write price in millionths of a US dollar per million tokens) and `expires_at` (epoch milliseconds). The engine derives none of them: not from token totals, not from a model's configured cost, which the core sets to zero, and not from the provider names the engine registers. Each request of a conversation then writes its `public.model_calls` row with the conversation's id and a `cache_evidence` object: the reported fields and the core process that sent it. A compaction placed in the prefix is kept as a time in `talk.conversations.compacted_at`, written by the same update that places it, so a turn that fails after compacting or a restart of the core loses none. `GET /api/lina/usage/cache-breaks` reads a break from those rows and times ([README.md](README.md)).

A file or page that a tool of the session reads is kept as a row of `memory.sources` when the tool row of its `call` is written, with the bytes read at the call and the same masking as the rest of the turn. A subagent's reads become sources of the turn that started it, linked to the tool row of the `task` call, so one `task` call with several subagents holds the sources of all of them.

### Frames the core sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `line` | `line` | Replay stored session line after `hello` and before `open`. |
| `open` | `version`, `system_prompt`, `tools`, `models`, `model`, `effort` (`none..max`), `session` (letters, digits and hyphens, starting with a letter or digit: it names a folder), `mcp_servers`, `tool_limit?`, `round_limit?`, `result_max`, `env?`, `subagents` (`depth`, `at_once`, `answers`, `turn_requests`, `models?`), `agents` (`name`, `description`, `prompt`, `route?` (`model`, `fallback?`)), `edit?` (model pattern to `apply_patch`), `worker_activity?`, `request_ids?` (`true`), `browser?` (`url`, `run`), `code_kernel?` (`memory_mib`, `cpu_seconds`, `detach_ms`), `compaction?` (`true`), `async_jobs?` (`true`) | Open session with fixed system prompt, host tool schemas and load modes, gateway models, MCP servers ([mcp.md](mcp.md)), the result bound ([Result bound](#result-bound)), turn env, the limits on its subagents, and the agents `task` offers beside the engine's own ([Subagents](#subagents)). `edit` gives the patch-format edit tool to each model whose id contains one of its patterns; the longest matching pattern wins, and every other model keeps the default edit tool. With `compaction` the engine compacts the session itself ([Compaction](#compaction)); without it the engine's compaction is off. `async_jobs` enables async `task` handoff via core-owned detached subagents for hosted conversation turns (`bash.autoBackground.enabled` stays `false` until shell jobs have durable ownership). `browser` gives the session a `browser` tool: `url` is the http or https base URL of a browser host, without a query or fragment, and `run` is the id of this session's run on it (1 to 200 letters, digits, `-`, `_`, `/` or `.`, but not `.` or `..`). Each call of the tool is sent to that host, its text comes back as outside text like a web page, and a page's screenshot comes back as an image. Without it the session has no `browser` tool. `code_kernel` gives the session the `kernel` tool with these limits ([Code kernel](#code-kernel)); without it the session has none. |
| `note` | `note_id`, `text` | A goal session's input to its worker. If the last turn settled in transit, the worker stays open for the next turn. |
| `say` | `text`, `images?`, `when` (`now\|after`), `notes?`, `may_end_empty?`, `ack?` | User input (with `notes` on turn opening only). Images normalize to `200..1568` px / `<= 500 KiB` when supported. `may_end_empty` lets the turn end on one empty model stop; without it the engine asks the model again for a final answer. When `ack` is set, the engine replies with `steered` carrying the same id once queued. |
| `stop` | none | Abort active turn and queued unstarted `say` frames; settles as `stopped`. The core sends no more of the answer from the moment it stops, and ends an engine that has not settled 1 s later, so a stop ends the turn within 5 s whatever the size of the answer. The stored reply keeps only the text the stream sent: the core marks the stop's place among what the engine reported, sends nothing after it, and cuts each answer line after it to the text sent before the line is stored, so no store, however slow, holds text the person was not shown. |
| `hold` | none | Pause before the next model request of the session once background commands finish, and before the next one of each running subagent; responds `held`. |
| `retry` | `images?` (`false`), `may_end_empty?` | Retry failed turn without re-adding user row or re-running completed tool calls. `may_end_empty` as on `say`, for a turn run again on a fresh engine. |
| `tool_result` | `id`, `text`, `is_error`, `note?` | Host tool response. The engine adds `note`, the core's own words, after `text` as a part of its own. |
| `verdict` | `id`, `verdict` (`allow\|block`), `reason?`, `note?` | Approval decision for `ask`. The engine adds the `note` of an `allow` after the tool's result as a part of its own. |
| `masked` | `id`, `texts` | Redacted strings from `crate::permissions::redact` for `mask`. |
| `counted` | `id` | The core counted the call of a subagent's `unasked` frame `id`. When the count ends the turn, `hold` comes first. |
| `detach_accepted` | `id`, `job_id?`, `error?` | Core accepted (with `job_id`) or refused (with `error`) a `detach_task` request. |
| `background_result` | `items` (`id`, `label`, `status`, `text`, `observed_at`, `queued_at`) | Detached job results queued for delivery at the next tool boundary after current tool results, never mid-generation. |

Example frames (verified by `core/tests/engine_local/wire.rs`):

```json
{"type":"line","line":"{\"type\":\"message\"}"}
{"type":"open","version":1,"system_prompt":"You are the build helper.","tools":[{"name":"search","load_mode":"essential","description":"Searches the notes.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}],"models":[{"id":"example-large","api":"openai-completions","base_url":"http://127.0.0.1:4000/v1","api_key":"invented-key","context_window":200000,"max_output":8192,"reasoning":true,"images":true}],"model":"example-large","effort":"medium","session":"0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d","mcp_servers":[{"name":"notes","load_mode":"discoverable","tool_modes":{"find":"essential"},"command":"notes-mcp","args":["--read-only"],"env":{"NOTES_DIR":"/srv/notes"},"timeout_ms":10000},{"name":"tracker","load_mode":"discoverable","url":"http://127.0.0.1:4100/mcp","headers":{"Authorization":"Bearer invented-key"}}],"tool_limit":60,"result_max":32000,"env":{"DEPLOY_TOKEN":"invented-token"},"subagents":{"depth":1,"at_once":4,"answers":30,"turn_requests":120},"agents":[{"name":"checker","description":"Checks one claim against the notes.","prompt":"You check one claim."}]}
{"type":"say","text":"Is the build green?","images":["data:image/png;base64,aGVsbG8="],"when":"now","notes":"Today: Thu 2026-01-01."}
{"type":"note","note_id":"16d38cdc-50be-4cd8-b6bf-32768ca0e9a9","text":"Include the release build."}
{"type":"stop"}
{"type":"hold"}
{"type":"retry","images":false}
{"type":"tool_result","id":"c1","text":"The last build passed.","is_error":false,"note":"Note: this is the third identical `search` call in this turn. A fourth will not run, and a fifth ends the turn."}
{"type":"verdict","id":"a1","verdict":"allow","note":"Note: this is the third identical `read` call in this turn. A fourth will not run, and a fifth ends the turn."}
{"type":"masked","id":"m1","texts":["1:db postgres://reader:***@db.example/app"]}
```

### Tool discovery

Each host tool in `open.tools` has a `load_mode`. Each MCP server supplies a `load_mode` for tools it reports at startup. Its optional `tool_modes` map overrides that default by original tool name, before the engine adds the server prefix.

The core chooses which host tools need a schema on every request. It only marks tools the session already has.

| Package | Essential host tools | Purpose |
| --- | --- | --- |
| Conversation | `clarify`, `goal_open`, `kind`, `open`, `remember`, `search`, `todo_open` | The tools in the basic conversation set, and `kind`, whose description the model sorts each message by ([kinds](kinds.md)) |
| Goal | `goal_set`, `open`, `plan`, `search`, `todo_open`, `verify` | Read evidence, plan the work, ask a question, and check the result |
| Worker | `lina_recall`, `lina_open` | The two reads in the worker contract (#163). See [current worker execution](nodes.md). |

An `essential` tool carries its schema on every request. The `tool_search` description lists the `discoverable` names in order. A query that matches several tools returns their names. A single match returns the tool's schema in the search result. The model calls that tool by its original name on the same execution path, with the same checks and approvals.

Each subagent builds its own catalog from the same tools as the parent. The list stays fixed for the session. A lookup adds a result after the prompt and earlier messages. Changes to an MCP server's list take effect on the next `open`.

### Subagents

A subagent that the `task` tool starts is its session narrowed (lina#582):

- **Model.** Unless a [worker route](#parts) applies, each task item can give a `size` of `S`, `M` or `L`. The engine looks up that key in `open.subagents.models`. Each entry supplies a model from `open.models` and its reasoning effort. An absent or unmapped size inherits `open.model` and `open.effort`.
- **Prompt.** Its system prompt is the session's `system_prompt` byte for byte, then one block (`agent-runtime/lina/subagent-block.md`): it is a subagent of that session for one piece of work, it answers with the result, which goes back to the session and not to the person, it asks the person nothing and starts no subagent, its agent's text as its role, and the `context` of the `task` call. The engine's own prompt is not used. The gateway models the core gives (`openai-completions`) take the two as one system message joined by a blank line, or as two system messages where the model takes several, so either way the session's prompt is the prefix of the subagent's.
- **Tools.** Its requests carry the session's tools: the same names, schemas and descriptions in the same order, host tools included. Every call it makes is an `ask` marked `subagent`, a host tool's too, and a host tool's `tool_call` that follows is marked as well.
- **Rights.** The core refuses `task` (with depth 1 a subagent starts no subagent) and every host tool except the ones that only read: `cache_breaks`, `open`, `search`, `skill_view`, `skills_list` and `work_list` (`core/src/talk/subagent.rs`), also when a marked `tool_call` comes without an `ask`. A host tool call that would ask the person is refused. Any other call meets the rules of its turn: in a conversation its policy, grants and cards, as a call of the session would; in a goal turn only reads pass. The refusal is the tool's result, and the subagent goes on in the next round.
- **Limits.** The core sets four limits in `open`, and the engine holds each as a hard stop: subagents nest at most `depth` deep, so a subagent at that depth starts no subagent: it keeps `task` in its tools, so they stay its session's, its `task` call is asked of the core like any call, and the engine refuses it after the answer (the core refuses the ask too, see Rights); `at_once` subagents of a turn run at the same time and the rest wait their turn; one subagent makes at most `answers` model requests; all subagents of a turn make at most `turn_requests`. A subagent stopped by a limit ends with a result that says which limit and what it had written so far, and a later `task` call of a turn whose subagents have made `turn_requests` is refused. The counts start again with each turn.
- **Retries and reopens.** A retry keeps the aggregate count. For conversation and goal turns the core sends `open.subagents.turn_requests_used`, initially zero. It counts each subagent usage frame and sends the total when it reopens the turn on a fresh engine. Every `say` on that engine shares the same allowance. When the field is absent, a `say` on an idle engine starts a new allowance.
- **Agents.** `task` offers the engine's bundled agents and the agents of `open.agents`, by name with their description; one of the core's replaces a bundled one of the same name. An agent's text is the role in the subagent's block. No agent file is read from disk.
- **Hold.** A `hold` stops each running subagent before its next model request. It ends with a result that says it was paused before it finished, so the `task` call settles with a line the core keeps, and the session holds at its own next request. `held` follows once.

### Compaction

A normal goal keeps its current wake's lines in memory, including rewrites. At three quarters of the model window the core holds the next request at a tool boundary. It shortens tool text longer than 384 characters to its head, tail and a verified `msg:` reference, then resumes with the remaining rounds. After a length refusal it retries only if that cut freed space. This costs no summary request. The original message rows stay whole, and the next wake starts from its own digest. The three-round final record does not compact.

How long a conversation or a goal session grows is the core's to hold: their `open` has no `compaction`, so the engine's compaction stays off, and the core compacts a conversation by placing summaries from `memory`'s single summary tree between its turns ([pages.md](pages.md#context-and-memory-model), [talk.md](talk.md#turn-lifecycle-steering-compaction-and-crash-recovery)). A worker run is one long turn, which the core cannot cut between turns, so the node opens it with `compaction: true` and the engine keeps its own runtime compaction for that session (lina#588):

- **Before a request.** When the session nears the `context_window` that `open.models` gives for the turn's model, the engine summarises the older part between two model requests and goes on with the summary and the recent messages, so no request it sends is larger than that window.
- **After a refusal.** When the gateway refuses a request as too long, as it does when its window is narrower than the one `open` gave, the engine compacts and sends the request again in the same turn. A call that completed before the refusal does not run again. The refused request is a `usage` frame with `failed: true`, and the turn still ends in one `settled`.
- **Summary requests.** The turn's model writes the summary. Each summary request is one `usage` frame with `compaction: true`, and one compaction may make several. The node reports each one to the core with `compaction: true`, and the core writes one `public.model_calls` row of the run with the purpose `summary` (`WorkerCall::Summary`). It is not one of the run's own requests, which are its `worker` rows, and a run that resumes reads only those to stay on its first model.
- **Stored lines.** A compaction is a `compaction` line among the session's lines, so the stored lines open again to the compacted session: the summary, then the messages after it.
- **Subagents and holds.** A subagent is not compacted: the core's limits on it bound its length. A turn that is held or stopped makes no summary request.

### Parts

When `open` includes an agent with a route or sets `worker_activity: true`, the engine tracks each item in a `task` call as a separate part (#166).

- **Model.** A route selects `route.model` with the lead's effort, even when the task specifies a size. Other agents keep the size selection described above. The engine refuses an `open` whose route names an id that is not in `models`, or a `fallback` that is its own `model`.
- **Fallback.** A subagent's first request that fails with nothing in the answer is sorted into one kind, and each kind has one action (`agent-runtime/lina/parts.ts`, lina#1344):
  - Not served (HTTP `404` with `error.code` `model_not_found`): the part starts over on `route.fallback` at once, and with no fallback it ends failed after that one request. On a worker run the core's relay answers `502` for it and passes the gateway's own status and code beside that (`error.gateway`); the part reads those for this kind alone (lina#1421).
  - Transient (a `5xx` other than the relay's `502` `model_authentication`, an overload `503` or `529`, a connection error or timeout before the first byte, or a `429` that names its wait): the part starts again on the same model, at most twice. It waits as the provider says when that is 60 s or less, otherwise 0.5 s doubling, each wait cut by random jitter to between half and all of it. A stated wait over 60 s is not waited out. Still failing, the part starts over on `route.fallback`, which gets one request: a part makes four requests at most.
  - Final (a `429` that names no wait, a quota or spend limit, a refused sign-in, a refusal of the content, a malformed request, a request too long, and any failure the engine cannot sort): no other try and no other model. The part ends failed.

  A part starts over on the fallback at most once and is never given a third model, and a part given again has no fallback. A part's tries and its fallback share one time budget from its first start: the engine's per-subagent cap `task.maxRuntimeMs`, which `open` does not set, so on a LINA session it is 0 and a part has none. With a budget, each start is capped at what is left, and a wait as long as what is left, a budget gone during a wait or one gone before the fallback ends the part with no further request. A subagent that already made a request that was answered, or whose answer had begun, is not started over, so no work is done twice. A stop during a wait ends the part with no further request. Each request, every try and the fallback included, is one `usage` frame and, on a worker run, one `public.model_calls` row with its `failure` and `status` (lina#1408). Only the engine tries a part's request again: its own retries and fallback chains stay off, and a gateway must not retry LINA's requests. A conversation turn's retry by the core and a worker run's wait on a limit are not part of this rule. No real gateway's answer for a model it does not serve was read for this rule: the one accepted answer is the OpenAI envelope.
- **Again.** `task` takes `again` on an item: the `id` of a run whose result the session holds. The item runs on the session's own model, as the first run's agent, with the first run's task, its result and the item's `task` as what was wrong. A part is given again once. A third run does not start, whether `again` names the first run or the second: the item's result tells the session to report the part as not done and holds both results. Two items that name one run in the same call run it once.
- **Not given again.** A part whose last answer the provider marked as a refusal of the content, or that a limit stopped (`429` or a quota), is not given again on another model. The item's result says so and holds what the worker said.
- **Frames.** With `worker_activity: true` the engine sends `subagent` at the start and the end of each part, and `retry` before the first request to another model. A part that starts over keeps one `id`; its `retry` says `unavailable` whether its model was not served or kept failing, and a try again on the same model sends no frame. A part given again is a new subagent: its `retry` carries the new `id`, `from` the first run's model and the reason, `low_confidence` when the first result has a line that starts `confidence: low` and `check_failed` otherwise. Between them, each answer of a running part and each tool it finished is a `subagent_progress` of the part's `id`, a failed request none, so the core reads each part's own progress apart from its siblings' (lina#1660). A core that does not set `worker_activity` is sent none of these frames.

Nothing in these rules reads a price or a token count, and a time decides only how long a try waits.

### Calculated figures

Use the `calculate` host tool for every figure you compute in a conversation or goal. A call takes an `operation` and an ordered `inputs` array. Each input has four strings. `value` is a decimal, `unit` names the unit or scale, `period` gives the period covered or `unknown`, and `link` names the evidence in this turn.

| Operation | Inputs in order | Result unit |
| --- | --- | --- |
| `sum`, `average` | Two or more amounts | Input unit |
| `difference` | Amount, amount to subtract | Input unit |
| `ratio` | Numerator, nonzero denominator | `ratio` |
| `share`, `margin` | Part and total, or profit and revenue | `%` |
| `growth_rate` | Old amount, new amount | `%` |
| `cagr` | Two positive amounts with four-digit years, 1 to 100 years apart | `%` |
| `moving_average` | Two or more observations in one window | Input unit |
| `discounted_cash_flow` | Annual rate in `%`, then one cash flow per year starting in year one | Cash flow unit |

Use `message:current` for the person's latest message, `tool:<call_id>` for a tool result, `span:<id>` for a checked passage, or `calc:<row_id>` for an earlier calculation. The core resolves the message to its stored ID. It checks the agent and turn and rejects missing links. Each input keeps the publication date, inclusive period and read time of each original source. Unknown dates stay empty. An earlier calculation contributes its underlying sources.

The core converts Korean scales to the base unit. It stores and displays a decimal rounded to eight places, with ties away from zero. `Calculation::compare_printed` checks the exact result against half a unit of the last printed digit. Both endpoints count. A later call can use a previous result only if the stored value and unit agree with a fresh calculation. For example, a figure of `1.20` in units of 100 million won means 120 million won. Its last printed digit stands for one million won.

A successful call writes one `talk.calculations` row and returns `value`, `unit`, `display` and `link`. Put the link after the figure, as in `10% [calc:1]`. `calculate::rerun` checks the links again and computes the figure from the saved operation and inputs. It returns no figure if a link is no longer valid. A calculation can use up to 64 inputs across the whole chain.

## Code kernel

The `kernel` tool runs cells of Python or JavaScript in a program that stays up between calls, so a run loads its data once and works on it over many calls (lina#2002). Python runs as the machine's `python3`, 3.11 or newer, JavaScript in the runtime's own Bun. The code is in `agent-runtime/packages/coding-agent/src/exec/code-kernel.ts` and `tools/kernel.ts`.

**Who has it.** Only a worker run in a Linux container slot: its node sends `code_kernel` in `open`. A conversation's commands are judged one by one and a goal turn runs no program, so the core leaves the key out for both, and for a conversation's background parts. The node leaves it out for a whole-device or macOS account run, which has no container to hold the kernel's memory and leftover processes. A subagent sees the tool, as it sees all of its session's tools, but a call returns a line that sends it to `bash`.

**Confinement.** The kernel starts through the same embedded shell as a `bash` command, with the same environment, write limits and masking of its output. Each call is an `ask` of tier `exec`.

**Generations.** Each language has one kernel and one generation number. The first cell starts generation 1. A restart, a crash, a used-up processor limit or a cell that had to be ended by force ends the generation with all its objects, and the next cell starts the next one. Each result names the generation, and the first cell of a new one says that nothing earlier is defined.

**Cells.** Each cell records two facts, which `status` lists and every result carries:

| Fact | Values |
| --- | --- |
| Execution | `queued`, `running`, `completed`, `failed`, `timed_out`, `cancelled`, `lost` (its kernel ended under it) |
| Delivery | `attached` (a call waits for it), `detached`, `queued` (on its way to the model), `delivered` |

A call waits `detach_ms`, 30 seconds on a node, for its cell. A cell that needs longer is detached and keeps running up to its `timeout` (30 minutes unless the call names one, at most an hour, and never more than `tool_limit`). Its result reaches the model once, at the next tool boundary like a `background_result`, or through `wait`, whichever comes first. The first way needs a running turn: a cell that ends between two turns of a session stays `detached` until a `wait` takes its result. A node's run has one turn. No call blocks much longer than `detach_ms`, since ending a cell or a kernel takes a few seconds at most, so a `kernel` step needs no `command_until` for the node's [activity](nodes.md#sending-run-activity).

**Parallel cells and shared state.** Four cells run at once over both languages; more wait their turn. The results of cells sent in one message return in the order they were sent, and so do detached results that reach the model together. The cells of a language share one set of names. They start in order, none waits for another, and the last assignment to a name wins. Python cells are threads of one process, so an object that several cells change needs a lock. JavaScript cells take turns at each `await`. What a program or a forked child of the kernel prints cannot be told apart by cell: it goes to the oldest running cell of the language.

**What ends a cell or a kernel.**

| Event | Kernel and objects | Cells |
| --- | --- | --- |
| `cancel` or a cell's time limit, Python | Kept, unless the cell does not react to the interrupt within 2 seconds; then the kernel ends | The cell is `cancelled` or `timed_out`; if the kernel ends, the other cells of the language are `lost`. The child processes the cell started end once it has let go, with everything below them; those of other cells stay. A process that has lost its parent, one that a thread starts after the cell's end, and the shared helper processes of `multiprocessing` (`forkserver`) with their workers stay until the kernel ends |
| `cancel` or a cell's time limit, JavaScript | Ends, because a running function cannot be interrupted | As above |
| `cancel` before the cell started | Kept | `cancelled`; it never runs |
| `restart` | Ends; the generation rises | Running ones are `lost`, waiting ones run in the new generation |
| `stop` | A Python kernel stays while its cells react | The one a call waits for and the detached ones are cancelled |
| The turn settles and the run ends | Ends with the engine | Detached ones end with it and their results are dropped, which the tool's description says |
| A new claim of the run (a usage limit, a lost node) | The old kernel ended with its engine; the new engine reads the last generation from the journal, where it is written before a cell's code runs, and starts one higher | None carries over; cell numbers go on |

**Limits.** `memory_mib` bounds what each kernel process may allocate: past it Python raises `MemoryError` and JavaScript a `RangeError`. The node gives half of the slot's memory, at least 512 MiB, so one kernel that asks for too much fails before the slot's own limit ends the run. Two kernels that are both full can reach that limit, and so can memory shared between processes (`mmap`, `multiprocessing.shared_memory`), which `memory_mib` does not count. `cpu_seconds`, four hours on a node, ends a kernel whose program uses more processor time. Both hold per process: a program that a cell starts has the same limits of its own, and the slot's `--memory` and `--cpus` bound them all together.

**No process stays behind.** When a kernel is ended or its engine exits or is killed, every process below it ends too, those in a session of their own included. Two kinds can outlive it and end with the run's container: a process that detached itself from its parent (a double fork) in a session of its own, and a child in a session of its own when the kernel crashes by itself.

## Result bound

One tool result reaches the model whole or not at all: the gateway route swaps a result above about 50,000 characters (it measured 50,000 whole and 56,000 swapped) for a file on the gateway's own machine, which the model cannot read from here. So no single result the core or its engine sends passes `result_max` UTF-8 bytes, 32,000 (`crate::tools::RESULT_MAX`; bytes are never fewer than characters, so the bound holds however the route counts). A larger result is saved in full and becomes one block: `<lina-saved-result>` with its size in characters, `LINA saved all of it to: <path>`, and a preview of its first 1,500 characters. The model pages the file with `read`. The route's own notes also name a saved file, so LINA's block opens with a tag of its own, and the base text (know-7) tells the agent that only that block's file is its to read.

- **The core** writes the block for the result of a host tool, or of one tool's own budget in characters (`tools/budget.rs`), under `LINA_HOME/tool-results/`.
- **The engine** writes the same block for every other result, errors included, a subagent's too, at the session's result boundary (`boundToolResult`, applied after redaction, so the file holds what the model would have seen). That boundary also takes the results the loop makes itself, which no extension sees: a validation error, which quotes the arguments the model sent, an unknown tool, an abort. The file goes under `<TMPDIR>/tool-results/<uuid>.txt` with mode `0600`. Images stay. `TMPDIR` is the conversation's scratch folder on app chats and the core's own on a goal's turn; the core's read rules judge a path in either as they judge any file outside `LINA_HOME`'s credential stores.
- **Spills.** The engine keeps a result of its own tools near 24 KB (`tools.artifactSpillThreshold` 24, 10 KB of head and of tail) and saves the rest as `local://N.log`. The `ask` frame for a `read` of that URL carries the file's absolute path, so the core's read rules can judge it.

## Old tool results

A conversation's earlier tool results go out as they went the first time while the provider's cache of its start is alive, so no request differs from the one before in its earlier part. They are shortened only once that cache has gone cold, all at once, when a turn of an app conversation starts, after the core's compaction (`core/src/talk/cold.rs`). The cache is cold when `serve --cache-life <model>=<seconds>` gives a life for the conversation's model and more than that has passed since the end of the conversation's last request of its own session, as `public.model_calls` records it (`turn` rows only, the running turn's earlier tries included; a subagent's request is a `subagent` row). A row's write can fail while its turn goes on, so the life runs from the later of that end and the end of the conversation's last ended turn: a turn completes only after its engine has stopped, so no request of it ends later. A model with no life set has its results never shortened. The shortening also waits while no request is recorded, while another turn of the conversation is still open, and after an ended turn later than the last recorded request that did not complete or completed with no row, until a later request is recorded. Every result of the stored lines over 3,000 characters then becomes its first 1,500 and last 1,000 characters around a note that `open` with `msg:<uid>` reads all of it: the one message row of the conversation with the same call and the same text, not forgotten, which keeps the whole result. A result with no such row stays whole. A rebuilt session (a first engine turn, a compaction) carries results whole. Goal turns open with no stored lines, so nothing of theirs is shortened.

## The judge's requests

The judge of the decision points ([goals.md](goals.md#the-judge-and-its-switch-table)) is a model call of the core, not an engine session: one chat request to the gateway with the point's prompt and the case as JSON, recorded in `public.model_calls` with the purpose `judge`. At the `injection` point it can only add a flag to a tool's output or a page before a worker acts on it. It never clears what the result bound flagged, and the bound above holds with the judge off.

## Owner input

Owner input normalization, masking, `@file:`/`@url:` references, forwarded text, client-made idempotency IDs, and steering rules live in [talk.md](talk.md#owner-input).

## Process isolation and `lina` entry

- **Cleared environment.** `wire::pump` spawns `lina-agent-runtime` in its own process group with `env_clear()`, passing only `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR` (`LINA_HOME/scratch/<conversation>` for app chats), `LINA_AGENT_RUNTIME_HOME` (`LINA_HOME/engine`), and `LINA_AGENT_RUNTIME_NATIVES_DIR` (`LINA_AGENT_RUNTIME_HOME/natives`, plus Landlock env when held under Landlock), each also under its name from before the rename (`LINA_ENGINE_HOME`, `LINA_ENGINE_NATIVES_DIR`). The engine reads the current name and falls back to the earlier one, so either side can be from the release before. Core credentials (`LINA_STORE_*`, `LINA_APP_TOKEN`, `MAGPIE_API_KEY`, `LINA_LARGE_FILES_*`, `LINA_PUSH_VAPID_PRIVATE_KEY`, `LINA_SECRETS_TOKEN`, `OP_*`) never enter the engine environment.
- **Reaping and errors.** Closing stdin lets a healthy engine exit within stop grace before the core kills its entire process group (`SIGTERM`/`SIGINT` kills all live engines). Protocol/process errors: `malformed`, `unknown_frame`, `version`, `out_of_order`, `no_hello` (60s), `exited`, `unsettled` (5s), `engine`, `size`, `reopened`, `store`.
- **Working folder.** The engine runs in its agent's folder, or else in `LINA_HOME/work/<conversation>` ([permissions.md](permissions.md#where-a-terminal-starts)), never in `LINA_AGENT_RUNTIME_HOME`.
- **`lina` entry.** `agent-runtime/lina/bin.ts` bypasses the interactive CLI/TUI and requires `LINA_AGENT_RUNTIME_HOME` plus the `lina` subcommand. Every tool call of the engine or an MCP server emits `ask` before running, and the engine's own repeat guard is off; shell tools inherit `tool_limit`; relative `file_path` resolves under the working directory or `TMPDIR` without expanding `~`.
- **Turns, goals, and subagents.** Conversation and routine turns replay `talk.session_lines`, support mid-turn `now` steering and queued `after` messages, and retry transient gateway errors (`429`/5xx). The core keeps no list of unanswered messages: an owner message awaits while its turn has ended, no turn since has ended with a reply (or a question to the person), and no turn has carried it (`native.carried`). The next turn of the conversation carries what awaits as a quoted block of each message's time and text, labelled as messages still awaiting a reply, not as instructions, and a completed turn that ends with one is followed by one more quiet turn that carries it. A message is carried once, so the agent may end that turn without a reply; a stopped turn's messages count as carried, a failed or crashed turn's do not, and the list survives compaction and restart because it is read from the stored rows. When a turn completes, `core/src/talk/figures.rs` parses figures and links (`[span:N]`, `[tool:id]`, `[data:id]`, `[calc:N]`) from the final answer outside code spans and fenced code blocks, checks each figure against its span, tool data, or rerun calculation within half a unit of its last printed digit (binding a span link within two Levenshtein edits of a turn span when the figure holds there, ignoring any status written in model text, and reserving `differs` for `calculated` figures), and stores the check with its source times in `talk.figure_checks`. Check statuses are never shown on screen; unlinked figures from prior completed turns are marked carried once and passed to the next turn's request as quoted `<external-data>` notes. Goal wakes open empty sessions with a fresh `[LINA goal]` digest. The core counts every tool call of a turn, in `core/src/talk/repeats.rs`, by tool and arguments (keys sorted), once per call of the session or of its subagents: at the call's `tool_call` or `ask`, or at `unasked` for a call that failed before either (an unknown tool, bad arguments). A search's asks about the files it found and a subagent's `tool_call` after its own `ask` are not counted again, so no call id is matched across agents, which can share one. The third identical call runs with a `note` that a fourth will not run, the fourth and later are refused without running (the reason is the result), and the second refusal of a call ends the turn as failed with cause `repeated`: the core sends `hold`, then the refusal, then `stop`, so the engine makes no model request after the refusal. A subagent's next model request waits until the core has sent `counted` for each of its own `unasked` calls, so a subagent cannot ask again while the core is still counting the call that ends the turn (lina#844). The wait ends at a `hold` or `stop`, at the next turn, or when the subagent is cancelled, and a count that has not come within 60 seconds stops the subagent; none of these lets it make another request. A worker run on a node is out of reach of this count: the node answers a LINA Worker session's `ask` frames itself, and an external tool sends none ([Who runs a session](#who-runs-a-session)). A subagent's calls are asked of the core like the session's, so they count toward its turn. A subagent the engine starts with the `task` tool keeps its session and its answer in memory: the engine writes no file for either, and the core keeps what it answered as the masked `task` result line of the session that started it. A long answer is not shortened to a preview with a pointer to a file: it reaches that session in the result itself, cut only at the engine's output cap of 500 KB or 5000 lines, where the result keeps the end of the answer and says the start is missing.
- **Files of a session.** The core stores session lines. A conversation and its subagents share `LINA_AGENT_RUNTIME_HOME/sessions/<conversation>/` across turns. On every machine, the engine writes session text under `LINA_AGENT_RUNTIME_HOME` only after the core masks it. This covers long command and tool output, fetched pages, text blobs from MCP tools, and text that file tools write to `local://`. The engine skips the document conversion cache. When the gateway refuses a request with HTTP 400 or 413, the `lina` entry logs only the status, model information and request size without saving the request body. The core masks a file tool's text before the tool runs in the session folder, and the engine refuses the call if the core does not answer. The engine holds command output up to its capture limit until the command ends. If the core does not answer within 20 seconds or the text exceeds 24 MiB, the engine skips the write. If the engine does not keep the full output, the result says so and gives no file link. For a woken subagent's reply over 12,000 characters, the engine masks the whole reply and shows the first 4,000 characters without a file. The core checks files hourly and removes each at the first check at least a day after its last write, within 25 hours while the core runs. The core logs one line for each file it removes and then removes the folders left empty.
- **Media.** Images attached to a message reach the model in its request, and `read` opens them from memory without creating a file. MCP results carry PNG, JPEG, GIF, and WebP images inline. The engine converts other images it can decode in memory to PNG and converts PDF, DOCX, PPTX, XLSX, and EPUB documents to text. SVG, JSON, and CSV blobs follow the text rule. Long converted text follows the same rule as other long results. For audio, video, HEIC, HEIF, AVIF and other media the engine cannot display or convert, the result gives the type, size and an `attachment://media/<id>` address. A command can pipe the bytes to a program that reads standard input. When `read` cannot decode the item in memory, it shows how to use the address in a command. The session and its subagents share a 64 MiB budget with a limit of 16 MiB per item. If an item exceeds either limit, the result says it is unavailable and earlier items stay in memory. The addresses expire when the engine process ends, so a later turn may no longer have the bytes. The engine saves no media file.
- **Files written by commands.** On a supported Linux server, Landlock confines conversation commands to their scratch folder for writes. A goal turn and its subagents cannot run a program or redirect command output to a file. Without Landlock, including on macOS, the engine mounts `local://` read-only for shell commands and locks the session folder and its files read-only (`0500` directories and `0400`/`0500` files, preserving the owner execute bit) before any command runs. The engine unlocks the session folder only during its own serialized masked writes when no command is running, and on clean shutdown after shell processes end. Because the folder stays locked during command execution and after a command exits, external programs and background children cannot write unmasked files directly into the session folder on either normal completion or interruption, while existing user files outside the session folder, access rules, and session isolation remain unchanged. In later turns, files previously saved through the engine's masked paths (such as `local://<n>.log`, file-tool writes to `local://`, saved pages, and MCP text blobs) remain readable, and the hourly removal pass restores owner write permission if an interrupted engine left a folder locked. Only a line made entirely of mounted tool commands without redirection can count as a read. Each tool then needs its own approval. The LINA entry mounts no such commands. As defense in depth, when the last call ends, the engine still checks changed files in the session folder, masks UTF-8 text, and replaces unchecked binary content with a notice. It keeps the exact binary output of a masked archive member or SQLite row write if the file was new, unchanged since the previous check, or already checked during these calls.
- **No provider sign-in or silent startup requests.** Models arrive only via `open` pointing at the configured Magpie gateway. `agent-runtime/lina/checks/provider-login.ts`, `agent-runtime/lina/test/no-provider-login.test.ts`, and `agent-runtime/lina/test/startup-requests.test.ts` enforce zero OAuth login paths, zero stored provider tokens, and zero pre-call outbound requests.

## Crash recovery for unfinished tool calls

- **Classification and staging.** Every host tool verb and engine/MCP call carries a `mutating` classification (`Tools::mutating`, `Host::ask_mutating`), defaulting to `true` when unclassified. Only read-only tools (`cache_breaks`, `open`, `search`, `skill_view`, `skills_list`, `work_list`), read-only actions of `plan`, `secrets`, `notebook`, and `view`, read-only `bash` commands (`command::scope::read_only`), and read-tier engine/MCP calls are marked `writes = false`. Every mutating call—including runtime calls without cards—must commit a staged row in `talk.tool_calls` before dispatch; an insert failure or conflict grants no execution right and preserves any single-use approval grant.
- **Dispatch state and per-turn halt.** `talk.tool_calls.dispatch` records `not_sent`, `sent`, or `unknown` (`CallDispatch`) alongside optional `request_ref` and `act_id`. Once `sent` is recorded, later refusals or lost replies never downgrade it. Before dispatching a mutating host call (or returning `Verdict::Allow` from `Host::ask`), the core moves `dispatch` away from `not_sent`. If saving a mutating call's result or dispatch update fails or affects no row, `Host` immediately blocks further mutations in memory for that turn alone so unrelated turns continue.
- **Core owns `outcome_unknown`.** At shutdown (`Host::close`), turn failure (`talk::fail`), and startup under the core lock (`talk.recover_turns()`), `talk.settle_turn_calls` marks staged calls `unknown` and records one `outcome_unknown` tool row in `talk.messages` for every mutating call whose `dispatch` is `sent` or `unknown`. When `talk.session_lines` holds the assistant `toolCall` line without a real `toolResult`, it also appends the `outcome_unknown` `toolResult` line so `lina-agent-runtime` replays it instead of synthesizing a cutoff line. Synthetic cutoff lines (`assistant_stop_error`, `core_outcome_unknown`, `synthetic: true`) cannot settle a staged call. Read-only calls (`writes = false`) and unstarted calls (`dispatch = 'not_sent'`) record no `outcome_unknown` row and remain retriable as before.

## Cut over a database

Run these steps once on a database that holds conversation message rows without `talk.session_lines`. Steps 2 to 7 require `LINA_STORE_OWNER_DSN` because `lina_app` cannot see every row.

1. Stop `lina-core` and anything else writing to the database.
2. Back up the database and Forge repositories with `lina-core storage backup <folder> --forge <git url with {repo}>` (`--store-container <name>` for a store in Docker; [storage.md](storage.md)). Keep the previous binaries and `skills/` aside.
3. Run `lina-core migrate` with the new release.
4. Record pre-backfill counts: `lina-core data report before.json`.
5. Backfill session lines: `lina-core data lines`.
6. Compare before and after: `lina-core data report after.json --before before.json` (must exit `0` with `only additions`).
7. Verify every agent's conversation through the real engine: `lina-core data read-back --engine <lina-agent-runtime>`.
8. Start `lina-core serve --listen <addr> --engine <lina-agent-runtime>` with the instance's flags.

### The way back

If step 6 or step 7 fails, or the new release misbehaves:

1. Stop `lina-core` and close all connections to the database.
2. Drop the database and restore `<backup>` with `LINA_STORE_OWNER_DSN` (never pass `--no-owner`):

   ```sh
   pg_restore --create --dbname postgres <backup>
   ```

   For a store in a Docker container, use its tools: `docker exec <container> dropdb -U lina --force lina`, then
   `docker exec -i <container> pg_restore -U lina --create --dbname postgres < <backup>`.

3. Run `lina-core storage check --forge <git url with {repo}>` ([storage.md](storage.md)).
4. Restore the previous release binaries and `skills/` and start the previous build.
