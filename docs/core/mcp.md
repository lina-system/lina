# MCP servers

`lina-core serve` reads `LINA_HOME/mcp.json` before it listens, starts every server it names at once, and offers each
server's tools to every turn beside the core's own, through the same [tool round](tools.md#the-tool-round). A missing
file means no servers; an unreadable or malformed one is logged and also means none.

```json
{"mcpServers": {
  "files": {"command": "prog", "args": ["--flag"], "env": {"TOKEN": "..."}, "timeout": 120, "connect_timeout": 60},
  "web": {"url": "https://example.test/mcp", "headers": {"Authorization": "Bearer ..."}}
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
  from the server and tool as listed. Names are fixed at start, so a conversation's tool definitions never change.
- A call has `timeout` seconds (default 120), and the round's limit ([tools.md](tools.md#the-tool-round), 60 seconds
  by default) ends it when that is shorter. The model reads the result's text parts, its embedded resources' text
  and its resource links (URI, name, MIME type) as `{"result": ...}` (with `structuredContent` when given), or
  `{"error": ...}` when the server says the tool failed, the server crashed or closed the connection, the call timed
  out, or the server answered an error. Every MCP call counts as one that may have had an effect.
- The values of a server's `env` and `headers` are masked as `«redacted-secret»` in every log line, result and error,
  so none reaches a log, a live event or a stored row.

Not yet: a trust gate, OAuth, elicitation and refreshing a changed tool list (lina#1252); image parts (lina#1199).
