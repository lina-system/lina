# The engine

## The boundary

The core and the engine are two processes. The core starts one engine process for a session and talks to it over that
process's standard input and output. There is no socket and no HTTP between them. The core remembers and guards: it
keeps the session's lines, runs the host tools and answers every "may I". The engine thinks and acts: it runs the model
loop and its own tools.

Every message is a frame: one JSON object on one line of UTF-8, ended by a newline, with a string `type`. A line is at
most 64 MiB. The engine's standard error is not part of the protocol and is never read as frames.

The protocol version is `1`. The first frame of each side carries it: the engine's `hello` and the core's `open`. The
two sides are built from one tree, so there is no negotiation: a side that reads a version it does not speak ends the
session with the error `version`.

The core's side is the `wire` module (`crates/lina-core/src/wire/`): `frame` holds the frames and the decoder,
`session` is the state machine of one session, with no I/O, and `pump` starts the engine and moves frames between the
pipes and the state machine.

## Frames the engine sends

| Type | Fields | Meaning |
|---|---|---|
| `hello` | `version` (number) | The engine has started. Always its first frame. |
| `line` | `line` (string) | One line of the session to keep. The core stores the string as it is. The engine writes it to the pipe at once and does not wait for an answer. |
| `tool_call` | `id` (string), `tool` (string), `arguments` (object) | Run this host tool. The core answers with one `tool_result` of the same `id`. |
| `ask` | `id` (string), `tool` (string), `arguments` (object) | May the engine use this tool with these arguments? The core answers with one `verdict` of the same `id`. The engine does not start the tool before the answer. |
| `piece` | `text` (string) | A piece of the answer, in the order it was written. |
| `usage` | `model` (string), `input`, `output`, `cache_read`, `cache_write` (numbers of tokens), `cost` (number, optional) | What one model call cost. |
| `read` | `tool` (string), `source` (string) | A tool read this file path or address. |
| `settled` | `says` (number), `outcome` (`completed`, `stopped` or `failed`), `error` (object, only with `failed`): `message` (string), `status` (number, optional), `retry_after_ms` (number, optional) | The turn is over. `says` is how many `say` frames the engine read since its last `settled`: the one that started the turn, the ones that steered it or were queued, and the ones a `stop` dropped. A `say` and a `settled` can pass each other in the pipes, so the core counts: while it has sent a `say` that no `settled` has counted, a turn is still to come. A `say` the engine reads after it wrote `settled` starts a new turn. |
| `error` | `name` (string), `message` (string) | The engine cannot go on. It exits after this frame. `name` is `version`, `malformed`, `unknown_frame` or `failed`. |

One invented example of each:

```json
{"type":"hello","version":1}
{"type":"line","line":"{\"type\":\"message\",\"role\":\"user\",\"text\":\"Is the build green?\"}"}
{"type":"tool_call","id":"c1","tool":"search","arguments":{"query":"build status"}}
{"type":"ask","id":"a1","tool":"bash","arguments":{"command":"rm -r build"}}
{"type":"piece","text":"The build is "}
{"type":"usage","model":"example-large","input":1200,"output":85,"cache_read":0,"cache_write":0,"cost":0.0049}
{"type":"read","tool":"read","source":"notes/plan.md"}
{"type":"settled","says":1,"outcome":"failed","error":{"message":"429 slow down","status":429,"retry_after_ms":120000}}
{"type":"error","name":"unknown_frame","message":"no frame is named \"pause\""}
```

## Frames the core sends

| Type | Fields | Meaning |
|---|---|---|
| `open` | `version` (number), `system_prompt` (string), `tools` (list of `name`, `description`, `parameters`), `models` (list of `id`, `api`, `base_url`, `api_key` (optional), `context_window`, `max_output`, `reasoning`), `model` (string) | Opens the session. Always the core's first frame, sent after `hello`. `system_prompt` is the whole system prompt: the engine sends the model exactly this text. `tools` are the host tools, each with a JSON Schema for its arguments. `models` is the table of models the session may use, each reached at `base_url`, and `model` is the `id` the session starts on. |
| `say` | `text` (string), `when` (`now` or `after`) | What the person said. With no turn running, either value starts a turn. During a turn, `now` steers it and `after` is taken up when it would have settled. |
| `stop` | none | Ends the running turn and drops every `say` the engine read before the `stop` and has not run yet. The engine answers with `settled` and the outcome `stopped`. With no turn running it does nothing. A `say` read after the `stop` starts a new turn. |
| `tool_result` | `id` (string), `text` (string), `is_error` (boolean) | The result of the `tool_call` with this `id`. The engine passes over a `tool_result` or a `verdict` whose `id` it no longer waits for: the turn may have ended while the answer was on its way. |
| `verdict` | `id` (string), `verdict` (`allow` or `block`), `reason` (string, only with `block`) | The answer to the `ask` with this `id`. |

One invented example of each:

```json
{"type":"open","version":1,"system_prompt":"You are the build helper.","tools":[{"name":"search","description":"Searches the notes.","parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}],"models":[{"id":"example-large","api":"openai-completions","base_url":"http://127.0.0.1:4000/v1","api_key":"invented-key","context_window":200000,"max_output":8192,"reasoning":true}],"model":"example-large"}
{"type":"say","text":"Is the build green?","when":"now"}
{"type":"stop"}
{"type":"tool_result","id":"c1","text":"The last build passed.","is_error":false}
{"type":"verdict","id":"a1","verdict":"block","reason":"The folder holds the release."}
```

The model gateway's address and key reach the engine only in `open`. The core closes the engine's standard input to
end a session, and the engine exits. It has the stop time to do so. Then the core kills the engine's whole process group,
as at every end of a session, so nothing the engine started outlives it.

## How a session ends in an error

The session ends, the engine's process group is killed, and the core reports one named error. None of them leaves the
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

A turn that fails is not a session error: `settled` with the outcome `failed` leaves the session open. A failure with
the status 429 is typed as a rate limit and carries the wait the gateway named, when it named one.

## The engine's environment

The core starts the engine in a process group of its own, with a cleared environment: only `PATH`, `HOME`, `USER`,
`LANG`, `LC_ALL` and `TMPDIR` are inherited, and `LINA_ENGINE_HOME` names the folder the engine keeps its own state
in. The engine's environment holds no database address and no vault credential.
