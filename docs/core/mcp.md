# MCP servers

> Architecture: [Optional extensions (connectors, plugins, and custom skills)](../ARCHITECTURE.md#optional-extensions-connectors-plugins-and-custom-skills)

MCP servers are optional external tool extensions ([ARCHITECTURE.md](../ARCHITECTURE.md#optional-extensions-connectors-plugins-and-custom-skills)). Today, `crates/lina-core/src/wire/servers.rs` loads server definitions from `LINA_HOME/mcp.json` (`mcpServers` object) and passes only the servers listed on the agent (`lina-core agent set --mcp-servers <name,name>`) in the engine `open` frame. Malformed or missing entries are logged and omitted without aborting the turn.

## Configuration fields (`LINA_HOME/mcp.json`)

- **Transport (exactly one required):**
  - Stdio: `command`, optional `args` (`string[]`), optional `env` (`map<string, string>`).
  - HTTP: `url`, optional `headers` (`map<string, string>`), optional `auth: "oauth"`.
- **OAuth**. Set `auth` to `"oauth"` and give each account a stable `account` label (default `default`). The [owner signs in](#remote-sign-in) once per agent, exact server name and account. The core supplies a local URL and a session bearer to the engine. Configured HTTP headers stay in the core for these servers.
- **Secret masking**. Put credentials in environment variables or HTTP headers. The core masks their values in tool output, model requests, session records, approval cards and engine diagnostics. [OAuth masks](secrets.md#mcp-oauth-grants) include encoded values and follow token rotation.
- **`timeout`:** optional positive number in seconds, converted with `ceil(timeout * 1000)` to `timeout_ms` and capped at `2,147,483,646` ms (`i32::MAX - 1`). Values `<= 0` are ignored.
- **Ignored legacy keys:** `trust`, `connect_timeout`, `tool_costs`, `spend_limit`, and `cost_unit` log a warning and are not applied.
- **Built-in web search:** legacy seeded `exa` (`https://mcp.exa.ai/mcp`) and `parallel` (`https://search.parallel.ai/mcp`) entries are skipped because web search runs through `lina-engine`'s built-in `web_search`.

## Discovery and calls

Remove `trust` from existing entries. No value changes access or how the core treats a response. The core quotes every line of connector text as untrusted `<external-data>`, including errors and search results that contain a connector name, description or schema. Searches that return only host tools stay unquoted.

A lookup grants no permission. The engine asks the core about every call. Only tools explicitly marked `readOnlyHint: true` can run without an approval card. A missing or false hint requires approval for that call.

At each session open, the engine skips tool names containing a known credential. It also skips tools whose input schema exceeds 64 KiB of serialized UTF-8 JSON or 32 nested objects and arrays. `$ref`, `$dynamicRef`, `$recursiveRef` and `$schema` values must be local fragments starting with `#`. The engine never fetches them. Skipped tools are unavailable to the session and its subagents, including direct calls. Other tools on the same server remain available.

## Configure a connection

Add an entry under `mcpServers` and allow its name on the agent. Two entries can point at the same URL. Use distinct names to make both accounts available at once.

```json
{
  "mail": {
    "url": "https://mail.example.org/mcp",
    "auth": "oauth",
    "account": "work",
    "oauth": {
      "client_id": "example-client",
      "authorization_endpoint": "https://login.example.org/authorize",
      "token_endpoint": "https://login.example.org/token"
    }
  }
}
```

The authorization endpoint must use HTTPS. To discover endpoints, set `oauth.metadata_url` to the authorization server metadata URL. Without a client ID the core registers a public client at `registration_endpoint`. Public servers require HTTPS for metadata, registration and token exchange. The core checks every resolved address and connects only to the checked addresses. It follows no redirects.

A 401 from the server triggers one refresh and one retry. Requests for the same grant generation share the refresh. If authorization still fails, the engine gets a JSON-RPC error. Sign in again for that account. Set `disabled` to true or remove the entry to stop requests. To remove stored access, use the [grant revocation API](../api/permissions.yaml).

## Remote sign-in

1. [Configure the server](#configure-a-connection) on the core. Register `http://127.0.0.1:43123/callback` with the provider.
2. On an [owner device](README.md#owner-client-gate), open Settings and select External service sign-in. Select the agent and enter the exact server name and account label.
3. Open the sign-in link in the browser and approve access. If the browser cannot open the callback, copy the full address from the address bar into the callback field. Complete sign-in on the same device. The web app checks the address, clears the field and sends only its query.
4. If the provider requires a different registered address, choose the alternate login action. This cancels the previous flow and starts a new one with `http://localhost:43123/callback`, then `lina://oauth/callback`. A deep link requires a registered client on that device. The macOS and iOS entry points in this release do not register a handler. Use a loopback address and paste the callback in the web app.

The [owner API](../api/permissions.yaml) starts a flow at `POST /oauth/flows`. Read its status with `GET /oauth/flows/{flow_id}`. Post to its `/complete` or `/cancel` path within ten minutes. Completion consumes the flow before exchange. A failed exchange requires a fresh sign-in. The core selects the destination and keeps the PKCE verifier. Restarting the core ends pending flows.

The web app checks the active flow when its window regains focus. A completed flow shows the signed-in state. Cancelling in the app or pasting a matching provider denial ends the flow and restores the login controls. This flow applies to MCP servers. For a [runner sign-in](nodes.md#runner-sign-in), the node reports the result of the tool's own login command.
