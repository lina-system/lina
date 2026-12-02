# MCP servers

`lina-core serve` reads `LINA_HOME/mcp.json` before it listens, starts every server it names at once, and offers each
server's tools to every turn beside the core's own, through the same [tool round](tools.md#the-tool-round). A missing
file is first written with the [default web servers](#default-web-servers), which are connected on the first turn, not
at start; an unreadable or malformed file is logged and means no servers.

```json
{"mcpServers": {
  "files": {"command": "prog", "args": ["--flag"], "env": {"TOKEN": "..."}, "timeout": 120, "connect_timeout": 60},
  "web": {"url": "https://example.test/mcp", "headers": {"Authorization": "Bearer ..."}},
  "mail": {"url": "https://mail.example.test/mcp", "auth": "oauth", "trust": "untrusted",
           "tool_costs": {"send": 1, "search": [1, 5]}, "spend_limit": 20, "cost_unit": "credits"}
}}
```

- A server with `command` is a stdio server: a child process that speaks newline-delimited JSON-RPC. It inherits only
  `PATH`, `HOME`, `USER`, `LANG`, `LC_ALL`, `TMPDIR` and `SHELL` from the core, then its `env`; its stderr goes to the
  core's log. It reads EOF on its stdin and exits when the core ends.
- A server with `url` is a Streamable HTTP server; its `headers` go on every request.
- `connect_timeout` (seconds, default 60) bounds start, `initialize` and `tools/list` together. A server that fails or
  runs over is logged as `lina-core: mcp server '<name>' did not start: <reason>` and skipped; the core goes on.
- A tool is named `mcp__<server>__<tool>`, each part with every character outside `[A-Za-z0-9_]` made `_`. A name over
  64 characters keeps its first 55 and an 8-character sha256 suffix; a name an earlier tool took gets a suffix hashed
  from the server and tool as listed.
- A call has `timeout` seconds (default 120), and the round's limit ([tools.md](tools.md#the-tool-round), 60 seconds
  by default) ends it when that is shorter. The model reads the result's text parts, its embedded resources' text
  and its resource links (URI, name, MIME type) as `{"result": ...}` (with `structuredContent` when given), or
  `{"error": ...}` when the server says the tool failed, the server crashed or closed the connection, the call timed
  out, or the server answered an error. Every MCP call counts as one that may have had an effect.
- The values of a server's `env` and `headers` are masked as `«redacted-secret»` in every log line, result and error,
  so none reaches a log, a live event or a stored row.

## The trust gate

`trust` is `"full"` or `"untrusted"`; a server without it is trusted in full, and any other value is logged and means
untrusted. A call of an untrusted server's tool asks the person for approval before it runs
([questions.md](questions.md)), unless the server lists the tool with `annotations.readOnlyHint: true`. A missing
hint, `false`, or a value that is not a boolean means the tool may write. The approval shows the server, the tool and
the call's arguments, cut to 1,200 characters. The question comes before any message to the server. A rejected call
never reaches the server, and the model reads that the person rejected it.

`tool_costs` declares what one call of a tool costs: a number, `[low, high]`, or `{"credits": ..., "note": "..."}`.
`spend_limit` is the most one conversation spends on the server before a call asks, and `cost_unit` (default
`credits`) names the unit. Each call of a tool with a cost is counted at the top of its range, also on a server
trusted in full. A call that takes the conversation's count past the limit asks for approval and shows the cost and
the count. The count is the core's memory: a restart sets it to zero. A rejected call stays counted. A malformed
`tool_costs`, `spend_limit` or `cost_unit` keeps its server from starting.

## What a server asks during a call

A request the server sends while one of its tools runs is answered by that call. The call's `timeout` is extended
by the time each answer took, so the time the person takes does not count; the time the server takes always does. The
round's limit ([tools.md](tools.md#the-tool-round)) is not extended and counts the person's time too: a form not
answered before it ends the call as timed out, and its question is withdrawn. A call that the limit or a stop ends
sends the server no answer to a request it left open.

- `elicitation/create` with a form puts one clarify question to the person for each property of `requestedSchema`,
  in the schema's order: the server's `message`, then the property's `title` or name and its `description`. An `enum`
  offers its strings as choices and a boolean offers `yes` and `no`. The answers go back as
  `{"action": "accept", "content": {...}}`, each with its property's type. An empty answer leaves out a property the
  form does not require. A form with no property asks the message once, with `accept` and `decline`. The person can
  also answer a form's question by writing to the conversation, as for any clarify question
  ([questions.md](questions.md#an-answer-typed-on-the-talk-route)). The words become that property's answer; words
  that do not fit decline the form, and they are not kept as a message. Only one form is open in a conversation at
  a time: a second call's form waits for the first.
- The answer is `{"action": "decline"}` when an answer is empty for a required property or does not fit its type or
  its choices, when the elicitation is not a form (URL mode), and when nobody can see the question: the turn's stream
  is closed, or closes while the question waits. A form's question also ends at the question limit
  ([questions.md](questions.md#when-nobody-answers)); the form is declined and no to-do is made.
- `ping` gets an empty result. Every other request, `sampling/createMessage` among them, gets the JSON-RPC error
  -32601 `<method> is not supported`, and the call goes on.

## A changed tool list

A conversation is offered the tool definitions of its first turn until the core restarts. When a server sends
`notifications/tools/list_changed`, the core lists that server's tools again before the first turn of the next new
conversation, logs `lina-core: mcp server '<name>' changed its tools: added a; removed b`, and offers the new list to
new conversations only. A tool a server removed stays in the conversations that hold it, and a call of it gets the
server's own error. When the server cannot be listed again, the failure is logged and its last list stays.

## OAuth

An HTTP server with `"auth": "oauth"` is sent `Authorization: Bearer <access token>` from the files `lina mcp login`
stores under `LINA_HOME/mcp-tokens/`: `<name>.json` (the tokens), `<name>.client.json` (the client registration) and
`<name>.meta.json` (the authorization server's metadata). `<name>` is the server's name with every character that is
not a letter, a digit, `_` or `-` made `_`.

- The core never opens a sign-in. A server with no stored token is logged as
  `lina-core: mcp server '<name>' did not start: it needs a sign-in: no token is stored for it`, and the turns go on
  without it.
- When the server answers 401, the core reads the token file again and uses a token another process stored there.
  Otherwise it refreshes: a form POST of `grant_type=refresh_token` to the `token_endpoint` of `<name>.meta.json`,
  or to `/token` on the server's origin without that file. The client authenticates as `<name>.client.json` says.
  The new tokens replace the file in one rename, with mode 0600. The request is then sent once more.
- A second 401, or a refresh that fails, gives `it needs a sign-in: the server refused the stored token and it could
  not be refreshed`: at start as the reason the server did not start, in a call as the `{"error": ...}` the model
  reads. A failed refresh is logged with its HTTP status only.
- The access token, the refresh token and the client secret are masked like the values of `env` and `headers`.

## Default web servers

When `mcp.json` is missing, `serve` writes one with two hosted servers. An existing file is never changed, and
`lina-core serve --web-seed off` writes none; the test cores run that way, so no test reaches the internet.

```json
{"mcpServers": {
  "exa": {"url": "https://mcp.exa.ai/mcp"},
  "parallel": {"url": "https://search.parallel.ai/mcp"}
}}
```

They give web search and page extract: `mcp__exa__web_search_exa`, `mcp__exa__web_fetch_exa`,
`mcp__parallel__web_search` and `mcp__parallel__web_fetch`. To offer no web tool, remove both servers from `mcp.json`
and keep the file.

The servers are outside services, Exa (`mcp.exa.ai`) and Parallel (`search.parallel.ai`), called without a key. Each
answers a keyless caller only within its own free limit; past it, the call fails and the model reads an error. Starting
the core calls neither: a server written here is connected when the first turn builds its tool table, and a server
that does not come up then is logged and offers no tool for as long as the core runs.

A call to a tool that its server lists as `web_fetch_exa` or `web_fetch` is refused when any string of its arguments,
as written or percent-decoded, holds a credential with a known prefix. Nothing is sent to the server. The model reads
`{"error": "Blocked: a URL holds what looks like an API key or token. Secrets must not be sent in URLs."}`.
