# Shell hooks and webhooks

No turn calls a server's tools ([mcp.md](mcp.md)) or fires a hook. The core reads the hooks when it starts. The page
below describes the behaviour [#115](https://github.com/lina-system/lina/issues/115) decides.

`lina-core serve` reads `LINA_HOME/hooks.json` once, before it listens. The file names shell hooks, commands the core
runs at five points of a turn, and outbound webhooks, addresses the core POSTs those events to. A missing file means
neither; an unreadable or malformed file is logged with the position of the fault and means neither. A change to the
file takes effect at the next start.

```json
{"hooks": {
  "pre_tool_call": [{"command": "~/hooks/guard.sh --strict", "matcher": "terminal|patch", "timeout": 30,
                     "fail_closed": true}],
  "post_llm_call": [{"command": "/usr/local/bin/audit-turn"}],
  "outbound": [{"url": "https://example.test/lina", "events": ["post_tool_call", "post_llm_call"], "name": "audit",
                "secret_env": "AUDIT_SECRET", "matcher": "terminal", "timeout": 10}]
 },
 "hooks_auto_accept": false}
```

Each member of `hooks` other than `outbound` is an [event](#events) and holds its list of hooks. Any other name is
logged and ignored, and so is a member that is not a list. Each entry is read on its own: one with no `command`, or
with a member of the wrong type, is logged and dropped, and the others stay.

- `command`: the program and its arguments, split into words as a POSIX shell quotes them. No shell runs it, so no
  pipe, redirection or variable is expanded; only a leading `~/` of the first word becomes the home folder.
- `matcher`: for `pre_tool_call` and `post_tool_call` only, a regular expression that must match the whole tool name:
  `terminal|patch` matches `terminal` and `patch`, not `terminal_x`. One that does not compile matches the tool of
  exactly that name. Without it the hook runs for every call; on the other events it is ignored.
- `timeout`: whole seconds, default 60. One below 1 is 60, and one above 300 is held to 300 with a log line.
- `fail_closed` (or `failClosed`): for `pre_tool_call` only, see [Failures](#failures).

The hooks of one event run one after another, in the order of its list.

## Consent

The core never asks the person about a hook and writes no approval. A hook is kept when `hooks_auto_accept` is
`true`, or when `LINA_HOME/shell-hooks-allowlist.json`, the file the Python tree writes when the person approves a
hook, has an approval with its event and its exact command:

```json
{"approvals": [{"event": "pre_tool_call", "command": "~/hooks/guard.sh --strict"}]}
```

Other members of an approval are not read. A hook that is not kept is logged once, with its event and command, and
dropped at start, so it never runs. A webhook target needs no approval.

`lina-core serve --safe-mode on` reads neither file, runs no hook and sends no webhook, and logs one line that says
so. The default is `off`.

## Events

| Event | When it fires | What its reply can do |
| --- | --- | --- |
| `pre_llm_call` | once a turn, after the turn starts and before its tools are offered and its first model request | veto the turn, or tell the model context in a row every later request carries |
| `pre_tool_call` | for each call of a round that would run, before its question to the person; not for a call the core answered itself (a call id the conversation already has, or arguments that stay invalid), and for no call once a message waits to steer the turn ([talk.md](talk.md#a-message-while-a-turn-runs)); a message that arrives while the hooks run steers the turn too, so no question opens after them | block the call, or change its arguments |
| `post_tool_call` | for each call that started, after the round's calls ran and before the results are stored, with its result; a call a steer kept from starting fires none | nothing |
| `pre_verify` | when a reply with text and no calls would end a turn that edited files, at most 3 times a turn | keep the turn going with a row every later request carries |
| `post_llm_call` | once for each turn that completed, a vetoed one too, after its `done` frame and the end of its stream | nothing |

The calls of a round fire their tool events together; the hooks of one call run in order. A turn edited a file when a
`patch` or `write_file` call of it ran and its result has no top-level `error`.

## What a hook is sent

A hook gets one JSON object on stdin, which then closes; a hook that does not read it is no failure.

```json
{"hook_event_name": "pre_tool_call", "tool_name": "terminal", "tool_input": {"command": "ls"},
 "session_id": "<conversation id>", "cwd": "/srv/project", "agent": "<agent id>",
 "extra": {"tool_call_id": "call_1", "turn_id": "<turn id>"}}
```

`tool_name` and `tool_input` are `null` at the turn events. `tool_input` is the call's arguments: for
`pre_tool_call` as an earlier hook of the same call left them, for `post_tool_call` the ones the call ran with.
`cwd` is the folder the hook runs in: the agent's working folder, or the core's own when the agent has none.

| Event | `extra` |
| --- | --- |
| `pre_tool_call` | `tool_call_id`, `turn_id` |
| `post_tool_call` | `tool_call_id`, `turn_id`, `result`: the call's result |
| `pre_llm_call` | `turn_id`, `model`, `user_message`: the turn's opening message as stored |
| `post_llm_call` | `turn_id`, `model`, `user_message`, `assistant_response`: the text of the turn's last message |
| `pre_verify` | `turn_id`, `model`, `attempt`: how often pre_verify kept this turn going, from 0; `final_response`: the text of the reply's last message; `changed_paths`: the files the turn edited, sorted |

A hook's environment is the one `crate::process` gives a command, the core's own without the
credentials of the core, the providers, the tools and the gateways, plus `LINA_HOME`.

## Replies

A hook may print one JSON object on stdout; empty stdout says nothing.

- `pre_tool_call` reads two dialects. `{"action": "block", "message": "..."}` or `{"decision": "block", "reason":
  "..."}` blocks the call (each dialect reads the other member when its own is missing, and `Blocked by shell hook.`
  when both are). The call never asks, never runs and sends no tool frame; its result is `{"error": "<message>"}`, so
  the model reads why. The first block ends the call's hooks. `{"action": "modify", "args": {...}}` or `{"decision":
  "modify", "tool_input": {...}}` sets those members in the call's arguments, keeping the others. The next hook of the
  call, the question, the run and the repeat guard see the changed arguments; the stored call keeps the ones the model
  sent. The Python tree's `approve` reply is not read: a hook that prints it says nothing.
- `pre_llm_call`: a block in either dialect vetoes the turn. No model request is made, and the message is the turn's
  final answer, streamed as one message and stored as the reply of a halted round is; messages waiting to steer it
  stay for the next turn. Otherwise `{"context": "..."}` with text adds context: the contexts of the event's hooks,
  joined by a blank line, are stored before the turn's first request as a user row of the turn, under the first line
  `[LINA hook]` and a blank line. Every later request of the conversation carries the row as stored, so a message
  already sent never changes and the prompt cache holds; the opening message stays as the person sent it, and the
  history does not show the row.
- `pre_verify`: `action` or `decision` equal to `continue` or `block`, in any case, with a non-empty `message` or
  `reason` keeps the turn going. One transaction stores the reply and a user row of the turn that holds the trimmed
  message under the first line `[LINA hook]` and a blank line, and the turn makes its next request. Every hook of the
  event runs; the first such reply in list order wins. As the context row, every later request carries it and the
  history does not show it.
- `post_tool_call` and `post_llm_call`: the reply is not read.

## Failures

- A hook that cannot start (`command not found`, `command not executable`, a command that cannot be split into words)
  or that runs past its timeout is logged and says nothing. A hook that exited in time never counts as timed out: it
  gives its exit code and what it printed, even when a child it left in the background still holds its stdout or
  stderr ([Time](#time)).
- Exit code 2 of a `pre_tool_call` hook blocks the call. The message is the one of its block reply when stdout has one,
  else the first 400 characters of its stderr, else `Blocked by shell hook.`. At the other events, 2 is any non-zero
  code.
- Any other non-zero code is logged with the first 400 characters of stderr, and stdout is still read. A signal that
  ended the hook counts as 128 plus its number.
- Stdout that is not a JSON object is logged, without its text, and ignored.
- A `pre_tool_call` hook with `fail_closed` that gives no directive after one of these blocks the call with
  `hook <command> failed closed: <reason>`. The reason is why it could not start or `timed out after <n> s`,
  `hook exited <code> with no directive`, or `unparseable stdout (expected a JSON object)`. A fail_closed hook that
  exits 0 with empty stdout, or with an object that is no directive, lets the call run.

## Time

A hook is held by its own timeout and by nothing else: 60 seconds unless its `timeout` says otherwise, at most 300.
Writing its stdin, waiting for it to exit and reading its stdout and stderr all fall within that time. Its exit
decides the run: from then on stdout and stderr are read until they end, at most 300 ms more, and then its group is
ended, so a child it left in the background cannot hold the run, and what such a child writes later is lost.
The tool hooks run outside the round's tool limit, `pre_tool_call` before the
question and `post_tool_call` after the tools ran, so a tool hook has one limit, not two.

A hook runs in a process group of its own, and the whole group is ended when the hook's run ends in any way: it
exited, its timeout passed, or a stop dropped the turn while it ran. Nothing a hook starts outlives the event that
fired it. The core's shutdown ends the groups still running, and on Linux a hook dies with the core. A stop leaves the
store as any stop does ([talk.md](talk.md#the-stop-path)).

`post_llm_call` runs after the person has the whole reply, but the next turn of the conversation waits for it.

## Outbound webhooks

Each entry of `hooks.outbound` is a target; a malformed one is logged and dropped.

- `url`: an `http` or `https` address; any other drops the target.
- `events`: the [event](#events) names it is sent. An unknown name is logged and ignored, and a target left with none
  is dropped.
- `name`: names the target in log lines; without it, its `url` does.
- `secret_env`: the name of an environment variable of the core that holds the signing secret. It wins over `secret`.
  When the variable is unset or empty, the deliveries go unsigned and one line is logged at start.
- `secret`: the signing secret itself.
- `matcher`: as a hook's, for the tool events only: it is read when the target names a tool event, and the target's
  other events are always sent.
- `timeout`: seconds for each try, default 10, held to 1 to 60.

Each time an event fires, each target that wants it gets one delivery: the object a hook is sent at that event, plus
`delivery_id` (a fresh UUID as 32 hex digits) and `timestamp` (UTC, RFC 3339 with microseconds and `Z`). It is sent
as the event was fired: a `pre_tool_call` delivery has the arguments the model sent, before any hook changed them, and
goes out even when a hook then blocks the call. The body is written to bytes once and POSTed with these headers:

| Header | Value |
| --- | --- |
| `Content-Type` | `application/json` |
| `User-Agent` | `lina-core` |
| `X-Hermes-Event` | the event name |
| `X-Hermes-Delivery` | the `delivery_id` |
| `X-Hermes-Signature-256` | `sha256=<lowercase hex HMAC-SHA256 of the body, keyed with the secret>`, when the target has a secret |

A receiver checks the signature over the raw body it read, before it parses it.

Firing an event only queues its deliveries, so a target never holds a turn or the reply to the person, and what it
answers changes nothing the core does. One worker sends the queued deliveries one at a time. The queue holds 256; a
delivery that finds it full is logged and dropped. A 2xx answer ends a delivery. A 5xx, or a request that fails or
times out, is sent once more a second later with the same body and headers, then logged and dropped. A 3xx or a 4xx
is logged and final; no redirect is followed. Deliveries still queued when the core stops are lost. The requests use
the proxy that the core's environment names, if any.
