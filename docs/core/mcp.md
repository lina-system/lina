# MCP servers

MCP servers belong to the engine. The core keeps which servers each agent may use, reads their settings from
`LINA_HOME/mcp.json`, sends them in the engine's `open` frame, and answers the engine's "may I" for their tools. The
engine connects them for one session and offers each tool as `mcp__<server>_<tool>` ([engine.md](engine.md)).

## Which agent may use which server

No agent may use a server until it is named for it. `lina-core agent set <agent> --mcp-servers files,mail` stores the
names ([agents.md](agents.md)). When a turn of a conversation starts on the engine, the core reads `mcp.json` and sends
the engine the agent's servers. A change of the file or of the names holds from the next turn. A goal's turn gets no
server, and neither does a subagent run the core starts. A subagent the engine starts within a turn has that turn's
servers, and its calls are asked about with the server's name, so the same trust answers them.

## The file

```json
{"mcpServers": {
  "files": {"command": "prog", "args": ["--flag"], "env": {"TOKEN": "..."}, "timeout": 120},
  "web": {"url": "https://example.test/mcp", "headers": {"Authorization": "Bearer ..."}},
  "mail": {"url": "https://mail.example.test/mcp", "auth": "oauth", "trust": "untrusted"}
}}
```

A server has a `command` (a program spoken to over stdio, with `args` and `env`) or a `url` (Streamable HTTP, with
`headers`). A name the file does not define, an entry with both or neither of `command` and `url`, and a malformed
entry are each logged and left out. A file that cannot be read means no server. The turn goes on in every case.
`connect_timeout`, `tool_costs`, `spend_limit` and `cost_unit` are not applied to a turn on the engine, and the core
logs one line for each of them that a server it sends has.

## Time limits

The limits are the engine's:

- Without `timeout`, each request of the handshake and of a listing has 30 seconds, and a tool call has 600 seconds.
  Progress the server reports starts the call's 600 seconds again, up to 3600 seconds in all.
- `timeout`, in seconds, replaces all of these for that server: it caps connecting, each listing and each tool call,
  and progress does not extend it. A value of 0 or less is not sent, and one too long for the engine's timers is cut to
  2147483 seconds.
- A call whose own arguments ask for a longer wait (a `timeout` or `wait` argument) is given that wait and 30 seconds
  more, under either rule.

## Trust

`trust` is `"full"` or `"untrusted"`. A server without it is trusted in full, and any other value is logged and means
untrusted. A trusted server's calls run. Every call of an untrusted server's tool is an approval card, also one the
server marks read-only: the call does not run, the model reads that a card asks the person, and an approval lets the
same call run once. The card shows the server, the tool and the arguments, cut to 1,200 characters. Before the cut,
the server's env and header values, its stored sign-in and the credentials of a URL are masked, by the redaction every
card passes through. A call of a server the turn was not given is refused. `trust` is read without regard to case or
surrounding spaces.

## OAuth

A `url` server with `"auth": "oauth"` is sent `Authorization: Bearer <access token>` with the token
`lina mcp login` stored in `LINA_HOME/mcp-tokens/<name>.json`. `<name>` is the server's name with every character that
is not a letter, a digit, `_` or `-` made `_`. The token is not refreshed. A server with no stored token is logged and
left out.

## Web search

Web search is the engine's own `web_search`, and the engine's `read` reads a page. `lina-core serve` writes no
`mcp.json`: a home has one only when the operator writes it. An earlier core wrote `exa` (`https://mcp.exa.ai/mcp`) and
`parallel` (`https://search.parallel.ai/mcp`) into a home that had none. An entry with one of these names and that
address is not sent to the engine, and the core logs one line. The file is not changed.

The core has no MCP client of its own ([#115](https://github.com/lina-system/lina/issues/115)): it neither starts nor
calls a server. Every server runs in the engine, for the turn that was given it.
