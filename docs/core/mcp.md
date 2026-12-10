# MCP servers

Server definitions live in `LINA_HOME/mcp.json` (stdio `command` or HTTP `url`), assigned per agent via `lina-core agent set --mcp-servers`.

- **Trust**: `trust: full` (trusted local/internal tools) vs `trust: untrusted` (external data sources subject to content guards).
- **OAuth tokens**: per-server credentials cached in `LINA_HOME/mcp-tokens/*.json`.
- **Built-in web search**: native engine or gateway web search is used directly; legacy `exa` and `parallel` defaults are ignored.

## Time limits

Default tool call timeout `30s`, background/long step limit `600s`, maximum cap `3600s`.
