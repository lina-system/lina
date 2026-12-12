# Agent engine (`lina-engine`)

`engine/` is LINA's agent execution engine: an independent fork of [oh-my-pi](https://github.com/can1357/oh-my-pi) (forked at commit `e8c09171198f8efaff4aefd54c8ce892a529b742`, version `19.4.6`), MIT-licensed (`engine/LICENSE`), maintained directly for LINA with its own bun workspace (`engine/package.json`) and Cargo workspace (`engine/Cargo.toml`).

Today, `lina-core` spawns one `lina-engine` process per conversation turn or goal wake on the shared `LINA_ENGINE_HOME` (so the ~130 MB native add-on extracts once), while [ARCHITECTURE.md](../../ARCHITECTURE.md#runtime-layout) targets one process per session and worker runs on nodes (#163, #111).

## Build

From `engine/` after `bun install`:

| Build | Command | Output |
| --- | --- | --- |
| Development | `bun lina/build.ts` | host native add-on (`local` cargo profile) + `packages/coding-agent/dist/lina-engine` |
| Release | `bun lina/build.ts --release` | `release` cargo profile + binary |

Requires bun >= `1.4.4`, rustup (`engine/rust-toolchain.toml`), and cmake. Each supported target (`darwin-arm64`, `linux-x64`, `linux-arm64`) builds on its own OS.

## Wire protocol (v1)

`lina-core` and `lina-engine` communicate solely over engine stdin/stdout as UTF-8 JSON-line frames (`<= 64 MiB` per line, `type` string). Engine `stderr` drains separately (last 4 KiB redacted into core failure logs). Protocol version is `1` (`hello` -> `open`); version mismatch aborts immediately with error `version`. Core implementation lives in `crates/lina-core/src/wire/` (`frame`, `session`, `pump`, `lines`, `kept`).

### Frames the engine sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `hello` | `version` | Engine started (always first). |
| `line` | `line` | Append one session line to store immediately. |
| `rewrite` | `from`, `lines`, `size` | Replace lines `[from..]` cleanly with byte-size check. |
| `tool_call` | `id`, `call`, `tool`, `arguments`, `subagent?` (`true`) | Run host tool; core responds with `tool_result`. `subagent` marks a subagent's call ([Subagents](#subagents)). |
| `ask` | `id`, `call`, `tool`, `arguments`, `tier` (`read\|write\|exec`), `targets?`, `server?`, `subagent?` (`true`) | Gate an engine or MCP tool call, or a subagent's host tool call; core responds with `verdict`. `subagent` marks a subagent's call. |
| `mask` | `id`, `texts`, optional `quote` (`source`, `count`), `files?` | Redact engine tool output texts before model sees them (`masked`). With `quote`, the first `count` texts are outside text (a web page, a search result, an MCP tool's answer) and come back inside the core's quoted `<external-data>` block, every line marked (lina#575). `files` are the absolute paths the texts came from (a read's file, the files a search shows); the core reads each itself and masks the lines of its private key blocks (lina#297). |
| `piece` | `answer` (assistant timestamp ms), `text` | Streaming text delta (`"\n"` between text blocks). |
| `usage` | `model`, `input`, `output`, `cache_read`, `cache_write`, `cost?`, `started_at`, `duration_ms`, `first_token_ms?`, `failed`, `subagent?` (`true`) | Model call usage/timing for every completed, stopped, or failed assistant call, including each request of a subagent the `task` tool starts (`subagent: true`, no `first_token_ms`). |
| `read` | `tool`, `call`, `kind` (`file\|web_page\|tool_result`), `source`, (`text` or `sha256`+`bytes`) | File/page/MCP/web_search ground record (`<= 8 MiB` inline text, larger digested). The first one that is not a `file` marks the turn: `talk.turns.outside_tool` and `outside_call` (lina#575). A subagent's reads arrive under the `call` of the `task` call that started it. |
| `settled` | `says`, `outcome` (`completed\|stopped\|failed`), `error?` (`message`, `status?`, `retry_after_ms?`, `model_call?`, `images?`) | Turn finished; reconciles counted `say`/`retry` frames. |
| `held` | none | Paused cleanly after `hold`: no model request of the session or of any of its subagents will go out. Sent once. |
| `error` | `name` (`version\|malformed\|unknown_frame\|failed`), `message` | Fatal engine error; process exits. |

Example frames (verified by `crates/lina-core/tests/engine_local/wire.rs`):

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

A subagent's requests are recorded like the session's own: one `public.model_calls` row per `usage` frame, with the turn's model, tied to the turn that started the subagent. A subagent runs at the turn's model and effort, so the row needs no effort of its own. A `usage` frame with `subagent: true` writes that row and nothing else: it does not change the usage stored with the turn, which the next turn's compaction trigger reads, it does not feed the retry state, and it does not count toward the conversation's length.

A file or page that a tool of the session reads is kept as a row of `memory.sources` when the tool row of its `call` is written, with the bytes read at the call and the same masking as the rest of the turn. A subagent's reads become sources of the turn that started it, linked to the tool row of the `task` call, so one `task` call with several subagents holds the sources of all of them.

### Frames the core sends

| Type | Fields | Meaning |
| --- | --- | --- |
| `line` | `line` | Replay stored session line after `hello` and before `open`. |
| `open` | `version`, `system_prompt`, `tools`, `models`, `model`, `effort` (`none..max`), `session` (letters, digits and hyphens, starting with a letter or digit: it names a folder), `mcp_servers`, `tool_limit?`, `result_max`, `env?`, `ended_lines?`, `subagents` (`depth`, `at_once`, `answers`, `turn_requests`), `agents` (`name`, `description`, `prompt`) | Open session with fixed system prompt, host tool schemas, gateway models, MCP servers ([mcp.md](mcp.md)), the result bound ([Result bound](#result-bound)), turn env, the limits on its subagents, and the agents `task` offers beside the engine's own ([Subagents](#subagents)). |
| `say` | `text`, `images?`, `when` (`now\|after`), `notes?` | User input (with `notes` on turn opening only). Images normalize to `200..1568` px / `<= 500 KiB` when supported. |
| `stop` | none | Abort active turn and queued unstarted `say` frames; settles as `stopped`. The core sends no more of the answer from the moment it stops, and ends an engine that has not settled 1 s later, so a stop ends the turn within 5 s whatever the size of the answer. The stored reply keeps only the text the stream sent: the core marks the stop's place among what the engine reported, sends nothing after it, and cuts each answer line after it to the text sent before the line is stored, so no store, however slow, holds text the person was not shown. |
| `hold` | none | Pause before the next model request of the session once background commands finish, and before the next one of each running subagent; responds `held`. |
| `retry` | `images?` (`false`) | Retry failed turn without re-adding user row or re-running completed tool calls. |
| `tool_result` | `id`, `text`, `is_error` | Host tool response. |
| `verdict` | `id`, `verdict` (`allow\|block`), `reason?` | Approval decision for `ask`. |
| `masked` | `id`, `texts` | Redacted strings from `crate::permissions::redact` for `mask`. |

Example frames (verified by `crates/lina-core/tests/engine_local/wire.rs`):

```json
{"type":"line","line":"{\"type\":\"message\"}"}
{"type":"open","version":1,"system_prompt":"You are the build helper.","tools":[{"name":"search","description":"Searches the notes.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}],"models":[{"id":"example-large","api":"openai-completions","base_url":"http://127.0.0.1:4000/v1","api_key":"invented-key","context_window":200000,"max_output":8192,"reasoning":true,"images":true}],"model":"example-large","effort":"medium","session":"0f8b2c4e-6a1d-4e2b-9c3f-5d7a8e1b2c4d","mcp_servers":[{"name":"notes","command":"notes-mcp","args":["--read-only"],"env":{"NOTES_DIR":"/srv/notes"},"timeout_ms":10000},{"name":"tracker","url":"http://127.0.0.1:4100/mcp","headers":{"Authorization":"Bearer invented-key"}}],"tool_limit":60,"result_max":32000,"env":{"DEPLOY_TOKEN":"invented-token"},"ended_lines":12,"subagents":{"depth":1,"at_once":4,"answers":30,"turn_requests":120},"agents":[{"name":"checker","description":"Checks one claim against the notes.","prompt":"You check one claim."}]}
{"type":"say","text":"Is the build green?","images":["data:image/png;base64,aGVsbG8="],"when":"now","notes":"Today: Thu 2026-01-01."}
{"type":"stop"}
{"type":"hold"}
{"type":"retry","images":false}
{"type":"tool_result","id":"c1","text":"The last build passed.","is_error":false}
{"type":"verdict","id":"a1","verdict":"block","reason":"The folder holds the release."}
{"type":"masked","id":"m1","texts":["1:db postgres://reader:***@db.example/app"]}
```

### Subagents

A subagent that the `task` tool starts is its session narrowed (lina#582):

- **Prompt.** Its system prompt is the session's `system_prompt` byte for byte, then one block (`engine/lina/subagent-block.md`): it is a subagent of that session for one piece of work, it answers with the result, which goes back to the session and not to the person, it asks the person nothing and starts no subagent, its agent's text as its role, and the `context` of the `task` call. The engine's own prompt is not used. The gateway models the core gives (`openai-completions`) take the two as one system message joined by a blank line, or as two system messages where the model takes several, so either way the session's prompt is the prefix of the subagent's.
- **Tools.** Its requests carry the session's tools: the same names, schemas and descriptions in the same order, host tools included. Every call it makes is an `ask` marked `subagent`, a host tool's too, and a host tool's `tool_call` that follows is marked as well.
- **Rights.** The core refuses `task` (with depth 1 a subagent starts no subagent) and every host tool except the ones that only read: `open`, `search`, `skill_view`, `skills_list` and `work_list` (`crates/lina-core/src/talk/subagent.rs`), also when a marked `tool_call` comes without an `ask`. A host tool call that would ask the person is refused. Any other call meets the rules of its turn: in a conversation its policy, grants and cards, as a call of the session would; in a goal turn only reads pass. The refusal is the tool's result, and the subagent goes on in the next round.
- **Limits.** The core sets four limits in `open`, and the engine holds each as a hard stop: subagents nest at most `depth` deep, so a subagent at that depth starts no subagent: it keeps `task` in its tools, so they stay its session's, its `task` call is asked of the core like any call, and the engine refuses it after the answer (the core refuses the ask too, see Rights); `at_once` subagents of a turn run at the same time and the rest wait their turn; one subagent makes at most `answers` model requests; all subagents of a turn make at most `turn_requests`. A subagent stopped by a limit ends with a result that says which limit and what it had written so far, and a later `task` call of a turn whose subagents have made `turn_requests` is refused. The counts start again with each turn.
- **Agents.** `task` offers the engine's bundled agents and the agents of `open.agents`, by name with their description; one of the core's replaces a bundled one of the same name. An agent's text is the role in the subagent's block. No agent file is read from disk.
- **Hold.** A `hold` stops each running subagent before its next model request. It ends with a result that says it was paused before it finished, so the `task` call settles with a line the core keeps, and the session holds at its own next request. `held` follows once.

## Result bound

One tool result reaches the model whole or not at all: the gateway route swaps a result above about 50,000 characters (it measured 50,000 whole and 56,000 swapped) for a file on the gateway's own machine, which the model cannot read from here. So no single result the core or its engine sends passes `result_max` UTF-8 bytes, 32,000 (`crate::tools::RESULT_MAX`; bytes are never fewer than characters, so the bound holds however the route counts). A larger result is saved in full and becomes one block: `<lina-saved-result>` with its size in characters, `LINA saved all of it to: <path>`, and a preview of its first 1,500 characters. The model pages the file with `read`. The route's own notes also name a saved file, so LINA's block opens with a tag of its own, and the base text (know-7) tells the agent that only that block's file is its to read.

- **The core** writes the block for the result of a host tool, or of one tool's own budget in characters (`tools/budget.rs`), under `LINA_HOME/tool-results/`.
- **The engine** writes the same block for every other result, errors included, a subagent's too, at the session's result boundary (`boundToolResult`, applied after redaction, so the file holds what the model would have seen). That boundary also takes the results the loop makes itself, which no extension sees: a validation error, which quotes the arguments the model sent, an unknown tool, an abort. The file goes under `<TMPDIR>/tool-results/<uuid>.txt` with mode `0600`. Images stay. `TMPDIR` is the conversation's scratch folder on app chats and the core's own on a goal's turn; the core's read rules judge a path in either as they judge any file outside `LINA_HOME`'s credential stores.
- **Spills.** The engine keeps a result of its own tools near 24 KB (`tools.artifactSpillThreshold` 24, 10 KB of head and of tail) and saves the rest as `local://N.log`. The `ask` frame for a `read` of that URL carries the file's absolute path, so the core's read rules can judge it.

## Owner input

Every client sends the owner's input in one shape, and the core turns it into the `say` frame. A client posts `{"parts": [...], "after_this": <bool>, "id": <uuid>}` to `POST /agents/{agent}/talk` or `POST /goals/items/{id}/talk` and names itself in the `X-Lina-Client` header (`web`, `desktop`, `mobile`, `glasses`, `telegram`, `terminal`). `terminal` is a command run in a terminal: the install command sends its first message with it, and so do lina-core's own commands. A request without the header is refused with `400 unknown_client`. `POST /goals/items/{id}/answer` requires the header too, because an answer starts a turn in the owner's name. The request and its refusals are in [talk-client.yaml](../api/talk-client.yaml). The core builds the input in `crates/lina-core/src/talk/input.rs`, and `crates/lina-core/src/talk.rs` writes an owner's row only from that input, so no other code builds an owner's message.

| Part | What the client sends | What the model gets |
| --- | --- | --- |
| `text` | The words. | The words in `say.text`. An `@file:<path>` or `@url:<address>` inside them is read as a `reference` part. |
| `image`, `screen_capture` | A data URL, `data:image/<type>;base64,<data>`. | One entry of `say.images`, in the order sent. |
| `file`, sent in the message | Name, media type and the bytes in base64, at most 8 MiB. | A text file, UTF-8 or UTF-16 with a byte order mark: its content as one item of the quoted `<external-data>` block, from `a file`. Any other file: one line with its name, media type and size under `--- Attached files ---`. |
| `file`, in the large-file store | Name, media type, sha256 and size, after `POST /talk/files` took the bytes ([storage.md](storage.md)). | One line under `--- Attached files ---`. The core never reads the file. |
| `reference` | `kind` (`file` or `url`) and `target`. | The file from the agent's work folder or the fetched page as one item of the quoted `<external-data>` block, from `a file` or `the web`. A reference that cannot be read is listed with the reason under `--- References not expanded ---`. |
| `forwarded` | `text`, `from` (where it came from, not empty) and an optional `date` (RFC 3339). | The text in the core's quoted block for outside data, after the words, with its source, date and origin. It is not part of the owner's words. An `@file:` or `@url:` inside it is not read. |

- **Masking.** The assembled text passes once through `permissions::redact::stored`, the rule the kept external messages use, before it is stored or sent. A secret in the words, a file name, a text file, a reference target or a fetched page reaches neither the stored row nor the model. Pictures and files that are not text are not read, so they are not masked.
- **Quoted block.** What a text file or a reference brings in is not the owner's words. It goes in the one `<external-data>` block after the words, every line marked, so a line of it cannot end the block or pass as a section of the message. A file name, a media type and a reference target are written on one line, with line breaks and backticks made plain.
- **Limits.** The text parts, the file names and media types and the reference targets hold at most 4000 characters together, the pictures and the files sent in the message at most 20 MiB as sent, and the text files and references at most half of the model's context window.
- **What the row keeps.** Every owner row keeps `native.input`, whether the message opens a turn, is queued, is steered, or answers a to-do: the client and, for each part in the order sent, its kind and what describes it (a text's masked text, so the history can show what was typed apart from what the core added; a file's name, media type, size, sha256 and, when it was sent in the message, its bytes; a reference's kind and target). A picture's part holds no data: `native.parts` holds the text and pictures the model request carries.
- **What the history shows of it.** The history entry of an owner row (`GET /agents/{agent}/talk` and `GET /goals/items/{item_id}/talk`) carries `text`, the text parts as typed and joined by a blank line, and `parts`, its pictures, files and references in the order sent, with no text or bytes: a file shows its name, media type and size, and a picture is fetched with `GET /agents/{agent}/talk/messages/{message}/images/{position}`, where `position` counts the row's `image` and `screen_capture` parts from 0. A row stored before the text part kept its text shows neither field. The picture route answers 404 for a message of another agent, for a message with no such picture, and for an unknown message. It gives the types png, jpeg, gif, webp and avif as they are and any other type as `application/octet-stream`, so a scripted SVG never runs from the app's origin.
- **What `@` can name.** `GET /agents/{agent}/talk/references?q=` lists up to 50 files of the agent's working folder whose path contains `q`, ignoring case, in path order. The walk follows no link, enters no folder that starts with a dot and neither `node_modules` nor `target`, looks at 5000 entries at most, and lists a file only when the read policy grants it by the same check that `@file:` uses, so a listed path sent back as a `file` reference part is read. An agent with no working folder has no files. The listing never reads a file.
- **Forwarded text.** `Input::words()` is the owner's own words only, so a to-do's card is never answered by forwarded text. The text and `from` are masked with the same rule as the words and count toward the 4000 characters. The owner's row is written as above, and `native.input.parts` lists the forwarded part with its `from` and `date` but without its text. When the input holds forwarded text, a second user row follows it in the same turn with `speaker = 'outside'` (grade `external`): its content is the `<external-data>` block of `crates/lina-core/src/quoted.rs`, one item per forwarded part with source `forwarded`, and its `native.forwarded` lists each part's `from`, `date` and `text`. The turn's opening joins the rows, so the model reads the owner's line, the words and then the block. A steered message and a goal conversation's message get the same block. Memory refinement and the memory tools read only owner rows, so forwarded text is never recorded as the owner's words, facts or preferences, and the conversation summary prints the row as `outside`. The history entry of that row carries `forwarded` for clients to show.
- **Client-made id.** A client may send an `id`, a UUID it makes once per message and sends again unchanged when it retries after no answer, so a flaky connection never posts twice. The core takes it as the id of the turn or the steered message, so the owner row's uid comes from it. Under the lock that orders every take, it looks for the id among the agent's stored messages and the steers still waiting in memory. A repeat posts nothing, with no row, turn, steer, model call or kept file, and answers `talk.started` with the first request's `message_id` and `delivery: duplicate`, then `done`: the client reads the outcome from the history. Two repeats that arrive together post once. An `id` that is not a UUID is refused with `400 invalid_talk_body`, and one that already names a turn or a message of something else, such as another agent's turn, with `409 id_in_use`. A request without `id` is a new message each time.
- **Steering.** A message that names a file in the large-file store starts a queued turn and is never steered into a running one, so its row is committed while the core holds the file in use.

## Process isolation and `lina` entry

- **Cleared environment.** `wire::pump` spawns `lina-engine` in its own process group with `env_clear()`, passing only `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR` (`LINA_HOME/scratch/<conversation>` for app chats), `LINA_ENGINE_HOME` (`LINA_HOME/engine`), and `PI_NATIVES_DIR` (`LINA_ENGINE_HOME/natives`, plus Landlock env when held under Landlock). Core credentials (`LINA_STORE_*`, `LINA_APP_TOKEN`, `MAGPIE_API_KEY`, `LINA_LARGE_FILES_*`, `LINA_PUSH_VAPID_PRIVATE_KEY`, `LINA_SECRETS_TOKEN`, `OP_*`) never enter the engine environment.
- **Reaping and errors.** Closing stdin lets a healthy engine exit within stop grace before the core kills its entire process group (`SIGTERM`/`SIGINT` kills all live engines). Protocol/process errors: `malformed`, `unknown_frame`, `version`, `out_of_order`, `no_hello` (60s), `exited`, `unsettled` (5s), `engine`, `size`, `reopened`, `store`.
- **Working folder.** The engine runs in its agent's folder, or else in `LINA_HOME/work/<conversation>` ([permissions.md](permissions.md#where-a-terminal-starts)), never in `LINA_ENGINE_HOME`.
- **`lina` entry.** `engine/lina/bin.ts` bypasses the interactive CLI/TUI and requires `LINA_ENGINE_HOME` plus the `lina` subcommand. Every non-read/non-noop tool call emits `ask` before running; shell tools inherit `tool_limit`; relative `file_path` resolves under the working directory or `TMPDIR` without expanding `~`.
- **Turns, goals, and subagents.** Conversation and routine turns replay `talk.session_lines`, support mid-turn `now` steering and queued `after` messages, and retry transient gateway errors (`429`/5xx). Goal wakes open empty sessions with a fresh `[LINA goal]` digest. A subagent the engine starts with the `task` tool keeps its session and its answer in memory: the engine writes no file for either, and the core keeps what it answered as the masked `task` result line of the session that started it. A long answer is not shortened to a preview with a pointer to a file: it reaches that session in the result itself, cut only at the engine's output cap of 500 KB or 5000 lines, where the result keeps the end of the answer and says the start is missing.
- **Files of a session.** The session's lines are the core's, so the engine writes no session file. What a tool leaves in the session's folder it keeps in `LINA_ENGINE_HOME/sessions/<session>/`, where `<session>` is the `session` of `open`: the conversation's id, the same for every turn of it, so a saved output a result names (`local://<n>.log`) is still there in a later turn, and new ones get new numbers. The folder holds the saved copy of a long `bash` output, files a tool or command writes to `local://`, and what a tool saves for later reading (`url-search/`, `mcp/`). After each call the engine sends every text file the call wrote in the folder through a `mask` frame and rewrites it with the answer, or with a note that it is not kept when the core does not answer. Media a tool saved is not text and is kept as it came. A file is masked once no call of the session or of its subagents is running, at the latest when the last call of the turn ends. A reply of a woken subagent that is over 12,000 characters is not written at all: the engine masks it whole and shows its first 4,000 characters with no pointer to a file. The engine removes nothing when it ends; the daily removal pass removes each file of `engine/sessions/` a day after its last write, and the folders that leaves empty, with one log line for each file.
- **No provider sign-in or silent startup requests.** Models arrive only via `open` pointing at the configured Magpie gateway. `engine/lina/checks/provider-login.ts`, `engine/lina/test/no-provider-login.test.ts`, and `engine/lina/test/startup-requests.test.ts` enforce zero OAuth login paths, zero stored provider tokens, and zero pre-call outbound requests.

## Cut over a database

Run these steps once on a database that holds conversation message rows without `talk.session_lines`. Steps 2 to 7 require `LINA_STORE_OWNER_DSN` because `lina_app` cannot see every row.

1. Stop `lina-core` and anything else writing to the database.
2. Back up the database and Forge repositories with `lina-core storage backup <folder> --forge <git url with {repo}>` ([storage.md](storage.md)). Keep the previous binaries and `skills/` aside.
3. Run `lina-core migrate` with the new release.
4. Record pre-backfill counts: `lina-core data report before.json`.
5. Backfill session lines: `lina-core data lines`.
6. Compare before and after: `lina-core data report after.json --before before.json` (must exit `0` with `only additions`).
7. Verify every agent's conversation through the real engine: `lina-core data read-back --engine <lina-engine>`.
8. Start `lina-core serve --listen <addr> --engine <lina-engine>` with the instance's flags.

### The way back

If step 6 or step 7 fails, or the new release misbehaves:

1. Stop `lina-core` and close all connections to the database.
2. Drop the database and restore `<backup>` with `LINA_STORE_OWNER_DSN` (never pass `--no-owner`):

   ```sh
   pg_restore --create --dbname postgres <backup>
   ```

3. Run `lina-core storage check --forge <git url with {repo}>` ([storage.md](storage.md)).
4. Restore the previous release binaries and `skills/` and start the previous build.
