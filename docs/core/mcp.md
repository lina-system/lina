# MCP servers

> Architecture: [Optional extensions (connectors, plugins, and custom skills)](../../ARCHITECTURE.md#optional-extensions-connectors-plugins-and-custom-skills)

MCP servers are optional external tool extensions ([ARCHITECTURE.md](../../ARCHITECTURE.md#optional-extensions-connectors-plugins-and-custom-skills)). Today, `crates/lina-core/src/wire/servers.rs` loads server definitions from `LINA_HOME/mcp.json` (`mcpServers` object) and passes only the servers listed on the agent (`lina-core agent set --mcp-servers <name,name>`) in the engine `open` frame. Malformed or missing entries are logged and omitted without aborting the turn.

## Configuration fields (`LINA_HOME/mcp.json`)

- **Transport (exactly one required):**
  - Stdio: `command`, optional `args` (`string[]`), optional `env` (`map<string, string>`).
  - HTTP: `url`, optional `headers` (`map<string, string>`), optional `auth: "oauth"`.
- **OAuth tokens (`auth: "oauth"`):** reads `access_token` (and `refresh_token`) from `LINA_HOME/mcp-tokens/<safe-name>.json` and `client_secret` from `<safe-name>.client.json`, injecting `Authorization: Bearer <token>`. If no token file is present, the server is omitted.
- **Secret masking:** all `env` values, `headers` values, and loaded OAuth tokens (plus their JSON-escaped forms) are registered for masking in cards and logs.
- **`trust`:** `"full"` (default when omitted) or `"untrusted"` (case-insensitive, trimmed). Any other value logs a warning and fails safe to `"untrusted"`.
- **`timeout`:** optional positive number in seconds, converted with `ceil(timeout * 1000)` to `timeout_ms` and capped at `2,147,483,646` ms (`i32::MAX - 1`). Values `<= 0` are ignored.
- **Ignored legacy keys:** `connect_timeout`, `tool_costs`, `spend_limit`, and `cost_unit` log a warning and are not applied.
- **Built-in web search:** legacy seeded `exa` (`https://mcp.exa.ai/mcp`) and `parallel` (`https://search.parallel.ai/mcp`) entries are skipped because web search runs through `lina-engine`'s built-in `web_search`.
