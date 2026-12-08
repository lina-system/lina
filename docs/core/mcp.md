# MCP servers

MCP servers belong to the engine. The core keeps which servers each agent may use, reads their settings from
`LINA_HOME/mcp.json`, sends them in the engine's `open` frame, and answers the engine's "may I" for their tools. The
engine connects them for one session and offers each tool as `mcp__<server>_<tool>` ([engine.md](engine.md)).

## Which agent may use which server

No agent may use a server until it is named for it. `lina-core agent set <agent> --mcp-servers files,mail` stores the
names ([agents.md](agents.md)). When a turn of a conversation starts on the engine, the core reads `mcp.json` and sends
the engine the agent's servers. A change of the file or of the names holds from the next turn. A goal's turn and a
subagent's run get no server.

## The file

```json
{"mcpServers": {
  "files": {"command": "prog", "args": ["--flag"], "env": {"TOKEN": "..."}, "timeout": 120},
  "web": {"url": "https://example.test/mcp", "headers": {"Authorization": "Bearer ..."}},
  "mail": {"url": "https://mail.example.test/mcp", "auth": "oauth", "trust": "untrusted"}
}}
```

A server has a `command` (a program spoken to over stdio, with `args` and `env`) or a `url` (Streamable HTTP, with
`headers`). `timeout` is the seconds a request to the server may take; without it, or at 0 or less, the engine allows 30. A name the file
does not define, an entry with both or neither of `command` and `url`, and a malformed entry are each logged and left
out. A file that cannot be read means no server. The turn goes on in every case.

## Trust

`trust` is `"full"` or `"untrusted"`. A server without it is trusted in full, and any other value is logged and means
untrusted. A trusted server's calls run. Every call of an untrusted server's tool is an approval card, also one the
server marks read-only: the call does not run, the model reads that a card asks the person, and an approval lets the
same call run once. The card shows the server, the tool and the arguments, cut to 1,200 characters. A call of a server
the turn was not given is refused.

## OAuth

A `url` server with `"auth": "oauth"` is sent `Authorization: Bearer <access token>` with the token
`lina mcp login` stored in `LINA_HOME/mcp-tokens/<name>.json`. `<name>` is the server's name with every character that
is not a letter, a digit, `_` or `-` made `_`. The token is not refreshed. A server with no stored token is logged and
left out.

## The seeded web entries

Earlier cores wrote an `mcp.json` with `exa` (`https://mcp.exa.ai/mcp`) and `parallel`
(`https://search.parallel.ai/mcp`) into a new home. Web search is now the engine's own `web_search`, so an entry with
one of these names and that address is not sent to the engine, and the core logs one line. The file is not changed.

## The core's own client

This section is about turns on the core's own loop, which run without `serve --engine`, and goes away with that loop.
`lina-core serve` still starts every server of `mcp.json` before it listens and offers all their tools to every agent,
whatever the agent is named for. A missing file is first written with the two web entries above, which are connected on
the first turn (`--web-seed off` writes none), and a fetch call of theirs whose arguments hold a credential is
refused. A tool is named `mcp__<server>__<tool>`. A call of an untrusted server asks unless the tool is marked
read-only. `tool_costs`, `spend_limit` and `cost_unit` ask before a conversation passes a spend limit,
`connect_timeout` (default 60) bounds a server's start, `timeout` defaults to 120, and a stored OAuth token is
refreshed when the server refuses it. A server's form (`elicitation/create`) becomes clarify questions, one for each
property, whose wait counts against the round's limit ([tools.md](tools.md#the-tool-round)) but not against the call's
`timeout`; a form nobody can answer is declined. The values of `env` and `headers` are masked in logs and results. A
server that changes its tool list is listed again for the next new conversation.
