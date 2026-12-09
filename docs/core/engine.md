# The engine

`engine/` is LINA's agent engine: the [oh-my-pi](https://github.com/can1357/oh-my-pi) agent loop in TypeScript, with
its Rust tool crates behind a native add-on. LINA changes it in the tree where it needs to. It is not an installed
program at a pinned version.

## Where it comes from

`engine/` holds oh-my-pi's `main` branch at commit `e8c09171198f8efaff4aefd54c8ce892a529b742` (version 19.4.6),
brought in with `git subtree add --squash --prefix engine`. `engine/UPSTREAM` records the commit of the last upstream
merge. The import is one squash commit rather than upstream's history: that history would have grown the repository
from about 46 MB to about 855 MB and listed upstream's authors as contributors to this repository. Upstream's history
stays in its own repository, and the squash commit names the upstream commit it holds.

oh-my-pi is under the MIT License. `engine/LICENSE` and the licence and notice files of its crates and packages stay
where upstream keeps them, and the repository's `README.md` names the engine and its licence.

`engine/` keeps its own package workspace (`engine/package.json`, bun) and its own Cargo workspace
(`engine/Cargo.toml`). The core's Cargo workspace (`Cargo.toml`, `crates/*`) does not include it.

LINA's own code in the engine lives in one folder, `engine/lina/`. A change elsewhere under `engine/` needs a reason in
its commit message, so upstream merges stay small (`engine/AGENTS.md`).

## Build

From `engine/`, after `bun install`:

| Build | Command | What it does |
|---|---|---|
| Development | `bun lina/build.ts` | the native add-on for this machine with the incremental cargo profile `local`, then `packages/coding-agent/dist/lina-engine` |
| Release | `bun lina/build.ts --release` | the same with the cargo profile `release` (fat LTO), the one that ships |

The add-on is built by cargo for the machine's own target, without Bazel (`engine/scripts/bazel-natives.ts`). Bazel is
upstream's path for its eight cross-built release targets; LINA builds three, macOS arm64, Linux x64 and Linux arm64, each
on its own machine. The build needs bun 1.4.4 or later, rustup (the toolchain comes from `engine/rust-toolchain.toml`) and cmake.

## The boundary

The core and the engine are two processes. The core starts one engine process for a session and talks to it over that
process's standard input and output. There is no socket and no HTTP between them. The core remembers and guards: it
keeps the session's lines, runs the host tools and answers every "may I". The engine thinks and acts: it runs the model
loop and its own tools.

Every message is a frame: one JSON object on one line of UTF-8, ended by a newline, with a string `type`. A line is at
most 64 MiB. The engine's standard error is not part of the protocol and is never read as frames. The core reads it
to its end, so the engine never waits on it, and keeps its last 4 KiB: when a turn fails on the engine, that tail,
redacted as the core redacts a file it reads, a private key block the tail cuts at either end masked too, goes into
the core's own log line for the failure and never to a client.

The protocol version is `1`. The first frame of each side carries it: the engine's `hello` and the core's `open`. The
two sides are built from one tree, so there is no negotiation: a side that reads a version it does not speak ends the
session with the error `version`.

The core's side is the `wire` module (`crates/lina-core/src/wire/`): `frame` holds the frames and the decoder,
`session` is the state machine of one session, with no I/O, `pump` starts the engine and moves frames between the
pipes and the state machine, `lines` keeps a session's lines in the store, and `kept` is a session whose lines are
kept: the pump with the store behind it.

## Frames the engine sends

| Type | Fields | Meaning |
|---|---|---|
| `hello` | `version` (number) | The engine has started. Always its first frame. |
| `line` | `line` (string) | One line of the session to keep, after the last one. The core stores the string as it is. The engine writes it to the pipe at once and does not wait for an answer. |
| `rewrite` | `from` (number), `lines` (list of strings), `size` (number) | The engine wrote the session as a whole. Every line from index `from` on (the first line is 0) is replaced by `lines`; the lines before `from` stay. `size` is the size of the whole session afterwards in bytes, each line counted with its newline. |
| `tool_call` | `id` (string), `call` (string), `tool` (string), `arguments` (object) | Run this host tool. The core answers with one `tool_result` of the same `id`. `id` names this request; `call` is the model's id of the tool call, as the session's line carries it. |
| `ask` | `id` (string), `call` (string), `tool` (string), `arguments` (object), `tier` (`read`, `write` or `exec`), `targets` (list of strings, optional), `server` (string, optional) | May the engine use this tool with these arguments? `call` is the model's id of the tool call, as in `tool_call`. `tier` and `targets` are what the tool itself declares for this call, as the engine's own approval gate reads them: the tier, and the files, folders and addresses the call touches, resolved as the tool will run it. `targets` is there only when the tool reports any. `server` is there only for the tool of an MCP server: the server's `name` in `open`. The core answers with one `verdict` of the same `id`. The engine does not start the tool before the answer. |
| `mask` | `id` (string), `texts` (list of strings) | The text parts of one result of the engine's own tools, before the model reads it. The core answers with one `masked` of the same `id`, and the model reads the result with those texts in place of its own. |
| `piece` | `answer` (string), `text` (string) | A piece of the answer, in the order it was written. `answer` is the `timestamp` of the assistant message the piece belongs to, in decimal: its line carries the same number as `message.timestamp`, so the core can name the message before the line comes. Before the text of a message's second text part the engine sends a piece `"\n"`, so the pieces of a message joined are exactly its text parts joined with a newline. |
| `usage` | `model` (string), `input`, `output`, `cache_read`, `cache_write` (numbers of tokens), `cost` (number, optional), `started_at` (number, milliseconds since the epoch), `duration_ms` (number), `first_token_ms` (number, optional), `failed` (boolean) | What one model call cost, and its course. One for every assistant message that ends, also one that ended in an error (`failed` is true) or was stopped (`failed` is false). `started_at` is the message's `timestamp`, `duration_ms` runs until the message ended, and `first_token_ms` until its first text or tool-call delta, when one came. |
| `read` | `tool` (string), `call` (string), `kind` (`file`, `web_page` or `tool_result`), `source` (string), and either `text` (string) or `sha256` (string) and `bytes` (number) | A call of `tool` read this file or page, and this is what it held of it then; or a call of an MCP server's tool or of `web_search` got this answer. `call` is the model's id of the call, the `toolCallId` of its result's line. `source` is the file's absolute path or the page's address. An MCP fetch tool (`web_fetch_exa`, `web_fetch`, as its server lists it) that names addresses sends a `web_page` whose `source` is the addresses of its `urls` or `url` argument joined by a space; any other MCP tool, and a fetch that names none, sends a `tool_result` whose `source` is `tool`. Its text is the server's text parts, or its structured content as JSON when it has no text. A call of the engine's `web_search` sends a `tool_result` whose `source` is `web_search` and whose text is the result's text parts, as the model reads them; a search whose every service failed sends none. A failed call and an empty answer send none. A text above 8 MiB is not sent: `sha256` and `bytes` are the digest and size of the text as read, with each NUL as U+FFFD and nothing masked. A call that reads several targets sends one frame for each. |
| `settled` | `says` (number), `outcome` (`completed`, `stopped` or `failed`), `error` (object, only with `failed`): `message` (string), `status` (number, optional), `retry_after_ms` (number, optional), `model_call` (`false`, optional), `images` (`true`, optional) | The turn is over. `says` is how many `say` and `retry` frames the engine read since its last `settled`: the one that started the turn, the ones that steered it or were queued, and the ones a `stop` dropped. A `say` and a `settled` can pass each other in the pipes, so the core counts: while it has sent a `say` that no `settled` has counted, a turn is still to come. A `say` the engine reads after it wrote `settled` starts a new turn. `error.model_call` is there, as `false`, when no model call ended the turn: a `say` that could not start or go on, or a `retry` that ran nothing, whose error is then that of the turn it was to run. The core sends no `retry` for it. A failed model call carries no `model_call`, and without a `status` it got no answer. `error.images` is there when the failed call's request carried image parts. |
| `held` | none | The answer to a `hold`: the engine stands before the next model request of the turn and has not sent it. Every line of the session up to that request is written before this frame. The engine then waits for the core to end the session, and sends nothing more but the `settled` of a `stop`. |
| `error` | `name` (string), `message` (string) | The engine cannot go on. It exits after this frame. `name` is `version`, `malformed`, `unknown_frame` or `failed`. |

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
|---|---|---|
| `line` | `line` (string) | One stored line of a session that is opened again. The core sends the session's lines in order after `hello` and before `open`; a new session has none. A `line` after `open` is `malformed`. |
| `open` | `version` (number), `system_prompt` (string), `tools` (list of `name`, `description`, `parameters`), `models` (list of `id`, `api`, `base_url`, `api_key` (optional), `context_window`, `max_output`, `reasoning`, `images`), `model` (string), `effort` (string), `session` (string), `mcp_servers` (list of `name`, then `command`, `args` (optional), `env` (optional), or `url`, `headers` (optional); and `timeout_ms` (optional)), `env` (optional, an object of strings), `ended_lines` (number, optional) | Opens the session. The core's first frame after `hello` and the stored lines. `system_prompt` is the whole system prompt: the engine sends the model exactly this text. `tools` are the host tools, each with a JSON Schema for its arguments. `models` is the table of models the session may use, each reached at `base_url`, and `model` is the `id` the session starts on. `effort` is how hard the model reasons, one of `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`: the turn's own level, which the engine runs the session at. `none` turns reasoning off: the request carries it as the level, as the core's own requests do. A model's `reasoning` says only whether it takes a level at all, and the core says so of every model of its gateway. A model's `images` says whether its requests carry image parts. For one that takes none the session keeps each image, and the request carries a line of text in its place. The core says `false` of a model that refused them since the core started. `session` is what the session belongs to, the conversation of a turn or the run of a subagent: every model request of the session, a retried one and a subagent's included, names it to the gateway in the header `session-id`, as the core's own requests do. The gateway keeps a conversation on one account by it, counts it against its caps and logs it, and reads `x-session-id` before it, so the engine sends no `x-session-id`. `mcp_servers` are the MCP servers the session may use, each under a `name` of its own: one with a `command` is a program spoken to over stdio, one with a `url` is reached over Streamable HTTP, and each has exactly one of the two. `timeout_ms`, a positive number of milliseconds, bounds connecting to the server and each request to it. Without it, connecting and listing may take 30000, and a tool call 600000, counted again from each progress report up to 3600000 in all. A call whose own arguments ask for a longer wait gets that wait and 30000 more ([mcp.md](mcp.md#time-limits)). An empty list is a session without MCP. `tool_limit` is the core's tool limit in whole seconds (`--tool-limit`), the longest a command of the session may run ([The `lina` entry](#the-lina-entry)). 0, or no field, sets none. `env` names variables and their values that each command `bash` runs gets in its environment, and nothing else of the engine: not the engine's own environment, a model request, an MCP server or a session line. The core fills it with the values the person gave the conversation for a skill's variables (`docs/core/questions.md`); without them it sends none. `ended_lines` is how many of the stored lines, from the first, are of turns that have ended: every request of the session carries a long tool result among them cut ([A turn on the engine](#a-turn-on-the-engine)). 0, or no field, cuts none. |
| `say` | `text` (string), `images` (list of strings, optional), `when` (`now` or `after`), `notes` (string, optional) | What the person said. With no turn running, either value starts a turn. During a turn, `now` steers it and `after` is taken up when it would have settled. With `notes`, the user message the engine makes is `notes`, a blank line, then `text`; without, it is `text`. The core sends `notes` only on the `say` that opens its turn. `images` are the images sent with the message, each a data URL (`data:<mime type>;base64,<data>`), in order; they follow the text in the user message. The engine sends an image of 200 to 1568 pixels a side as it is when it is at most 125 KiB, a quarter of the 500 KiB it allows an image. It scales any other into those sides and encodes it again to fit 500 KiB; one it cannot decode goes as it came. The session's lines hold each image's bytes. |
| `stop` | none | Ends the running turn and drops every `say` the engine read before the `stop` and has not run yet. The engine answers with `settled` and the outcome `stopped`. With no turn running it does nothing. A `say` read after the `stop` starts a new turn. |
| `hold` | none | During a turn: before the next model request of the session's own agent, the engine writes `held` and waits, sending no request. A subagent's request is not held. While a process that one of the session's commands left running with `&` or `nohup` still lives, it does not hold at that request and tries again at the next. With no turn running it does nothing, and a hold the turn did not reach is dropped when the turn settles. A `stop` ends a held turn as any other. |
| `retry` | `images` (`false`, optional) | After a `settled` with the outcome `failed`: runs that turn again, without a new user message. With `images` `false`, every later request of the session, this run's among them, carries a line of text in place of each image. The failed answer leaves the request and stays in the session's lines, and no tool call is run again. In a session that was opened again it goes on with the turn the stored lines end in: one that ends in a whole tool round is asked again with that round, and one that ends in a failed answer without it. `settled.says` counts it as it counts a `say`, so every `retry` is answered: with no failed turn to run, or one the engine cannot run again, by a `settled` with the outcome `failed` and `model_call` `false`, and during a turn by that turn's own. A `stop` ends a retried turn as any other. |
| `tool_result` | `id` (string), `text` (string), `is_error` (boolean) | The result of the `tool_call` with this `id`. The engine passes over a `tool_result` or a `verdict` whose `id` it no longer waits for: the turn may have ended while the answer was on its way. |
| `verdict` | `id` (string), `verdict` (`allow` or `block`), `reason` (string, only with `block`) | The answer to the `ask` with this `id`. |
| `masked` | `id` (string), `texts` (list of strings) | The texts of the `mask` with this `id`, each redacted as the core redacts a file it reads ([redact.md](redact.md)), private key blocks masked whole, in the order they came. The session's state machine answers it (`wire::session`), so every session of the engine has it, whoever runs the session. |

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

The model gateway's address and key reach the engine only in `open`. The core closes the engine's standard input to
end a session, and the engine exits. It has the stop time to do so. Then the core kills the engine's whole process group,
as at every end of a session. An engine that exits by itself stops its commands first, and leaves only a process a
command started with `nohup`.

An engine the core kills while it lives stops nothing itself. That is every end in an error below but `exited`, the
`reopened` end, a session dropped while its turn runs, and an engine that has not exited within the stop time after
its input closed. A command the engine runs is a session of its own, outside the engine's group, so the core finds
every process below the engine in the process table before it kills the group, and kills each: a command that runs,
what it started, and a process started with `nohup` too. The core cannot tell that one from the rest, and an engine
killed where it stands has ended nothing in order. An engine that died by itself (`exited`) has no process left
below it to find: its group is killed, and a command it ran runs on.

A core that shuts down on SIGTERM or SIGINT kills every engine that still runs before it exits, with its process group
and every process below it, and starts no engine after. A command the engine runs is a session of its own, outside
the engine's group, so the core finds it in the process table before it kills the engine: a command of a running turn
ends with the children it left in the background.

## How a session ends in an error

The session ends, the engine's process group is killed, with the commands of an engine that still lives, and the core
reports one named error. None of them leaves the
core waiting.

| Error | When |
|---|---|
| `malformed` | A line is not a JSON object with a string `type`, a known frame lacks a field or has one of the wrong type, or a line is over the limit. |
| `unknown_frame` | A frame has a `type` this version does not name. An unknown type is never passed over. |
| `version` | `hello` carries a version the core does not speak. |
| `out_of_order` | A frame other than `error` comes before `hello`, or `hello` comes twice. |
| `no_hello` | The engine wrote no `hello` within the start time (60 seconds by default), or its output ended before one. |
| `exited` | The engine exited, or its output ended, while a turn was running or after `stop` and before `settled`. An engine that exited is read for one more second, whatever still holds its output open. |
| `unsettled` | After `stop`, the stop time (5 seconds by default) passed before the engine had settled every `say` sent before the `stop`. |
| `engine` | The engine sent an `error` frame. The report carries its `name` and `message`. |
| `size` | A `rewrite` does not fit the lines the core holds: `from` is beyond them, or the session would not be `size` bytes afterwards. Nothing of that `rewrite` is stored. |
| `reopened` | Not an error: the core ended the session of a running turn to open it again on shortened lines ([A turn on the engine](#a-turn-on-the-engine)). The engine is killed before its input closes. |
| `store` | A line could not be stored. The engine does not wait for an answer to a line, so a core that cannot keep one stops the engine. |

A turn that fails is not a session error: `settled` with the outcome `failed` leaves the session open. A failure with
the status 429 is typed as a rate limit and carries the wait the gateway named, when it named one.

## The engine's environment

The core starts the engine in a process group of its own, with a cleared environment: only `PATH`, `HOME`, `USER`,
`LANG`, `LC_ALL` and `TMPDIR` are inherited. For a turn of an app conversation `TMPDIR` is instead that conversation's
scratch folder, `scratch/<conversation>` in the LINA home, which the core makes before it starts the engine: a command
the engine runs writes there, where the [`secrets`](tools/secrets.md) tool's `file` source reads, and what the engine
itself keeps in its temporary folder, such as its shell snapshot, stays with the conversation. The core removes the
folder 30 days after its last write. `LINA_ENGINE_HOME` names the folder the engine keeps its own state in, and
`PI_NATIVES_DIR` puts the copy of the engine's native add-on in that folder's `natives/`, not in the user's home
folder. The engine's environment holds no database address and no vault credential.

A command the engine's `bash` runs gets that environment and, on top of it, the variables of `open`'s `env`, and nothing
else. Only one kind of value enters `env`: a value the person gave for a skill's variable by answering the card
`skill_view` opened ([questions.md](questions.md#a-secret-answer)), and only for the commands of that conversation.
Words typed into the conversation never set one. A variable a command, the shell or the engine depends on (`PATH`,
`HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR`, `BASH_ENV`, `ENV`, `IFS`, `SHELL`, `PWD`, and names that start `LD_`,
`LINA_` or `PI_`) is never asked for, and neither is a name that is not a shell variable name. The core keeps such a
value in its memory alone (`crate::shells`), so a restart forgets it. It never enters the engine process's own
environment, so neither an MCP server nor anything else the engine starts sees it, and the core never writes it to the
store, a session line, a file of its own or a model request. A command that prints it shows the model a mask: the core's
answer to `mask` masks each value of `env`, also the start of one that a line cut at the column cap ends with, whatever stands before it (so a start of one
or two characters before a cut mark is masked wherever a line was cut right after it, which only replaces a few
characters at a cut line's end), and each
string of the details of a `bash` result, which its session line keeps, goes through the same mask. A file a command
writes it into is that command's; when a tool reads such a file, the text the core keeps of it as a source is masked the
same way. A file too large to keep whole is kept by its digest and size alone, which hold no value. An output too long to
show whole is saved by the engine to a file of the session as the command runs, before the core masks the result, so
`bash` itself puts the mask in place of each value of `env` in what a command prints, before it is shown or saved.

In a turn of an app conversation a command the engine's `bash` runs writes only in that scratch folder, to
`/dev/null` and to its terminal, as the core's former terminal held it. On Linux with Landlock the operating system holds it there. The
core makes the ruleset (`wire::landlock`) and the engine inherits it as a descriptor, named in `LINA_LANDLOCK_FD`, with
the folder in `LINA_WRITE_ROOT`. The engine's shell runs inside the engine's process, so the engine runs it on threads
of its own and puts the rules on those threads: the shell's own redirections and built-in commands, every program it
starts and whatever those start are held, and the engine's other tools, which the write rules judge, are not: a tool
run as a command inside `bash` is judged as that tool. A write
elsewhere fails with the system's "Permission denied", and the result of that command also says that the terminal
writes only in its scratch folder; the entry adds that sentence to any command result that holds "Permission
denied", so a read the system refused carries it as well. With the variables set and no usable ruleset, no command runs. Reading and running
stay as they are. Landlock has no rule for a file's mode, owner or times, so those can still be changed outside the
folder. Where Landlock is not available the core sets neither variable and asks the person first
([What the core answers](#what-the-core-answers)). A goal's turn and a subagent run have no scratch folder and no
command of their own to hold: a goal's `ask` above the tier `read` is blocked, and a subagent run has none of the
engine's tools.

## The `lina` entry

`lina-engine lina` is the engine's side of the boundary and the only way the core starts it (`engine/lina/entry.ts`).
It writes `hello`, reads `open`, and builds the session from that frame alone:

- The system prompt is the text of `open`, byte for byte. The engine adds no prompt block of its own, no tool guide and
  no date or folder reminder (`noDateCwdReminder`, one of the two options this entry added to the engine's session
  builder; the other is `fileMentions`, below).
- The engine holds a host tool's call to the schema of `open` before it sends `tool_call`, and a call that does not
  fit gets the engine's validation error as its result and never leaves. An argument the schema does not allow
  (`additionalProperties: false`), at any depth, is such a call, and the error names the argument: the engine's
  repair, which takes such an argument out and runs the call without it, is off for host tools (`refuseUnknownArgs`).
  The same holds for an argument of the wrong container type: a list or an object where the schema wants text is
  refused with an error that names the argument, and not turned into its JSON text for the core's tool to read. The
  repairs that lose nothing stay: JSON text parsed where a container is expected, boolean spellings, a number written
  where text is expected. Both hold outside a branch of a union (`anyOf`, `oneOf`), which no host tool's schema has:
  the engine's repair of one branch is as it was.
- The host tools of `open` are the engine's tools whose calls leave as `tool_call` frames. Before one of the engine's
  own tools runs, the entry sends `ask` and waits for the `verdict`. Host tools are not asked about: the core runs them.
  A host tool call waits, before it sends `tool_call`, for the earlier calls of its reply that a read of the engine
  waits for (commands, writes, subagent tasks); host tool calls do not wait for each other.
  The `ask` carries the tier the tool declares for the call (its `approval`) and the targets it reports
  (`approvalCacheTargets`), read from the tool object of the session that makes the call, which the entry finds in the
  engine's agent registry under the id of the hook's agent: a subagent's ask is read from the subagent's own tool.
- The model reads every result of the engine's own tools, a subagent's too, as the core redacted it: when a tool
  returns, the entry sends the texts of its result as `mask` and puts the texts of `masked` in their place, so the
  request carries the redacted text, and so does the result's text in the session's line. A result the core did not
  redact, because no fitting `masked` came within 20 seconds or the turn was stopped, is replaced by one sentence that
  says so. A host tool's result is the core's own text and is not sent back. A tool that cannot show its output whole
  saves it as it runs to a file of the session, which the result names (`local://12.log`); before the result goes on,
  the entry sends the whole text of each file it names as one more `mask` and writes the `masked` text back, so a
  private key block in it is masked whatever line the result was cut at. Until the call returns the file holds what the
  command printed. A file the core did not redact keeps one sentence that says so, one over 24 MiB too (a command's
  output is saved up to 20 MiB), and a file that is not text is left as it is. The redaction reads the text alone: it
  does not know which file a text came from, so it masks no plain assignment of a shell rc or environment file that a
  command or a search prints, and a range of lines from the middle of a private key block, with neither of its marker
  lines, is not masked.
- A tool's output reaches the model only in the call's result. A command does not run on in the background, where its
  output would come in a message of the engine's own: `async.enabled` and `bash.autoBackground.enabled` are off, so
  `bash` has no `async` and no `notify`, and a task runs to its end inside its call.
- The `tool_limit` of `open` bounds a `bash` command of the session's agent and of its subagents, and nothing else
  (`createToolLimitExtension`, `engine/lina/host-tools.ts`). The call runs with a `timeout` of the limit when it asks
  for more, for 0 (no deadline), or for none while the engine's own default (300 s) is longer; a shorter `timeout`
  holds. The `ask` carries the arguments the model wrote, and the call's line the `timeout` it ran with. A command the
  limit ends is ended with what it started, and its result carries what it printed, the engine's
  `timed out after N s`, and a sentence that the limit ended it and that long work is handed on
  (`engine/lina/past-the-limit.md`). A process a command leaves running with `&` or `nohup` after it returns is not bounded. The
  other tools keep the engine's own deadlines: the fetch of a `read` of an address, `browser`, `lsp`, the search
  tools, an MCP call, and a `task` call as a whole, whose commands each keep the limit. A host tool runs in the core,
  under the core's own limit.
- A path the person writes after `@` is their text and nothing else. The engine would otherwise read each such file,
  or list the folder, and add it to the request before the turn starts, with no tool call and so no `ask`
  (`fileMentions`, off for every session of an engine the core started, a subagent's too).
- The MCP servers of `open` are the only ones connected (`engine/lina/mcp.ts`). The entry waits for each before it
  opens the session. One that does not connect within its time (connecting, then listing its tools) is named on
  standard error, with its URL, header and variable values masked, and left out: it is not tried again, and the
  session has none of its tools. A connection lost later is made again. Their values are used as sent:
  no variable is looked up and no command is run to get one. Each server runs in the engine's own process tree, not in
  a shared daemon (`mcp.shared` is off), and in the engine's own process group. The servers end with the session: when
  the engine's input closes or it fails, it stops each one and what it started before it exits. The core's kill of the
  engine's group ends them and what they started too, so an engine the core kills at once leaves none running (except a
  process that starts a new session of its own, which nothing here follows). On Windows each server has a group of its
  own, as before. The model is offered each of their tools as `mcp__<server>_<tool>`, and a call
  is asked about like one of the engine's own tools, with the `ask`'s `server`. A subagent has the same servers and runs their tools as
  commands of its `bash`, asked about the same way.
- A server cannot be added while the session runs: `o2ctl mcp mount` in `bash` is refused. With no user interface, a
  server cannot ask the person to fill in a form and cannot start a sign-in.
- The models are the ones in `open`, each reached at its `base_url` with its key. The engine's bundled catalogue is
  still listed inside the engine, but no model in it has a key.
- Nothing is read from the user's home folder, the engine's home or the project that could reach a request: no
  settings file, models file, context file, skill, rule, command, hook, tool, extension, plugin, MCP configuration,
  watchdog file, agent file, sign-in or `.env` file. The same holds for a subagent's session, and the task tool offers
  only the agents built into the engine. The engine's own state goes to `LINA_ENGINE_HOME`.
- A subagent's tool calls are asked about like the session's own: a subagent runs on the main thread of the engine's
  process, where it inherits the `ask` hook. The engine's other ways to run one do not carry the hook and cannot start
  here. Worker threads for subagents are off (`task.workerThreads` is 0), and a task that asks for a copy of the
  project to itself is refused (`task.isolation.enabled` is off). The agents the engine starts on its own (advisor,
  lesson capture, security scan) are off by the engine's default, and no frame and no tool call changes a setting.
- The engine starts no helper process for the user (`launch.enabled` is off) and keeps its session leases in the
  engine's home, under `state/`.
- Every request to a model is one the core's `say` caused. The engine's own requests and rewrites of the session are
  off: summarising a long session, pruning old tool results, rules that interrupt an answer and send again, the loop
  guard that cuts an answer which repeats itself and asks again, describing an image with a second model, notices added
  to the person's words, the request that keeps a cache warm, the reminder of processes a command left running
  (`bash.remindBackground` is off), and the reminder about open `todo` items: at the end of a
  turn it would ask the model again with a message of its own, and in a long turn it would add one to the next request
  (`todo.reminders` is off, and the mid-run reminder reads it too). The engine's other push to write a list, a hidden
  message before the first request, is off by the engine's default (`todo.eager` is `default`). A new `todo` list
  would also have a model name the session again, in two requests of the engine's own, though the entry asks for no
  title (`title.refreshOnReplan` is off). The engine's `task` agent runs at `auto`, which would ask a model which
  level to run each subagent at before the subagent's first request: one request, or three when the answer does not
  parse, for each model it tries, and `high` when none answers. The entry runs the `task` agent on the session's model
  at the session's level (`task.agentModelOverrides`), so a subagent's requests carry the turn's effort. The `task`
  tool offers no `effort` of its own (`task.enableEffort` is off by the engine's default). A `say` with `now` during a turn is sent as the core wrote it, with no notice
  wrapped around those bytes.
- A process a command left running with `&` is killed, with what it started, when the session ends
  (`bash.reapBackground` stays on). One started with `nohup` is not: it runs on after the turn,
  unless the core kills the engine while it lives ([Frames the core sends](#frames-the-core-sends)).
- Frames leave on a private copy of standard output, and standard output itself is turned to standard error when the
  entry starts. A worker thread or a child process that prints cannot put a byte into the frames.
- The session's storage is the entry's own (`engine/lina/session-lines.ts`), given to the session builder in code: no
  setting, variable or argument selects another, so the engine's file, SQL and key-value storages are out of reach.
  It keeps the session in memory and writes none of it to disk ([The session's lines](#the-sessions-lines)).
- A subagent's session stays in memory too and is gone when the subagent ends. The core keeps what the subagent
  answered, as the tool result line of the session that started it, and not the lines inside the subagent.
- The engine does not retry a failed model call on its own: `settled` carries the failure, and the wait the gateway
  named, to the core, which sends `retry` ([A turn on the engine](#a-turn-on-the-engine)). For `openai-completions`, `openai-responses` and `anthropic-messages` the HTTP client sends a request once
  (`retry.maxHttpAttempts` is 1), and only an answer that came back empty is asked for again.
- `read` frames come from the engine's `read` tool, for a file or a page. Its search tools send none. `text` is not the
  result the model reads, which numbers lines, pages and summarizes: it is the text the tool held when it read, and the
  entry reads nothing again.
  - Of a file of up to 4 MiB that is the whole file as the tool decoded it, also when the call asked for a few of its
    lines. Above that it is only the lines shown, as the tool cut them, and a call that showed none, such as a range past
    the end, sends no frame. Of a notebook or a document the tool converts it is the converted text.
  - Of a page it is the page as the tool rendered it, before the cut for the model, as far as the 50 MiB it downloads,
    also when the call asked for a few of its lines. An address with a JSON query (`?q=`) or an archive member keeps the
    result: what the query selected, or the member's text or listing (for a binary member, the notice that it is one).
  - A read that failed or was blocked, an empty file, and a page that is empty or could not be fetched send no frame.
    Neither does an address of an image or of a binary the tool only describes, nor a file path that is a directory, a
    video, an image or a binary read without `:raw`, a database, an archive or its member, a JSON query or a profiler
    summary, nor an internal address such as `skill://`.

  The text is on the tool result under a symbol key, so no session line and no model request carries it, and the entry
  removes it once the frames are sent.
- A read of a path that does not exist answers not found. The engine's `read` would otherwise read another file in
  its place, one whose path ends the same way or the file an approved plan names, and the core judged the path that
  was asked for, not that file.
- A read opens the path it was given and no other spelling of it. The engine would otherwise also try the path with
  its shell escapes removed (`\ ` for a blank) and in the spellings macOS gives a file name (a narrow no-break space
  before AM or PM, decomposed accents, a curly apostrophe), and open whichever exists, while the core judged the path
  as written. This holds for every tool that resolves a path to read, the search tools among them. The engine still
  turns a no-break or narrow no-break space in a path into a blank before it resolves it, for the target it reports
  and for the read alike, so a file whose name holds such a space answers not found.
- The targets a `read` reports are the files it reads: the entry applies the `file://` expansion and the recovery of
  a conflict address to the whole path before it asks the tool for its targets, as the read does before it splits a
  list.

`engine/lina/test/engine-frames.test.ts` drives the entry over frames against a local recorder of every outside
address, which passes each model request on to the scripted model the core's tests use, `lina-mock-magpie`
([mock.md](mock.md#played-steps)):
the bytes of the request, one turn with a host tool, `ask` and `verdict` for the session and for its subagents (one
task, an isolated task and twelve tasks at once), `stop`, the named errors, and no request before the first model call.
One test runs the same conversation twice, once with empty folders and once with the home folder, the engine's home,
the project and the folder above it seeded with every file the engine would otherwise discover, and compares the whole
request bodies, the request lines and the folders afterwards.
`engine/lina/test/mcp.test.ts` drives a session with a listed stdio server: the tool offered, `ask` with `server`,
`allow` and `block`, a subagent's call, a server seeded on disk that stays unconnected, the refused mount, a server
that never answers, servers ending with the engine, the masked error and the target of a resource read.
`engine/lina/test/open-frame.test.ts` holds what `open` takes in `mcp_servers` and `tool_limit`.

## The session's lines

A session is the engine's list of lines: a title line, a header, then one line for each thing that happened (what the
person said, one answer of the model, one tool result, a change of model). The engine makes the lines and the core
keeps them. The core is the only store: the engine holds the session in memory while its process lives, and nothing
on its machine survives it.

**The engine's side.** The storage knows which lines the core holds. It writes a change to the pipe first, with a
blocking write, and only then applies it to its own memory; nothing waits for an answer and nothing is queued. A new
line leaves as a `line` frame the moment it is made: the title line and the header when the session is opened, the
person's message before the model is called. When the engine writes the session as a whole (its first write, the
write after one that failed, a write at a new path), the storage compares it with what the core holds and sends one
`rewrite` from the first line that differs. When nothing differs it sends nothing. A session has one list of lines
whatever path the engine gives it, and no frame deletes a session. Other files the session code writes through the
storage (a draft, a marker) are not the session: they stay in memory and send nothing.

**The core's side.** `memory.session_lines` holds one row for each line:

| Column | Type | Holds |
|---|---|---|
| `agent_id` | `text` | The agent of the conversation. The row-level policy of the `memory` schema reads it. |
| `conversation_id` | `uuid` | The session: a row of `memory.conversations`. One conversation is one session. |
| `seq` | `bigint` | The line's index in the session, from 0, without gaps. |
| `line` | `text` | The line exactly as the engine sent it, without its newline. Never parsed again before it is sent back. |

The primary key is `(conversation_id, seq)`. The size of a session is the sum of `octet_length(line) + 1` over its
rows, which is the number the engine counts. A `line` frame adds the row after the last one. A `rewrite` deletes the
rows from `from` on and adds its lines there, after it has checked `from` and `size` against the rows; one that does
not fit changes nothing and ends the session with `size`. Each frame is one transaction, and the rows are stored in
the order the frames came, before any later report of the session is passed on: when the core sees `settled`, the
lines of that turn are rows. When a session ends, whoever ended it, the core reads what the engine had already
written to the pipe before it reports the end, for up to a second, so those lines are rows too. After `size` or
`store` nothing more is stored.

In the same transaction the core adds the message rows the line says, in `memory.messages`, in the shape the rest of
the core reads:

| Line | Message row |
|---|---|
| An answer of the model with text or tool calls | One row with the role `assistant` for each bubble of its text: `content` is the bubble, and the last carries its calls as `tool_calls`. An answer with calls and no text is one row with empty `content`. In a turn the person opened in their conversation with the agent, the text is cut where the stream cuts it, at a `[next]` outside code and at a blank line between two blocks (`split`); in any other turn only at `[next]`. Without a turn, it is one row. |
| An answer that ended in an error (`stopReason` is `error`) | The rows of its text alone: its calls did not run. With no text, none. |
| A tool result | One row with the role `tool`: `tool_call_id`, `tool_name`, and its text as `content`. |
| The result the engine writes for a call of an answer that ended in an error (`details.source` is `assistant_stop_error`) | None. |
| Every other line, the person's message among them | None. The core stores the person's words itself when it sends them. |

An assistant row's `uid` is `agent:<agent>:<conversation>:<message.timestamp>:<bubble>`, where the bubble counts the
rows of one answer from 0; the stream names each bubble by the same uid before its line comes, from the `answer` of
the pieces. A line whose message has no numeric `timestamp` uses the line's id in its place. The timestamp is the
millisecond the model call began, and the calls of one session follow each other, so two answers of a conversation
do not share one; were two to, the second would add no row. A tool row's `uid` is
`agent:<agent>:<conversation>:<the line's id>:0`. A goal's turn is a new session whose lines may repeat an id of an
earlier wake, so in its rows, assistant and tool alike, `<turn>:` stands before that id. A line that comes again in a `rewrite` adds no second row. The
lines follow the engine; the message rows do not: a `rewrite` never changes or deletes one. Their `turn_id` is the turn the core runs in the
session ([A turn on the engine](#a-turn-on-the-engine)); the lines `lina-core data lines` or a compaction writes
derive no row.

**Opening a session again.** The core reads the rows in `seq` order and sends them as `line` frames before `open`.
The new engine process builds the session from them and the next `say` continues the conversation. A turn the old
process was killed in is closed first: for each tool call that has no result the engine adds a result line that says
the call was interrupted, then one line that ends the turn as aborted. Those leave as ordinary `line` frames. The
call is not run again and the model is not called until the next `say`, or a `retry`, which goes on with that turn.

**Conversations from before the engine.** A conversation the core held before the engine has message rows and no
lines. `lina-core data lines` writes, in one transaction for each conversation that has no line, the lines the engine
would open it from (`wire::before`): the engine's image of the request the core builds from those rows.

- The title slot, as the engine writes it for a new session with no title, and the header: version 3, the
  conversation's id, its creation time, and an empty folder, so the engine stays in the folder it was started in.
- For a goal's conversation, nothing more: a goal's turn carries only its own rows.
- For an app conversation with a summary block that is not stale, one summary entry with the block's text and no
  parent, then the rows after the cut. Without a block, or with a stale one, which can hold what the store has since
  forgotten, every row from the start. The rows are the ones a turn's request carries: user rows, the rows of complete
  and interrupted turns, and of each assistant row only the calls whose results follow it.
- An entry's id is its row's id in hex and its times are the row's, so the same rows give the same bytes. Each line is
  what the engine writes back after it has read it, usage included, so its first whole write changes none of them. A
  tool call whose stored arguments are not a JSON object goes with `{}`, and the command counts them.

These lines are written with `lines::seed`, which derives no message row: the rows are already there, and a row
derived again would be a second copy under a new uid. A conversation that has a line is not touched, so a second run
writes nothing. For the same reason the command runs with the core stopped, before the first turn of the engine
([Cut over a database](#cut-over-a-database)). A user row's images are carried as image blocks after its text. A tool
result's images are not carried, only its text.

`lina-core data read-back --engine <lina-engine>` writes nothing. For each served agent with an app
conversation, it finds the oldest and the newest message by search as that agent, checks that the stored entries form
one chain, and starts the real engine on the stored lines, without the store behind it, against a listener of its own
on 127.0.0.1 that refuses every request. One `say` must leave the stored lines as they are, the engine's first new line
must follow the last stored entry, and the one request must carry the newest message and the summary block or the
oldest message. It exits with 1 when a check fails.

`crates/lina-core/tests/session_lines.rs` holds the rows, the three whole writes and the size error against a
throwaway store; `engine/lina/test/session-lines.test.ts` drives the storage with the engine's own session code
through the same three writes; `crates/lina-core/tests/engine_contract.rs` kills the real engine with SIGKILL in the
middle of a turn and opens the session again. `crates/lina-core/tests/session_backfill.rs` writes the lines of
conversations from before the engine; `engine_contract.rs` reads them back through the real engine and runs a whole
turn on one.

## Cut over a database

Run these steps once on a database that holds conversations with message rows and no session lines. On a live instance,
wait for the owner's yes before you start. The core has no turn loop of its own, so the only way back is the backup of
step 2 and the release that ran before ([The way back](#the-way-back)). Steps 2 to 6 use the owner's connection,
`LINA_STORE_OWNER_DSN`: `lina_app` does not see every row.

1. Stop the core and everything else that writes to the database, such as the store's Honcho services: a row written
   during the steps makes the comparison of step 6 fail.
2. Back up the database: `pg_dump --format=custom --file <backup> <database>`.
   `lina-core storage backup <folder> --forge <git url with {repo}>` writes the same dump, as
   `<folder>/<UTC date>/db.dump`, with bundles of the Desk's repositories ([storage.md](storage.md)). Keep the binaries
   of the release that ran before.
3. Migrate the store with the new release: `lina-core migrate`. `serve` does not migrate, and `data lines` needs the
   table of the session lines.
4. Record the data: `lina-core data report before.json`.
5. Write the lines: `lina-core data lines`.
6. Compare: `lina-core data report after.json --before before.json`. The report must show only additions.
7. Check the conversations: `lina-core data read-back --engine <lina-engine>`. It exits with 1 when a check fails.
8. Start the core: `lina-core serve --listen <addr> --engine <lina-engine>`, and what step 1 stopped.

### The way back

Use it when step 6 or 7 fails, or when the core on the engine does not serve as it should.

1. Stop the core and everything else that uses the database: a database with a connection open cannot be dropped.
2. Drop the database, then restore the backup of step 2 with the owner's connection:
   `pg_restore --create --dbname postgres <backup>`. `--create` makes the database again with its grants. Do not pass
   `--no-owner`: each schema keeps the owner it had. Nothing is left of the migrations the new release ran.
3. When the instance has a forge, run `lina-core storage check --forge <git url with {repo}>` ([storage.md](storage.md)).
   Commits and large files written after the backup stay in the forge and the store; the check lists them, and they
   harm nothing.
4. Start the release that ran before, as it was started before, and what step 1 stopped.

Every row written after the backup is lost: the messages, turns and work of the time on the engine. So go back early,
or not at all.

## A turn on the engine

`lina-core serve --listen <addr> --engine <lina-engine>` runs every turn on the engine (`talk::run`), a routine's
fire and a goal's turn among them. `--engine` is required. The engine's home is `LINA_HOME/engine`, and it runs in the
agent's working folder, or in its home when the agent has none or its folder is gone: the turn still runs, and a file
its message names is refused.

One engine process runs one turn of the core. For an app conversation the core starts it on the conversation's stored
lines; for a goal's it starts empty ([A goal's turn](#a-goals-turn)). It opens it with the conversation's stored
prompt, kept as [talk.md](talk.md#how-a-turn-is-stored) says, the host tools, and the turn's model at the core's model gateway. It answers the
engine's requests and closes the engine's input when the session is idle. The turn ends only after the engine's
session has: the engine writes a last line when its input closes, and a line it writes before its session ends is
stored before the conversation's next turn reads the lines or a compaction replaces them.

- **Notes.** When the turn starts the core stores its notes in one transaction: the skills
  the conversation was not told of and the goals that changed. Those rows are how the next turn knows what was told.
  The opening `say` carries the text of the turn's opening message as the stored user row holds it, its images apart
  in `images` (the `[image]` lines of the row's content stand for them and are not sent), and as `notes`
  today's calendar in the agent's time zone, the setup line (model, effort, the person's name), on a core with a forge
  the folder of the Desk's inbox, where the person leaves files for the agents (lina#321), then each note row of the
  turn, joined by blank lines. The system prompt stays the stored prompt alone, so its bytes do not change from
  one turn to the next. The skills note says to load a skill with `skill_view`, which a turn of an app conversation
  is offered, and tells each skill once.
- **Steers.** A message the person sends while the turn runs is stored as a user row of the running turn, sent as a
  `say` with `now` and no notes, and its own stream ends with `done` after `talk.started` names it steered. A message
  that arrives after the last `settled` opens the next turn. A message sent "after this" is a queued turn.
- **What a stop or a failure cut.** An engine drops a `say` it read and had not run when a `stop` follows it or it
  dies, and leaves an answer it aborted out of every later request; a queued turn stopped before its engine started
  has no line at all. Once the last engine of an app turn is gone, a stopped or failed turn adds a line for each of
  its says the session holds no user line of (the opening one with its notes, and each steer as stored), and a
  stopped one adds the text of the answer the stop cut, as a finished answer with that answer's own time. Those lines
  derive no row: the rows are already there. So the next turn's request carries what the history shows.
- **The end.** The core counts the `say` frames it sent and the ones each `settled` counts. The turn ends on the
  `settled` that leaves none uncounted, with its outcome. A `settled` with a `say` still uncounted is passed over: a
  steer crossed it, and its run is part of the turn, whatever outcome the passed `settled` had: a call that failed
  before the steer's run is a `failed` row of `memory.model_calls` and nothing else. After a stop, the first `settled`
  ends the turn as interrupted.
- **Sources.** Each `read` frame of a conversation's turn is a row of `memory.sources`: that turn, the frame's kind,
  `source` as the origin, and the text as the body with its SHA-256 and size, or the frame's digest and size alone. The
  row names the call's tool row, so the core holds a `read` until it has stored the line of the call's result, appended
  or in a `rewrite`; one whose line never comes is dropped with the turn. Before it is kept, the text is masked as the
  core's own file read masks it (private key blocks, known token forms, secret-named fields, and every assigned value in
  a file that holds secrets), with every secret value of the turn's MCP servers masked first, and the origin has those
  values, known token forms and the credentials of a page's address masked. A `tool_result`'s origin is a tool's name, never read as
  a path. A key block is masked only when its END line is there, so above the 4 MiB a private key block that the shown lines cut
  through is not masked. A turn keeps an original once however often it reads it. A row that cannot be written is logged and the turn
  goes on. What a subagent reads is not kept.
- **Usage.** Each `usage` frame is one row of `memory.model_calls` with the purpose `turn`, the turn's id, `failed`,
  `started_at`, `duration_ms` and `first_token_ms`. Its `usage` object is in the gateway's shape: `prompt_tokens` is
  `input` + `cache_read` + `cache_write`, `completion_tokens` is `output`, `total_tokens` their sum,
  `prompt_tokens_details.cached_tokens` is `cache_read`, and `cost` is there when the frame has one. A frame that
  counts no token at all, as for a reply whose gateway reported no usage or a call that failed before any, has no
  `usage` object: the row's is null, so the compaction trigger never reads a prompt of 0 tokens.
  The last one is the turn's `usage` and goes on `run.completed`.
- **The stream.** The talk stream carries `run.started`, then the answer as it is written: the pieces of each answer
  go through the splitter, each bubble starts with `message.started` under the uid its row gets, and its text follows
  as `assistant.delta`. When the answer's line comes, what the splitter holds goes out. When the turn completes, each
  assistant row with text gets `assistant.completed`, after a `message.started` and one `assistant.delta` for a row the
  stream never started, then `run.completed`. Each tool call of an answer's line sends `tool.started` once the line
  is stored, and the call's result line sends `tool.completed`, or `tool.failed` when the result is an error. A call
  still open when the turn fails or stops sends `tool.failed` before the turn's last frames. A host
  tool's step and preview are the host table's; the engine's own tools are named by one table in `talk::run`: `bash`
  is running a command and shows the command, `read`, `ls`, `grep`, `glob` and `find` are reading a file and `edit`
  and `write` writing one, each showing its path or pattern; any other tool is `other` with no preview.
- **Retry.** The core retries a failed model call by these rules. A call that settled `failed` with the
  status 429, 408 or 5xx, or with none (no answer from the gateway, or an empty one), is sent `retry`, up to three
  attempts in all: after 2 s, then 4 s, or after the wait the gateway named when that is at most 4 s. A longer named
  wait fails the turn at once, and so does any other status, but for one case: a 4xx other than 408 and 429, and not a
  refusal as too long, on a request that carried images (`error.images`) is sent `retry` with `images` `false` at
  once, one time in a session. When the turn then settles `completed`, the core remembers that the model takes no images, until it
  stops. A call that had written text is not retried, and a steer
  takes the retry's place. A `stop` during the wait ends the turn as interrupted. Each attempt is its own row of
  `memory.model_calls`. A subagent's run on the engine retries the same way.
- **The `todo` list.** The engine's `todo` list lives for the conversation, not for one turn. Each turn's engine rebuilds it from the stored lines, the last result of a `todo` call that changed
  it, so the next turn and a turn after the core restarts have it. The model sees it only where it saw it before: in
  its earlier `todo` calls and their results in the history, and in the result of a `todo` call it makes now. No
  prompt, note or message of the engine's own carries it. Until a compaction, what the history shows of the list is
  what the tool holds, and `init` replaces it, so an old list does not show the model work it was not given. A list
  for one turn, emptied when the entry opens the session, would leave the history showing items the tool no longer
  holds on every later turn: a `done` for one of them would fail. A compaction does empty the list: the lines the
  core writes for the shortened history carry no tool's details, so a `todo` call after it finds no list, also where
  the kept part of the history still shows one, and the tool's answer says the list is empty.
- **An ended turn's results.** A tool result of a turn that has ended goes out cut when it is longer than 3,000
  characters: its first 3,000 characters, then a line that says how many were left out and that running the tool
  again reads them. A character is a Unicode code point. The core sends the number of stored lines that
  are of ended turns as `open.ended_lines`: the lines before the running turn's own, also when a turn goes on in a new
  engine after a compaction. The `lina` entry cuts the results of those lines in each request (`engine/lina/ended.ts`).
  The results of the running turn go out whole, and the message rows keep the whole text. The lines keep it too until
  a compaction: the lines the core writes for the shortened history hold each ended turn's long result already cut
  (`wire::before`), with the count of the original's characters, and the `lina` entry sends a result that is already
  a cut as it is, so the count stays the original's. The cut depends on a result's text alone, so every request after
  the turn's end carries the same bytes and the cached start of the conversation stays. Only the first request after
  a turn ends changes, once. A web-heavy turn would
  otherwise fill the window until a compaction; the engine's own pruning of old results stays off, as it rewrites the
  session by token counts and the cache's state, so the same result would not go out the same way on every turn.
- **A failure.** A turn that fails on the engine writes one line to the core's log, `lina-core: turn ... failed on
  the engine`, followed by the engine's last standard error ([The boundary](#the-boundary)).
- **Compaction.** The engine's own compaction stays off: the core shortens a long app conversation's session, when
  a turn starts and before its engine does, and while the turn runs (`talk::compact`). The trigger is the one in
  [compress.md](compress.md#the-trigger): the conversation is `stale`, or the newest earlier turn that stored usage had
  `prompt_tokens` of at least three quarters
  of the agent's `context_window`. Over it, the summary refiner covers the older turns, and one transaction places the
  block, the cut and a freshly rendered prompt as a compression does, and replaces the session's lines with the image of
  the shortened history: the lines `lina-core data lines` would write ("Conversations from before the engine" under [The
  session's lines](#the-sessions-lines)), up to the turn that starts. That turn's messages reach the engine as `say`
  frames. The new lines derive no message row: the rows of the summarised turns stay, and search and `open` find them. A
  core killed on the way leaves the old row and lines or the new ones.
- **Compaction while the turn runs.** One engine process holds the session in memory, so the core shortens a running
  turn by starting the engine again on shortened lines. When a `usage` frame of the turn reports `prompt_tokens` of at
  least three quarters of the window and a tool round follows it, the core runs the summary refiner from the round's
  first `tool_call` or `ask` and keeps the answers to that round's frames until it has ended. When a summary now ends after the cut, or the conversation is
  `stale`, it sends `hold` before those answers, so the engine stops before its next model request and writes `held`.
  The core then ends that engine's session as `reopened`: it kills the engine where it stands, before its input
  closes, so the engine writes no line on its way out and records no exit, and reads the session to its end, as at
  the end of a turn, so every line it wrote is stored. One transaction places the block, the cut and the prompt and
  replaces the lines with the image up to the running turn followed by the turn's own lines as the engine wrote them,
  from the person's message on, that message given the image's last entry as its parent. A new engine opens on those
  lines with the new prompt, finds the turn unfinished as after a crash, and the core sends `retry`: the model is
  asked again with the round it had answered, and no tool runs twice. A steer the first engine had not taken in has
  no line, so the core says it again to the new one. A cover starts only when a tool round follows the long prompt:
  an answer that ends the turn leaves it to the start of the next turn. When the refiner left nothing to place, no
  `hold` is sent and the rule is read again at the next `usage`. A turn that settles `failed` with the status 400 or 413 and a
  too-long refusal, read as the core's own client reads one, is shortened the same way and its request sent once
  more; when the place changed nothing, as after a second refusal, the turn fails with the gateway's message.
  The turn stays one turn: one row, one stream, the same `run.started` and one `run.completed`; a steer and a stop
  reach the engine that runs it. What the first engine held only in memory is gone with it, which is why the engine
  does not hold while a process one of its commands left behind still runs. The restart costs one engine start
  ([One engine process for each turn](#one-engine-process-for-each-turn)).

The turn row goes `running`, then `complete` when it settles completed, `failed` with the engine's message when it
settles failed or the session ends, and `interrupted` after a stop, which the core passes on as `stop`.

An app conversation's turn lists the agent's MCP servers in `open`, and the core answers each `ask` that names a
`server` by that server's trust ([mcp.md](mcp.md)). A goal's turn lists none.

The engine opens a conversation from its stored lines alone. A conversation that has message rows and no lines, one
from before the engine, gets its lines from `lina-core data lines` before its first turn on the engine
("Conversations from before the engine" under [The session's lines](#the-sessions-lines)); without them
the engine starts it as a new session and its history is not in the request.

### A goal's turn

A goal's turn stands alone. Each one is a new engine session, opened with no stored line,
and its lines are not stored: the core keeps only the message rows they say, with the turn's id. Nothing reopens a
goal's session. It differs from an app conversation's turn in this:

- **What it hears.** The opening `say` is the turn's user rows as they were admitted, joined by a blank line: the digest,
  and after it the person's message when they opened the turn.
- **Notes.** The calendar, the setup line and the inbox folder, the library skills, and what the person said about the
  goal elsewhere. The stored prompt is rendered again only when its fixed rules changed.
- **Words during the turn.** What the person says about the goal elsewhere while its turn runs reaches the model at
  the turn's next step. Each time a tool call or an `ask` of the turn has its answer, the core
  reads those words; when there are new ones it stores them as a note row of the turn, marks them told by it, and
  sends the note as a `say` with `when` `now` before that answer. The engine takes it in as it does a steer
  (**Steers** under [A turn on the engine](#a-turn-on-the-engine)): the model reads it after the results of the
  round. Words that come after the turn's last answer wake the goal, as before.
- **Skills.** A goal loads no skill: it names them on a task. Its skills note, written on every turn since the session
  is new, lists each library skill
  a worker of the agent's role is given, as its folder name and one line, or that there is none. The note says these are
  the names a task in `plan` may carry.
- **Tools.** The goal's host tools: `goal_set`, `notice`, `open`, `plan`, `report`, `run_note`, `search`, `secrets`,
  `todo_close`, `todo_open`, `verify` and `work_list`. A goal session never does the work
  itself, so an `ask` above the tier `read` is blocked; a read goes through the table below.
- **Usage and rows.** Each `usage` row has the purpose `goal_turn`, and an answer is not cut at blank lines.
- **No compaction.** A goal's turn has no stored line to shorten.

### What the core answers

In an app conversation the host tools are its record tools and the skill tools: `clarify`, `goal_open`, `goal_tell`,
`open`, `remember`, `report`, `routine_set`, `search`, `secrets`, `skill_view`, `skills_list`, `todo_close`, `todo_open`
and `work_list` (`Tools::host`). A variable a skill needs that the person has not given the conversation is asked as a
card, and the person's value reaches the conversation's commands through `env` ([The engine's
environment](#the-engines-environment)). A voice check's turn (`lina-core voice check`) is offered the question card,
the tools that open a goal or a to-do and `remember`, `search` and `open`, and `secrets` only with a vault, and every
`ask` is blocked ([voice.md](voice.md#on-the-engine)). A goal's turn has the table of [A goal's turn](#a-goals-turn),
and a subagent run the one tool of [A subagent run on the engine](#a-subagent-run-on-the-engine). A `tool_call` runs its
tool once; the `tool_result` text is the result object as JSON, and `is_error` is whether it has a top-level `error`. A
name the table does not hold gets a refusal.

An `ask` is answered by a table (`policy::rule`) on what the engine's tool reports the call touches, its `tier` and
`targets`, never on what the call means. The table reads no argument but the command of `bash`, and parses no path
syntax of the engine: the tool resolved its paths as it will run them.

| Call | Verdict |
|---|---|
| `bash` | The terminal's command rules on the `command` text as sent: a hardline command is blocked with the rule's reason, a command the danger rules ask about is a card. Where the operating system holds the command to its scratch folder (Landlock, [above](#the-engines-environment)), a danger rule whose whole danger is a change to this machine's files does not ask: a recursive delete, a `find` or `xargs` delete, `git reset --hard`, `git clean`, a forced branch delete, an overwrite or in-place edit of a system, credential, shell rc or project config file, a raw disk write or format, a package uninstall, a script fed to a shell as a heredoc, and `sudo`, which the hold's no_new_privs keeps from raising. Such a change outside the folder fails as it runs. The rule still asks when the command hands its work to a process the hold does not reach: `ssh`, `scp`, `rsync`, a container or VM tool, `tmux`, `screen`, a scheduler, `systemd-run`, `eval`, or a command word read from a variable. Every other danger rule asks as before, held or not: a force push, a database drop, delete or truncate, a service stop or restart, a signal to many processes, remote content piped to a shell, the cloud metadata address, a secret upload, sending mail, file modes and owners. In an app conversation where the operating system does not hold a command to its scratch folder (no Landlock), a command whose text writes outside that folder, builds or installs is a card too, with the sentence that the terminal writes only in its scratch folder. Any other command runs. |
| `task`, `wait`, `todo`, `web_search` | Allowed: they touch no file here. |
| Tier `read` with `targets` | Each target goes through the read rules, and a refusal blocks with the rule's sentence. An `http` or `https` address whose host, as written, is this machine or its private network is a card: a name with no dot, such as `localhost` or `router`, a name ending in `.localhost`, `.local`, `.internal` or `.home.arpa`, or a loopback, private (10/8, 172.16/12, 192.168/16), shared (100.64/10), link-local (169.254/16, fe80::/10), unique-local (fc00::/7), unspecified, multicast or reserved (224.0.0.0 and above) address, an IPv4 address inside IPv6 included. These are the hosts the engine's own gate holds private. No name is looked up. Any other address is allowed; for a read of a public page, whose tool reports no target, the `lina` entry sends the address as the one target when the read's own URL test (`isReadableUrlPath`) names it one. A folder a search reads whole (the engine's tree key) is judged as that folder, and each file the search then finds a match in is judged too ([below](#a-search-file-by-file)). A file or folder of a skill that the agent's role does not have is blocked, in the library (`<home>/skills`) and in any agent's own skills folder: the skill is the first folder with a `SKILL.md` on the way down to the target, and its `roles` are read as the skills note reads them, so a skill only the person starts is blocked for every agent. A file whose assignments carry secrets, such as a shell rc file, is blocked: the core's own read masks the values of its assignments, and the redaction of an engine result does not know which file a text came from. Any other form blocks. |
| Tier `write` with `targets` | The write rules on each target: a refusal blocks with its sentence, and a write the rules ask about (an instruction file, a path through `.git` or `.ssh`) is a card. A target that is not an absolute path blocks. |
| Tier `exec` with `targets` | Blocked: a read that runs a program on its file (an `ssh://` address, an image inside a PDF). |
| Any other call | Blocked: the tool is not available here, as it did not say which files the call touches. A read of a public web page is one: the engine's read reports no target for it. |

### A call whose arguments are not JSON

When a model's tool call carries arguments that are not JSON, the engine does not run the call and does not ask the
model again for the reply. The call's result is an error that says the arguments are not valid JSON, with the parse
error and the text as sent, and the turn goes on with the broken call and that result in its history. The model reads
why and can send the call again. The core's own loop asked again and stored nothing of the broken reply; that is not
done here, since the reply is parsed inside the engine's loop and the result already tells the model what to repair.
`crates/lina-core/tests/talk/engine_broken_arguments.rs` holds it.

### A search, file by file

A search (`grep`, `ast_grep`) asks about the folder it walks, and then reads every file below it. So when it has run,
and before it shows or reads again anything of a match, the entry sends the core one more `ask` of the same call, of
tier `read`, whose `targets` are the files the search found a match in, each as an absolute path. The core answers it
by the same table: a file a `read` may open is allowed, and a credential store, a secret-bearing environment file or a
file whose assignments carry secrets blocks. An `allow` shows every file. On a `block` the entry halves the files and
asks about each half, until it knows the blocked files one by one. Their matches, and their names among the binary
files that match, stay out of the result, and the result says how many matches in how many files were left out
(`engine/lina/search-left-out.md`). A file the search made itself, a fetched page or a member of an archive, is not
asked about: its source was a target of the first `ask`. The lines that remain pass the redaction as every result
does. A search with no gate set, which is the engine outside `lina`, shows what it found.

### The size of a round's results

A round of tool calls on the engine has no total budget, and no result is kept in a file under the LINA home. The
bound is each result's own cap: a `read` returns one page of a file, about 49 KB at most, and says how to read the
next page; a `bash` result keeps about 50 KB of its output. So the results of a round are at most the number of its
calls times about 50 KB: seven calls put about 357 KB into the next request. The core's own loop held a round under
200,000 characters in total; this bound is looser, and the conversation's compaction is what keeps the request inside
the model's window. `crates/lina-core/tests/talk/engine_round_bound.rs` holds each result under 64 KiB.

### The card

A call that needs the person never waits. Its question becomes the person's to-do at once
([questions.md](questions.md#the-card)): the same call asked twice in a conversation is one open to-do. An approval's
to-do carries what is approved as the item's `todo.approval` ([questions.md](questions.md#the-card)), which the app's
card words. An approval, of a host tool or of an `ask`, is answered with one sentence: the call did not run because it
needs the person's yes, a card now asks them, their answer comes as a new message, and the model is not to ask again or
try another way to the same end, but to end the turn. A `clarify` call gets a result that says the question is a card
and its answer comes as a new message.

`approve` on an approval's to-do writes a row of `memory.call_grants` (migration `0199_call_grants.sql`) in the same
commit that ends the to-do. The next time the same call, same name and same arguments, comes in that conversation
while its summary is the one the to-do showed, the core marks the row used and lets the call through, once, after a
restart too. No row is deleted.

A card of a `bash` command that is one `ssh` call and nothing else, to a machine named as written, with its remote
command in single quotes and no option that runs a local program (`-F`, `ProxyCommand`, `LocalCommand`), carries that
machine and every rule that asks about the command: its `data` is `{"host": <machine>, "lasts":
"conversation", "codes": [<code>, ...]}`, and the app's card shows the first rule's label, the machine and "이 대화
동안" (lina#428). `approve` on it also writes one row `lasting:<code>@<machine>` for each code, which is never marked
used. In that conversation a later command over `ssh` to that machine runs without a card when it has such a row for
every rule that asks about it. A rule with no row, another machine, another conversation and any command a rule asks
about on this machine still card. Any other command, a second command beside the `ssh` call, a redirection, a remote
command in double quotes or unquoted, a host in a variable, gives no such card: the text cannot show for sure what of it
runs here. `policy::LASTING` narrows it to cards whose every rule asks only about a change to files,
so that a push, a database, a service, a signal or a secret ask on every call.

A stop of the turn ends the cards its calls opened: each open to-do a call of that turn asked for ends as the core's
(`ended_by` core), with no answer, in the commit that ends the turn as `interrupted`. It no longer waits for the
person, and an answer sent for it afterwards is answered 409 `not_open`, so an `approve` writes no row of
`memory.call_grants` and words start no turn. The same call made in a later turn asks again, with a new to-do.
The result each of those calls got still says its answer comes as a new message, so the conversation's next turn says
in its notes, beside the calendar, that the questions are withdrawn, that no answer to them will come and that they
are not to be asked again unless the person brings them up, with each question's words. It names the questions of
every stopped turn since the conversation's last turn that ended another way, so a turn after one that was not
stopped says nothing of them.

### What the core records

A `tool_call` of a conversation's turn has a row of `memory.tool_calls` under its `call`, with the agent, the turn and
the tool's name. The row is `staged` before the tool runs, so a secret the tool uses is recorded with the agent
(`work.secret_uses`), and `done` after the result. An `ask` has a row only when it became a card, `done` at once: the
call did not run. A call the turn leaves with no result, stopped or failed, is `unknown`. No row of the engine says
`writes`, so the recovery of a core that died adds no tool row: the reopened session closes the call with a line of its
own. A call id the conversation has already keeps its first row.

The row is the core's record of a tool it runs, and no more. The core's own turn loop stored every call before it ran it
and four behaviours rested on that row. The engine path decides each:

- **A call of the engine's own tools** (`read`, `grep`, `edit`, `bash`, the to-do list) runs inside the engine and
  has no row unless it became a card. Its record is the session's lines, which the core stores.
- **A call id the conversation already has** is not answered from a stored result. The engine takes it as a new call,
  renames it (`<id>_dup1`) within the run and runs it: a provider or gateway may reuse an id for a call that must run
  (a read after an edit, a command run twice on purpose), so a repeated id is the model asking again, or a second
  call of one reply. A model that asks again without progress is for the tool round's guards to stop (lina#259), not
  for the id. For a host tool the renamed call has a row of its own and runs. In a later turn the engine, which starts
  with no memory of the earlier ids, runs it under the id the model sent: the core runs the tool and the id keeps its
  first row, while the model reads the repeat under a renamed id once the conversation is replayed to it.
- **A call a stop or a dead core left unfinished** is not run again. A host call's row goes `unknown`; an engine tool's
  call has no row. On a stop the engine closes each call with a cancelled result; after a dead core the next start
  closes it with a line that says its outcome is unknown.
- **A command's process group** is held by no row. The engine stops its commands when it exits; an engine the core
  kills while it lives, or a core that shuts down, has each process below it found in the process table and killed,
  `nohup` too ([Frames the core sends](#frames-the-core-sends)).

A card's question is kept on the row, with the content version its to-do is keyed by. The history shows it after the
message that made the call ([questions.md](questions.md)), `unanswered` once the turn has ended. When the person
answers, on the card or in words in the conversation, every call that asked it while that to-do was open gets the
answer, and its entry reads `answered`. A to-do the agent or the core ends leaves the entry `unanswered`. A call made
inside one of the engine's subagents has a row, and no message of the conversation carries its id, so the history
shows its card and no entry.

## A subagent run on the engine

A claimed run of the plain subagent is one engine session
(`subagent`). It has no conversation: the session starts with no stored lines, and its lines are not stored and make no
message row. The core opens it with the subagent's system prompt, the goal agent's model and effort, and one host tool,
`artifact`, then sends the run's brief as one `say`.

- **Requests.** A `tool_call` of `artifact` saves the file under the run's claim, as without the engine. Every `ask`
  is answered `block`: a subagent run has none of the engine's own tools.
- **Usage.** Each `usage` frame is a `memory.model_calls` row with the purpose `subagent` and the run's id.
- **The end.** When the session settles completed, the run ends with the text of its last answer as its result. A
  `settled` that failed or stopped, or a session that ends first, ends the run with no result.
- **The cap.** A run may use 8 replies, counted from the `usage` frames of calls that did not fail. An answer of
  the eighth is the run's result. A tool call of the eighth runs and gets no result: the
  core sends `stop` in its place, since a result would only ask the model a ninth time, and the run ends with no
  result.
- **The lease.** The core renews it every third of its length while the session runs, and ends the session when the
  claim no longer holds the run.

## One engine process for each turn

The core starts one engine process for each turn it runs on the engine, an app conversation's on its stored lines and a
goal's on none, and one for each subagent run, and closes it when the turn or the run ends. No process is kept between turns: the next turn starts a new one. One process does not hold
several sessions.

The cost of that shape, measured with the release build on the engine's headless RPC mode, before the `lina` entry
existed. A process is "ready" when it answers its first command, and "idle" five seconds later, when its memory no
longer moves. Every process answered a command again after the wait and sent no request to the outside.

| | Linux x64 (8 cores, 31 GB) | macOS arm64 (M4, 16 GB) |
|---|---|---|
| One process, start | 0.28 s (0.68 s with a new home folder) | 1.0 to 1.2 s |
| One process, memory | 200 MB proportional (246 MB resident) | 125 to 180 MB footprint |
| Ten at once, all ready | 1.2 s (1.9 s with new home folders) | 2.3 to 3.3 s, 8 s in the worst run |
| Ten at once, memory | 1.9 GB proportional (3.3 GB resident) | 1.2 to 1.8 GB footprint |

- Memory is the engine and the one helper process it starts. On Linux it is the proportional set size, which counts a
  shared page once; the resident sum counts it for every process. On macOS it is the physical footprint; the resident
  size there also counts the mapped binary and is not a cost.
- The Mac ran other work during the measurement, so its numbers are wider than the Linux ones.
- On its first start in a home folder the engine copies its native add-on there, about 130 MB. That copy is the 0.4 s
  between the two Linux start times, which is why the home folder is one for the install and not one for each session.
- The first start of a newly built binary on the Mac took 14.6 s once. The cause was not looked for.

A session costs about 0.2 GB while its process runs and under a second to start again. Holding several sessions in
one process would save part of that memory, at the price of rewriting the engine's process-wide state outside
`engine/lina/`, and a process could then no longer be killed, or given its own folder and environment, for one
session alone.

## The engine's home folder

The engine keeps its own state in the folder the core names in `LINA_ENGINE_HOME`: one folder for the install, shared
by every session. It holds the copy of the native add-on (`natives/`), the engine's small databases and its logs. The session's
lines are not there: they go to the core as `line` frames. The engine's session code writes an image of 1024 base64
characters or more as a `blob:` reference to a file in `blobs/`; the engine puts the bytes back before a line leaves
it, so the core's lines need no file of this folder. Each engine process writes those files to a folder of its own,
`blobs/<pid>`, and removes it as it exits; an engine the core killed leaves its folder, and the next engine to start
removes the folders of processes that no longer run. Once a turn has ended its images are not in `blobs/`. Its expected size is about 160 MB; a new folder measured
113 MB on macOS and between 132 and 194 MB on Linux after one start, nearly all of it the add-on. That figure is what to expect, not a limit: nothing fails a run
or a check on the folder's size.

## CI lane

`.github/workflows/engine.yml` ("Engine") runs on a pull request or a push to `dev` that changes a path under `engine/`
or the workflow itself, and by hand. `scripts/ci/classify_changes.py` keeps `engine/` out of every lane of `ci.yml` but `contract`, so
a change only under `engine/` starts no other job there, and a change outside it does not start this one. Its jobs run on
GitHub's runners: the project's own runners have no bun and no build tools for the add-on.

- **Engine add-on and binary** (Linux x64 on `ubuntu-24.04`, macOS arm64 on `macos-15`): builds the native add-on,
  then `lina-engine`, and starts it once. An add-on built from the same Rust sources, lockfile, toolchain and build
  scripts is restored from the cache instead of being built again.
- **Engine checks**: the provider sign-in check (below) and the type-check, `bun run check:ts`.
- **Engine tests**: on Linux x64 with the add-on from the first job, one job for `bun test lina/test`, which first builds the scripted model `lina-mock-magpie` with cargo, and one for each of
  upstream's test buckets (`engine/scripts/ci-test-ts.ts`): the fast workspace packages, the native packages, and the
  coding-agent singleton, UI, runtime and native buckets, the last in three shards. Run as one job, the buckets go one
  after another and stop at the first failing chunk. A few of upstream's tests fail one run in a few on GitHub's runners and skip
  themselves there only, when the lane sets `LINA_HOSTED_RUNNER`, each with the reason next to it: the eval file-change
  tracker tests, the image question timeout, a browser relay PDF download, a browser fill, the crashed-renderer
  browser tabs, an extension hook test whose bash result is not the hook's text one run in a few,
  a process stop and a cancelled bash job whose grace a loaded runner outlasts, the eval touch hook's
  nested-checkout tests, whose report waits 2 s for its answer, and a shell interrupt its program handles. The native bucket's shards run two
  chunks at a time, so a shard's browser chunks do not all run at once on the runner's four CPUs.

`.github/workflows/ci.yml` also has **Engine contract** (job `engine_contract`). It builds `lina-engine` from the tree
and runs the test targets of `lina-core` that need the `engine` feature ([ci.md](../ci.md) names them).
`crates/lina-core/tests/engine_talk.rs` holds the talk route's tests of a turn (`tests/talk/`),
carried from the core's former loop: with the `engine` feature every test core is served on the real engine
(`server::engine` in `tests/server/mod.rs`), and each test reads the stream, the history, the rows and the requests the
scripted model received. The targets carried whole, such as `tests/questions.rs`, work the same way. A file a test's
`bash` command leaves for the test is written under `$TMPDIR`, the scratch folder, as a command of a turn writes nowhere
else, and the test reads it through `written` in `tests/talk/harness.rs`, the one helper that gives such a path
(`tests/questions.rs`, a target of its own, reads its log in that folder itself). In
`crates/lina-core/tests/engine_contract.rs` the core's own pump starts
the engine as `lina-engine lina` and drives one turn with a host tool, and a stop, against the scripted model of
`lina-mock-magpie`, and `lina-core serve --engine` runs whole turns on it: among them a command that asks,
which ends its turn with one card and runs once in the turn after the person's yes, and a subagent's command, blocked
with the core's reason. The ordinary Rust lane builds no engine and does not build these tests: the test target needs
the cargo feature `engine`, which the job turns on, with `LINA_ENGINE` set to the binary. No test is marked ignored:
`scripts/ci/cargo_test_parallel.py`, which runs the tests in both lanes, fails a test binary that reports one. The job
runs on any change outside `app/`, and when the diff is empty (the `contract` lane), on pull requests and merge-queue
entries, and always on GitHub's `ubuntu-24.04`. It is meant to be a required check on the main branches: it lives in
`ci.yml` because that workflow also runs on `merge_group`, where a skipped job passes.


## Models come only through the gateway

The engine reaches models only through the model gateway the install attaches to: keys come from the environment or the models config LINA passes in, never from a prompt. It offers no model-provider sign-in path: no subscription login, no OAuth or device-code flow to a model provider, no login that imitates another program, and it stores no provider token.

The cut is made at the seams, so upstream merges stay small. The files that only served a sign-in are deleted. In files upstream keeps changing, only the point where a sign-in is offered or a token is written is cut: the provider registry builds no login or token refresh, the CLI, slash commands and RPC have no `login` or `logout`, `auth import` rejects credentials, the credential store refuses a provider OAuth token (MCP OAuth tokens still store), the subscription-only providers are not registered, and the Anthropic request path never takes the branch that imitates Claude Code. Code behind those seams stays in the tree, unreachable.

Two tests hold this in the engine lane:

- `engine/lina/checks/provider-login.ts` fails when a deleted sign-in file or its wiring comes back, for example from an upstream merge. `engine/lina/test/provider-login.test.ts` shows it failing on an invented login module, and passing on the tree.
- `engine/lina/test/no-provider-login.test.ts` drives the real engine: no provider is listed for sign-in, even after an extension registers a login; `login` reaches nothing from the CLI or RPC; `auth import` stores nothing; the store refuses a provider OAuth token; a request with an OAuth-shaped key carries none of the headers that imitate Claude Code.

## A headless start sends nothing out

A headless start sends no request to the outside before the first model call. The model catalogue fetch, the reads of
the providers' public model lists, the package registry read, the connection prewarm, the marketplace check, the update
check and the quality-report tool are off in code, not by a setting. `engine/lina/test/startup-requests.test.ts` starts
the engine with every outbound address pointed at a local recorder and fails if one request arrives.

## Upstream merges

`scripts/engine-upstream-pr.sh` merges upstream's `main` into `engine/` with `git subtree pull --squash` and opens one
pull request into `dev` on a new branch `engine/upstream-<sha>`, labelled `no-issue`. It never pushes `dev` or `main`.
Upstream changes to a file LINA deleted stay dropped, and a file the merge brings that the sign-in check flags is
removed (or put back to LINA's version). The pull request body lists every dropped path, every conflict (committed
with its markers, so the lane fails until it is resolved) and the result of the engine tests it ran. It exits without a pull request when upstream has not moved. It is a command run by hand;
whether it also runs on a schedule is decided separately.

```
scripts/engine-upstream-pr.sh            # merge, run the engine tests, push the branch, open the pull request
scripts/engine-upstream-pr.sh --no-test  # leave the tests to the engine lane
scripts/engine-upstream-pr.sh --no-push  # try the merge in a temporary worktree and print the body
```
