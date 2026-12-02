# MCP servers

`lina-core serve` reads `LINA_HOME/mcp.json` before it listens, starts every server it names at once, and offers each
server's tools to every turn beside the core's own, through the same [tool round](tools.md#the-tool-round). A missing
file is first written with the [default web servers](#default-web-servers), which are connected on the first turn, not
at start; an unreadable or malformed file is logged and means no servers.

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

Not yet: a trust gate, OAuth, elicitation and refreshing a changed tool list (lina#1252); image parts (lina#1199).
