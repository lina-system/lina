# MCP servers

> Architecture: [Library](../ARCHITECTURE.md#library-larnax)

MCP servers are optional external tool extensions ([ARCHITECTURE.md](../ARCHITECTURE.md#library-larnax)). Today, `core/src/adapters/wire/servers.rs` loads server definitions from `LINA_HOME/mcp.json` (`mcpServers` object) and passes only the servers listed on the agent (`lina-core agent set --mcp-servers <name,name>`) in the engine `open` frame. The agent's conversation and its [goal sessions](goals.md#goal-sessions-and-the-driver-loop) get them. A goal session may only read through them, like its other tools. A worker's run gets none. Malformed or missing entries are logged and omitted without aborting the turn.

## Configuration fields (`LINA_HOME/mcp.json`)

- **Transport (exactly one required):**
  - Stdio: `command`, optional `args` (`string[]`), optional `env` (`map<string, string>`).
  - HTTP: `url`, optional `headers` (`map<string, string>`), optional `auth: "oauth"`.
- **OAuth**. Set `auth` to `"oauth"` and give each account a stable `account` label (default `default`). The [owner signs in](#remote-sign-in) once per agent, exact server name and account. The core supplies a local URL and a session bearer to the engine. Configured HTTP headers stay in the core for these servers.
- **Secret masking**. Put credentials in environment variables or HTTP headers. The core masks their values in tool output, model requests, session records, approval cards and engine diagnostics. [OAuth masks](secrets.md#mcp-oauth-grants) include encoded values and follow token rotation.
- **`timeout`:** optional positive number in seconds, converted with `ceil(timeout * 1000)` to `timeout_ms` and capped at `2,147,483,646` ms (`i32::MAX - 1`). Values `<= 0` are ignored.
- **`disabled: true` or `enabled: false`:** the server is switched off. No turn gets it, and no one can sign in to it.
- **Ignored legacy keys:** `trust`, `connect_timeout`, `tool_costs`, `spend_limit`, and `cost_unit` log a warning and are not applied.
- **Built-in web search:** legacy seeded `exa` (`https://mcp.exa.ai/mcp`) and `parallel` (`https://search.parallel.ai/mcp`) entries are skipped because web search runs through `lina-agent-runtime`'s built-in `web_search`.

## Discovery and calls

Remove `trust` from existing entries. No value changes access or how the core treats a response. The core quotes every line of connector text as untrusted `<external-data>`, including errors and search results that contain a connector name, description or schema. Searches that return only host tools stay unquoted.

A lookup grants no permission. The engine asks the core about every call. The core reads the agent's list again for each one: a server taken off the list is refused at the next call, also in a turn that is already running, and so is every call while the list cannot be read. A call that the core has already allowed is not stopped, even if it has not reached the server yet. An approval that the core holds back while it makes a summary is checked again before it is sent, and refused when the turn is ended in that time. Only tools explicitly marked `readOnlyHint: true` can run without an approval card. A missing or false hint requires approval for that call.

The engine repeats a failed call only in these cases, which can combine:

- **Not sent.** The engine could not connect, or the probe, session or tool list it needed first was refused with HTTP 404, 502 or 503 or for a lost session.
- **Lost session.** Over Streamable HTTP, the server answered 404 to a request with a session id. Over HTTP+SSE, it answered 404 and named the lost session.
- **Marked `readOnlyHint: true` or `idempotentHint: true`.** The server answered 404, 502 or 503, or any error that names a lost session. The hints are the server's own claim.
- **Refused.** The server reported a header mismatch (JSON-RPC `-32020`), answered 401 or 403 and the engine renewed the credentials, or asked for authorization and the engine obtained it. The engine trusts that such a server did not run the call.

Once a server has redirected a call, no later answer counts as "lost session" or "refused": the first server may have run it. Renewed credentials then serve the next call.

A 2026-07-28 server may answer a call with a request for input. The engine then sends the call again with the answers, as that protocol requires, also after a redirect.

The engine never repeats a call after a reset, a closed connection or a timeout, not even a read-only one. If the call may have run after a lost connection, a redirect without a usable answer or with an error after it, HTTP 404, 408 or 5xx, or an error that names a lost session, the error tells the agent to check its effect before trying again. Later calls use a restored connection.

At each session open, the engine skips tool names containing a known credential. It also skips tools whose input schema exceeds 64 KiB of serialized UTF-8 JSON or 32 nested objects and arrays. `$ref`, `$dynamicRef`, `$recursiveRef` and `$schema` values must be local fragments starting with `#`. The engine never fetches them. Skipped tools are unavailable to the session and its subagents, including direct calls. Other tools on the same server remain available.

## Connect in chat

On an owner device, send the exact public HTTPS server URL as a separate word in a text message. For example, ask “Connect https://example.com/mcp as calendar for work.” The core reads public OAuth metadata without credentials. The server must name one issuer and support dynamic client registration.

Check the server, agent and account label on the card. LINA sends no explicit scope list at sign-in. The provider's default scopes are unknown. The supported scopes on the card describe what the server offers. Check what the provider asks you to grant before you sign in. The card names no tools, because the server lists them only after the sign-in. Treat server claims, including any declared tool costs, as untrusted. Missing costs are unknown. Approval saves a registration in `permissions.mcp_registrations` and adds its name to that agent's list in the same transaction. If the core stops after the approval and before that transaction, the next start saves the registration or reports that it was not saved. A later approval or removal of the same connection takes the place of one that is still open. If you remove the connection before it is saved, it is not saved, and the chat gets no message about the approval. Chat leaves `mcp.json` unchanged. A manual entry with the same name cannot replace a chat registration. Complete [remote sign-in](#remote-sign-in) for the account. You can then look up tools in the same conversation. Each call still follows the [approval rules](#discovery-and-calls).

To remove that connection and revoke local access, send “Remove calendar at https://example.com/mcp for work” on an owner device in the agent's chat. For the default account, “Remove calendar” also works. Use the exact registered name. Chat removal only applies to a connection created in chat and used by one agent. Removal revokes the registration and removes its name from the list together. A new registration with the same name needs a new sign-in. To take any server from one agent, or to end one account for every agent, see [End access](#end-access). The core clears any leftover credentials for revoked registrations before it serves requests after a restart.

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
      "token_endpoint": "https://login.example.org/token",
      "revocation_endpoint": "https://login.example.org/revoke"
    }
  }
}
```

The authorization endpoint must use HTTPS. To discover endpoints, set `oauth.metadata_url` to the authorization server metadata URL. Without a client ID the core registers a public client at `registration_endpoint`. `revocation_endpoint` is optional: with it you can later [revoke the access at the provider](#end-access). A connection made in chat takes it from the server's metadata. An address the core may not ask counts as missing, and the sign-in works all the same. A sign-in made before the address was known has none until you sign in again. A connection made in chat before then must be made again. Public servers require HTTPS for metadata, registration and token exchange. The core checks every resolved address and connects only to the checked addresses. It follows no redirects.

A 401 from the server triggers one refresh and one retry. Requests for the same grant generation share the refresh. A refresh finishes and is saved even when the caller that started it goes away. If the provider cannot be reached, answers with a server error or sends a reply that decides nothing, the sign-in stays: a token that has not expired is still used, otherwise the engine gets a JSON-RPC error and the next request tries again. The same holds if the core cannot read the stored grant or if the trial write described below fails. If the server is switched off, or the core cannot read its entry or its registration, the sign-in stays too, but a request that arrives meanwhile gets a 403, and so does the rest of that session. A 400, a 401 or an OAuth error code such as `invalid_grant` is a refusal, and `invalid_grant` is one with every status. If the provider refuses the refresh or sends a token that has already expired, the core may not ask the address of the token endpoint, it fails to store tokens it has received, or authorization still fails, the engine gets a JSON-RPC error that asks for a new sign-in. Sign in again for that account. Set `disabled` to true or remove the entry to stop requests. If the saved access of a connection made in chat cannot be read, the core starts without that connection and names it in its log. To remove stored access, use the [grant revocation API](../../contracts/openapi/permissions.yaml).

Sign-in and refresh of one account run one at a time. Each reads the stored grant again when its turn comes. A sign-in replaces a grant that was refreshed since the sign-in started. It fails if the account was signed out or signed in again since then, also when it is the account's first sign-in. Before each refresh the core writes and removes a trial file next to the grant. If that fails, or the stored grant cannot be read, the core sends nothing to the provider, and the request goes on as when the token endpoint cannot be reached. Repair or remove a grant file that stays unreadable. Sign-out never waits for a sign-in or a refresh. It can wait for a check that is being saved, for another ending of the same account and for the database. It reads the server's entry only after the tokens are cleared, and it finishes even if its request ends. Tokens that arrive after it are never used. If a sign-out cannot be stored, the API answers with an error and the grant stops only until the core restarts. Sign out again. [End access](#end-access) names the ways to end a sign-in.

## Remote sign-in

1. [Configure the server](#configure-a-connection) on the core. For an entry with its own `client_id`, register `http://127.0.0.1:43123/callback` with the provider.
2. On an [owner device](README.md#owner-client-gate), open Settings and select External service sign-in. Select the agent and enter the exact server name and account label.
3. Open the sign-in link in the browser and approve access. If the core offers its [callback page](#callback-page), return to the app when the browser says you are signed in. If the browser cannot open the callback, copy the full address from the address bar into the callback field. Complete sign-in on the same device. The web app checks the address, clears the field and sends only its query.
4. If the provider refuses the callback page when the sign-in starts, sign in again: the web app then uses the loopback address. If the provider requires a different registered address, choose the alternate login action. This cancels the previous flow and starts a new one with the next address. After the callback page comes `http://127.0.0.1:43123/callback`, then `http://localhost:43123/callback`, then `lina://oauth/callback`. A deep link requires a registered client on that device. The macOS and iOS entry points in this release do not register a handler. Use a loopback address and paste the callback in the web app.

### Callback page

Start the core with `--public-url <https origin>` to finish a sign-in without a paste. Use the origin where your owner devices open the core, such as `https://core.example.org`. The core then lists `<origin>/oauth/callback` first in `redirect_candidates`. The loopback, `localhost` and deep-link addresses follow in that order. The core serves `GET /oauth/callback` with or without the flag, and the page applies the same checks to a flow of any mode. Without the flag, the core never offers that address to a provider.

A start request without `redirect_mode` uses the callback page when the core registers the client itself. An entry with its own `client_id` keeps `http://127.0.0.1:43123/callback`. To use the page there, register its address with the provider and send `redirect_mode: server`. The web app sends no `redirect_mode` on its first attempt, so it uses the page whenever the core picks it.

Open the sign-in link on the device that started the flow. The page refuses any other device, an unknown state, and an expired, cancelled or used flow. It passes only the query to the flow and then redirects to `/oauth/done`. Closing or reloading the page does not stop an exchange that has started. A reloaded page answers `409`, and the flow still ends as completed or failed.

### Sign-in link in chat

With `--public-url` set, the core hands the agent a link after you approve a [connection request](#connect-in-chat), and the agent gives it to you in its reply. If the reply has no link, ask the agent for it. A connection approved without the flag gets no link, so sign in from Settings. The address is `<origin>/oauth/sign-in/<registration>`. Open it on any owner device, such as a phone. The core starts a sign-in for that device and sends its browser to the provider, which returns to the [callback page](#callback-page). The link holds no credential. It refuses other devices, a removed connection and a server that is no longer on the agent's list. If you refuse the sign-in or it expires, open the link again.

A connection made in chat belongs to one agent. To use one account from several agents, [configure the server](#configure-a-connection) in `mcp.json`. Each agent then signs in separately.

### What each connection can do

`GET /mcp/connections` lists every agent with each MCP server on its list. It keeps apart three facts that a sign-in alone does not prove (lina#856):

- whether the agent is signed in, and to which account label;
- which tools the server listed the last time a session opened;
- whether a read the agent was allowed to make worked, and when one last did.

`permissions.mcp_checks` keeps the last check of each kind. A check made before the current sign-in, or before the server's entry in `mcp.json` changed, is `null`. The table keeps a hash of the entry, not the entry. No result of a read is kept. The account is the owner's own label, since a provider does not say which account was used. The built-in web search entries that no turn connects to are left out. If `mcp.json` or a saved sign-in cannot be read, the answer is an error, not a list without them.

After a provider refuses a refresh, `sign_in` is `needed`. It is also `needed` after a 401 or an expiry of a sign-in that cannot be refreshed, after a refresh at a token address the core may not ask, after one that brought an expired token or tokens the core could not store, and after a sign-out that could not be stored. None of this is saved. After a core restart, the row says `signed_in` and shows that sign-in's last checks again. A provider that refused before refuses the next refresh again. A sign-out that could not be stored must be repeated.

### End access

There are separate acts, so that ending one thing never hides that another is still open (lina#856). All of them need an owner device. An agent can start none of them.

| Act | It ends | It leaves |
|---|---|---|
| Remove one agent: `POST /mcp/connections/remove` | this agent's sign-ins to the server and its place on the agent's list; for a connection made in chat also its registration, or its approval if it was not saved yet | other agents, `mcp.json` |
| Disconnect an account: `POST /mcp/connections/disconnect` | the sign-in of every agent to one account of the server, also one that has not finished | the agents' lists, the other accounts, `mcp.json`; a new sign-in connects again |
| Revoke at the provider: `POST /mcp/ended/{id}/revoke`, after one of the first two | the old access at the provider, if it offers a revocation | the consent, if the provider keeps it apart; everything the first two acts leave |
| End the consent on the provider's own page | what the provider still allows | what LINA stores |
| Ask the agent to forget what it received, in chat | the items you name | everything else |

`GET /mcp/connections/impact?route=<server>` shows first what would stop: the agents, their tools, the goal steps that wait for the connection, and other sign-ins made as the same client of the same provider. It changes nothing. LINA does not know which routines use a connection.

The first two acts take effect at once. The next request through the connection is refused, and an answer that is still on its way is dropped. Some things do not stop at once:

- A request that was already sent can still take effect at the server.
- A removed server without an OAuth sign-in is refused at the next call, also in a running turn. A call that the core already allowed is not stopped.
- Text the agent already received stays in the conversation, and nothing it saved is deleted.

After either act, and after a sign-out, the core tries the old access token once at the server, at the address the account had signed in to. For this and for a revocation it holds the old access in memory, where no agent can use it, while `remaining` still names one of the two and for ten minutes at most. A restart loses it. The check asks the server what it is (`server/discover`, and once `initialize` for a server of an older revision). It calls no tool and reads no data of the account. `initialize` can open a session at the server, which the core neither uses nor closes. `check` in the answer says what came of it:

- `refused`: the server no longer takes the token. `expired` says whether it had expired by then anyway, and is `null` when the provider gave no lifetime.
- `accepted`: the server still takes the token, or answers without looking at it.
- `unchecked`: nothing was found out, for the reason in `why`. `POST /mcp/ended/{id}/check` tries again while the core holds the old access. `entry_changed` means that the server refused the token, but the core could not use the headers of the server's entry, for example because the entry changed.

The check speaks for the access token only. Trying the refresh token would make new tokens. If the server is removed in chat or is switched off while a refresh is under way, the core drops the new tokens and the check tries the old one. A provider that ends the old token when it refreshes then makes the check say `refused`, although the dropped token can still work. The consent at the provider can still stand after `refused`, so `remaining` goes on naming the provider's page. A new sign-in to the account waits for a check or a revocation that is running, which can take a minute or more if the server or the provider does not answer.

The core never asks the provider to revoke anything by itself. `POST /mcp/ended/{id}/revoke` does it for every sign-in of the ending, and then the core tries the old access once more. The request names the refresh token, or the access token if there is no other, and goes out as the client that got it. `revoke` in the answer says what came of it:

- `taken`: the provider accepted the request. It also says so for a token it does not know, and an access token can work for a while longer. Only a check that then says `refused` for a token that had not expired proves that the access is over, and only then is `remaining` empty.
- `refused`: the provider did not accept it, and the same request cannot help. End the consent on the provider's own page.
- `failed`: the provider could not be asked or did not decide. Repeat the act while the core holds the old access.

A provider can end other access of the same client together with this one. The impact names those sign-ins in `shares_client_with`. If one of the ended accounts, or another account of the same client, was signed in again since, the core answers `signed_in_again` and sends nothing for the whole ending. A connection that was removed and made again in chat is a new one, so its sign-in counts only if it is of the same client. A sign-in of another account with the same client that finishes while the account is being ended or the request is under way is not seen, and it can need a new sign-in. The address must use HTTPS, except when the MCP server itself is on a private address.

If you end a sign-in while the provider is still answering it, the core uses none of the new tokens. It holds them with the old access, so the revocation covers them too if the provider offered an address for it in that sign-in. If not, the failed sign-in says that the provider can still keep your consent. If another account is signed in as the same client when they come, the core answers `signed_in_again` for that ending as well. If the core cannot read the stored sign-ins then, it sends nothing for that ending, and answers `signed_in_again` once it can read them. The check never tries the access token of such a late sign-in, so that token can work for a while longer even when `remaining` is empty. If it holds no old access of the account, it drops them, and the failed sign-in says the same about your consent.

You can repeat both acts. A repeated disconnection also ends a sign-in that was begun since. The answer includes sign-ins that an earlier act ended, each with its own `at`. If the core cannot clear the file of a sign-in, it answers `grant_not_cleared` and names the agents. Their access is closed, but the old tokens may still be on disk and could work after a restart, so try again. The files of the other agents are cleared all the same.

`ended` in `GET /mcp/connections` names each ended sign-in, until that agent is signed in to that account again or 30 days have passed. `remaining` says what is left to do. `only_provider` lists what only the provider can show or end, because LINA did not look at it: the consent, access of other agents, cores and apps, sessions that were opened before, and data that was already copied or sent.

### Goal steps that wait for a connection

A goal step can wait until a connection works (lina#856). The agent names the server, and optionally its account label, in `waits_for_connection` of a task in `plan`. The plan refuses a server that is not on the agent's list, one that is not usable and a wrong account label. If the agent's last read through the connection since its current sign-in worked, the step does not wait for it. A plan judges this by the connection as it found it: if the account is signed out or the connection changes while the plan is being saved, a read that ends in that moment can still count.

The core opens one to-do for each goal and connection and keeps the step from starting while it is open. To end the wait:

1. Sign in if `GET /mcp/connections` says `needed`.
2. Ask the agent to read something through the connection, in its conversation or in the goal. Nothing starts this read by itself.

A read that works ends the to-do and starts the step. Nothing else does:

- A sign-in, a list of tools and a read that fails leave the step waiting. The next read that works starts it without another sign-in.
- The read must come from the agent that has the goal. Each agent signs in for itself, so another agent's read does not count, even with the same account. Neither does a read through another account on the same server, or a read by a subagent the agent started.
- An answer is refused with `409 waits_for_read`, and the agent's `todo_close` is refused too.
- A read that ends after the goal stopped, after a newer sign-in, or after the server was removed or its entry changed starts nothing. The step goes on waiting for a new read. After a stop or a removal the core still saves a read that worked, so a step planned later for the same connection can start before this one.

The core checks these facts in the transaction that ends the to-do, so a step starts once. The read gives no right to send: a tool that is not marked read-only still needs approval in a conversation and is refused in a goal session. If every step that waits for the connection is dropped, or the goal ends without the step because its condition skipped it, the core ends the to-do and starts nothing. If you undo the end of the goal, the to-do is open again.

A read counts only for the same server name and account label. If the connection is gone, or its name or label changed, no read can end the wait: ask the agent to drop the step. The same holds after the goal changes hands, if its new agent has no connection with that name and label. While a goal is stopped, its to-do stays on your list. To clear it, resume the goal and have the step dropped. Dropping a part that was handed to an agent stops that agent's goal, so a wait in it stays on your list in the same way.

The task shows the connection in `task.waits_for_connection` and the to-do in `todo.connection` ([goals API](../../contracts/openapi/goals.yaml)).

### Flow API

The [owner API](../../contracts/openapi/permissions.yaml) starts a flow at `POST /oauth/flows`. Read its status with `GET /oauth/flows/{flow_id}`. Post to its `/complete` or `/cancel` path within ten minutes. Completion consumes the flow before exchange. A failed exchange requires a fresh sign-in. `error_code` in the status says why a sign-in failed: `declined`, `connection_changed`, `account_changed`, `exchange_failed` or `not_saved`. An expired one has the status `expired` and no code. A goal step that waits for the connection goes on waiting in each case. The core selects the destination and keeps the PKCE verifier. Restarting the core ends pending flows.

The web app checks the active flow when its window regains focus. A completed flow shows the signed-in state. Cancelling in the app or pasting a matching provider denial ends the flow and restores the login controls. This flow applies to MCP servers. For a [runner sign-in](nodes.md#runner-sign-in), the node reports the result of the tool's own login command.
