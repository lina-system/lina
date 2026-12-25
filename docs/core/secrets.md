# Secrets and redaction

> Architecture: [Authority and recovery](../ARCHITECTURE.md#authority-and-recovery)

Secrets are managed solely by the `permissions` domain (`core/src/permissions/{secrets,redact}.rs`, [ARCHITECTURE.md](../ARCHITECTURE.md#authority-and-recovery)). Startup requires `--secrets <vault>` and `LINA_SECRETS_TOKEN` (under `test-tools`, `LINA_CORE_STAND_IN` selects `StandIn`). When unconfigured, secrets operations refuse cleanly.

## Trust boundary

LINA's vault is for agents. A person's own passwords stay in their password manager, which is the source of truth (owner decision, 2026-12-19). LINA does not build browser or phone autofill, a passkey provider, shared vaults or admin recovery.

Today the vault is one 1Password vault, read and written through `op`. The `secrets` tool can change, archive or delete any item in it that the service account may write, including items LINA did not create. Not built yet: a connector that writes only to a vault of LINA's own and never deletes (#2138), and a store for agent items that needs no outside manager (#2140).

### Where a value can exist in plaintext

The table covers vault values and MCP OAuth tokens as the code handles them today. It leaves out credentials the operator sets in the core's environment or in `mcp.json`. The last column names the open issue that narrows a row.

| Holder | Plaintext today | Lifetime | Not built yet |
| --- | --- | --- | --- |
| Source manager (1Password) | Yes, it is the source. 1Password encrypts items at rest and decrypts them on the client. | While the item exists | - |
| Connector process (`op`) | A read decrypts the whole item, not only the named field. A write receives the item on stdin. | One command, stopped after 30 seconds. `op` also keeps its default cache between commands, which [1Password says](https://www.1password.dev/cli/reference) its daemon holds encrypted in memory and cannot decrypt. | Reads of named fields only (#2138) |
| Core process | The items it read and the MCP OAuth grants it has used, in memory. The answer to a node's poll carries a claimed run's values in base64, which is not encryption, so only the connection between node and core protects them. Use HTTPS or an encrypted private network. | Vault values: while it handles one request or tool call, or for one pass of a [channel reader](channels.md#settings-and-vault-sign-in). OAuth grants: until they are revoked or the core stops. Memory is released, not wiped. | Values sealed to one run's sign-in filler (#2141). No issue covers sealing a worker run's values yet. |
| Core database and its backups | Titles, field labels and item IDs, not values. A share link in a stored tool result is an exception (see below). A value a person types in a conversation is a message, and only [pattern masking](#redaction-permissionsredactrs) keeps it out. | As long as the message is kept. A backup keeps its copy until it is pruned ([storage backup](storage.md#lina-core-storage-backup)). | - |
| Conversation scratch file | A value that the `file` source of the `secrets` tool reads from `$TMPDIR`. | Until the vault write succeeds. A failed write leaves the file until the daily sweep removes the folder, 30 days after its last write. | - |
| MCP OAuth grant files | Access token, refresh token and client secret, unencrypted in a file of mode `0600` ([MCP OAuth grants](#mcp-oauth-grants)). | Until the grant is revoked. A refresh replaces the access token, and the refresh token when the provider sends a new one. | Encryption at rest (#2147) |
| Worker run on a node | Environment variables of the run's commands or tool, readable by every process they start, and the memory of the node and of the agent engine that starts the commands. | The run. In a container slot, an external tool's variables are also part of the container's configuration until the container is removed. | Use limited to the approved operation (#1641), placeholders in commands (#633) |
| Sign-in filler (browser host) | The login identifier, the password and the TOTP secret, because the host fills the form and computes the code itself. The core does not serve vault items to the host yet (#169); only the test suites do. | From `sign_in` until the run is released, because masking needs the values. Not one step. | Delivery for one step (#2141), the current code instead of the TOTP secret (#2143) |
| Model requests, logs, run activity and records | None by design: LINA gives them names and masks the values it holds. This is not a guarantee, see below. | - | #633, #2143 |

A value can still reach a model or a record in these ways:

- The person types it in a conversation and pattern masking does not recognize it. The `text` source of the `secrets` tool works this way: the model writes the value into the call.
- A command transforms it before printing or writing it ([current limits](#worker-runs-and-current-limits)).
- `share` answers the model with the share link. The link's fragment [holds the key](https://agilebits.github.io/security-design/share.html) to the shared copy, and 1Password opens it only for the approved addresses.
- `sign_in` names the login identifier from the vault item in its result, and the host does not mask it (#169).

### Limits inherited from the source manager

LINA cannot fix the cryptography of the manager it reads from. For 1Password, as of December 2026, its [security design white paper](https://agilebits.github.io/security-design/) (release 0.5.3, 2026-10-28) says:

- **Vault keys are wrapped with RSA.** Each member's copy of a vault key is encrypted with that member's public key, using [RSA-OAEP with 2048-bit moduli](https://agilebits.github.io/security-design/secureItems.html). RSA is not post-quantum. The items themselves use AES-256-GCM.
- **Public keys are not authenticated.** Users have ["no robust method"](https://agilebits.github.io/security-design/mitm.html) to verify that a public key belongs to the intended recipient. A malicious or compromised 1Password server could substitute its own key when a vault is shared or recovered, and so obtain the vault key.

"Post-quantum" in LINA's documentation covers only paths LINA owns (#2144). It never covers how an outside manager stores, shares or syncs an item.

## Vault invariants and `op` backend

1. **Name-only references.** Models, briefs, tasks, cards, DB rows, and events hold only item titles and field labels, apart from the [listed exceptions](#where-a-value-can-exist-in-plaintext). The `Secret` wrapper cannot be formatted, logged, or serialized.
2. **Cleared child environment.** `Op` runs `op` (`>= 2.23.0`, 30s timeout) with only `PATH`, `HOME`, and `OP_SERVICE_ACCOUNT_TOKEN`, passing JSON payloads over stdin. The core caches no value; `op` keeps its own [default cache](#where-a-value-can-exist-in-plaintext). Mutations (`add`, `change`, `archive`, `delete`) serialize behind an in-process write lock, never retry on timeout, and omit `stderr` on writes. `lina-agent-runtime` children launch with `env_clear()` ([engine.md](engine.md#process-isolation-and-lina-entry)), so `LINA_SECRETS_TOKEN` and `OP_*` never enter engine shells.
3. **Unique item titles.** Every operation (`list`, `use`, `add`, `change`, `archive`, `delete`, `share`) requires a unique title match in the single configured vault; duplicates refuse without mutating.
4. **Minimum length.** `use` refuses values shorter than 8 characters because short literals cannot be masked reliably.
5. **Audit trail.** Every vault operation logs titles/labels (never values or hashes) to `permissions.secret_uses`; `permissions.connections` records the last real vault check per item.

Tool actions (`secrets`): `list`, `add`, `change`, `archive` (no card; records a decision and notice in goal sessions), `delete` (`secret_delete` approval card), and `share` (`secret_share` approval card, `--view-once`). Field sources are `generate` (32 alnum), `file` (from conversation `$TMPDIR`, deleted after write), or `text`.

Verify live vault access before deployment without touching the database:

```sh
lina-core secrets check --secrets <vault>
```

## Redaction (`permissions/redact.rs`)

Before model requests, tool outputs, logs, or persisted records leave `lina-core`, `redact` masks sensitive values as `«redacted-secret»` or `«redacted:<prefix>…»`:
- `file_content`: masks known token prefixes (`sk-`, `ghp_`), URL credentials, `Authorization` and API-key headers (`x-api-key`, `x-goog-api-key`, `api-key`, `apikey`, `x-api-token`, `x-auth-token`, `x-access-token`), Telegram bot tokens, `eyJ` JWTs, private key blocks, shell rc assignments (`API_KEY=…`), and secret-named JSON/quoted/form/colon fields while sparing benign names (`token_count`, `password_policy`, `keyboard`, `tokenizer`), prose, paths, and `$` refs. A name that always means a secret (`password`, `passcode`, `pw`, `pin`, `token`, `api_key`, and Korean `비밀번호`, `비번`, `암호`, `핀 번호`, `API 키`) masks any value. A name that also heads plain text (`key`, `secret`, `pass`, `auth`, Korean `키`, `토큰`) masks the value only when it looks like a secret: eight or more characters mixing letters and digits, or sixteen or more with random case. `url_credentials` applies the same test to the values of `key`, `code`, `session` and `auth`. A label of a short-lived sign-in code (`OTP`, `verification code`, `one-time code`, `2FA code`, `security code`, `pin code`, `verificationCode`, and Korean `인증번호`, `인증 코드`, `보안코드`, `일회용 번호`) masks a value of four or more characters that holds a digit, so `OTP is enabled` and `인증번호 6자리` stay. A booking's `confirmation code`, a card payment's `승인번호`, an `error code` and a `promo code` are work text and stay.
- `exact` / `Exact`: replaces exact bytes of held core secrets.
- `Held`: the lines of a file's private key blocks. An engine result names the files it came from, and the core reads each (up to 1 MiB) before masking it, so a line of a key block shows as `[REDACTED PRIVATE KEY]` in a range or a search that has neither marker line. A shell rc file sets secrets in more forms than masking can tell (`readonly`, `declare -x`), so the engine's read and search of one stay refused.

## MCP OAuth grants

Permissions binds each exact agent, route and account to a unique grant ID under `LINA_HOME/mcp-tokens/grants/`. Sign in again after upgrading from name-based files. Those files do not establish the agent and account. Remove them after confirming the new connection.

The core stores the access token, refresh token and generation in one private file. It writes a new sibling with mode `0600`, syncs the file, renames it and syncs the directory. A failed write before rename leaves the old pair intact and stops the route. Before a refresh the core writes and removes a trial file of the same size. If that fails, it asks the provider for nothing, and the grant and its route stay. Revocation clears the pair and advances the generation. A refresh that finishes later cannot publish its result.

After a sign-in ends, the core holds a copy of its old access in memory to [check whether it still works and to revoke it at the provider](mcp.md#end-access) when you ask for that, for ten minutes at most. The copy includes the client secret and the tokens of a sign-in that was still running. No route reads the copy, and it is never written to disk. The grant's file keeps when the sign-in ended, what the check found and how the provider answered the revocation, without a token, header, address or answer of the server. A turn that is still running goes on masking the old values until it ends.

The engine receives a session bearer scoped to one grant. The core masks raw, JSON-escaped and URL-encoded values during exchange. Provider error bodies stay out of logs. The [callback page](mcp.md#callback-page) receives the authorization code in its address. The core never logs that address, answers with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`, and redirects a finished sign-in to a page without a query. Session masks cover both generations during rotation and are released with the turn. See [owner sign-in](mcp.md#remote-sign-in).

## Browser sign-in containment

The browser host ([browser.md](browser.md#vault-sign-in-and-containment)) types vault values into pages for `sign_in`: the password and, for an item with a TOTP secret, a 6-digit RFC 6238 code that the host computes itself. The model never reads the password, a code, or the TOTP secret, and the contract holds even on a site that reflects what was typed. The sign-in result still names the login identifier: #169 removes it and checks the signed-in account before a real account is connected.

1. **Protected before the read.** `sign_in` puts its tab in capture protection before the vault item is read. A protected tab gives no snapshot, screenshot, text read, text wait, title, URL, or dialog text. Each value is registered before it is typed, in its plain, JSON-escaped and URL-encoded forms, and every later result, value and error of the run is masked with `[secret]`.
2. **Scan before release.** After the form is gone, the host empties form fields that still hold a value and scans the page through the DevTools protocol: the title, every frame's URL, text node and attribute, and field values, across open and closed shadow roots and frames of every origin. The tab is released only when the scan finds nothing, and every later capture of it scans again, so a page that prints a value later is protected from then on. A page that keeps showing a value stays protected, and the model is told to go elsewhere or to hand the tab to the person (`hand_off`); a page that cannot be read counts as showing one.
3. **No secret in a URL.** From the first sign-in on, every navigation of the run's profiles, each hop of a redirect, and each popup it opens is checked before the request is sent. One whose address carries a value is aborted, so no server, history entry, log or result holds that address. A page's own navigation then goes to the same address without the query parameters and fragment that carried the value.

## Worker runs and current limits

**Grounds before the queue.** A goal's task that names vault items is queued only on the person's own words for each item (lina#572). Goals reads the words and keeps each verdict (`goals/grounds.rs`), and Permissions says what they come to (`permissions/secrets/grounds.rs`). The ground is the person's decision on that goal (`goals.decisions`, `origin = 'person'`) on the newest message that names the item: messages are ordered by when they were said, so a decision recorded later on an older message does not override newer words. Only what the person typed counts (`talk/said.rs`): not the text of a file or page that came with the message, and not the question of a card, which the agent wrote. When a card's question names the item, only a clear yes to it is a ground. Any other answer holds the task, also after earlier words that allowed the item and when the person takes the answer back: a no, a yes with a condition, or an option such as "Sign in". An answer that names the item counts when it says to use it or gives only its name, without a no, a delay, a condition or a question beside it. The item counts as named only as a word of its own, so `email` or `mail-2` does not name `mail`, while `mail을` does, and case is ignored. When the clause that names it says not to use it (`don't use mail`, `mail 쓰지 마`), the task is held even if earlier words allowed it, and later words that name it without a refusal allow it again. A message that both allows and refuses the item refuses it. An earlier use of the item, by this goal or another, is not a ground, and archiving or deleting the item through LINA after the words were said (`permissions.secret_uses`) withdraws them. The words are read again before a queued run is given to a node, so a run whose words were withdrawn while it waited is not given out. Each verdict is a `goals.decisions` data row `secret_grounds` with the task, the item, `allowed` or `held`, a fixed reason and the decision it rests on; the same verdict is not written twice. A held task gets no run: nothing is read from the vault, no card opens, the goal's other tasks go on, and the goal session is woken once to ask the person, whose answer recorded with `plan` (`decided`, by the person) lets the task start. Every path that queues a run passes this check (`goals::run_queue`). The vault is not read here: an item gone from the vault outside LINA is found at claim, as below.

Tasks declare `secrets: [{item, field, env, file?}]`. On claim (20s timeout outside the DB lock), `lina-core` resolves values into base64 `Given.secrets`, logs `permissions.secret_uses`, and `lina-node` injects them as env vars. No value is written to a file: a task that asks for one as a file (`file: true`) ends `unverified` at claim with `cause: secrets: "<item>" is asked for as a file in <ENV>, ...`, before the vault is read and before a node gets the run, and a node given `file: true` by an older core starts no tool and ends the run with the same line. A program that takes a key only from a file path is not supported in worker runs. `Given.secrets[].file` stays on the wire, always `false`, for nodes that read it; a node removes the `tasks/<id>/secrets/` folders older nodes left when it starts, and names in its output each task whose folder it could not remove. `lina-node` masks `log.txt` as `[secret <ENV>]` and scans outgoing `git rev-list` commits, trees, and blobs (`GIT_NO_REPLACE_OBJECTS=1`), `RESULT.md`, and staged uploads, aborting as `unverified` (`cause: secrets: ...`) on any match.

**External agents.** A run of an external agent (`Kind::Agent`, such as `omo`) and each of its version and proof checks start from an empty environment. From the node's own the agent keeps only `PATH`, `LANG`, `LC_ALL`, `LC_CTYPE` and `TZ` (`AGENT_ENV` in `services/node/src/drive.rs`), so a credential variable or an agent socket of the machine user does not reach it. `HOME` is a private folder. Everything else in a run's environment is what the node hands it: the task's secrets and the variables listed in [nodes.md](nodes.md#current-worker-tools-confinement-leases-and-files). The coding apps (`claude`, `codex`, `cursor`, `antigravity`) sign in through the machine user's home and still inherit the node's environment on a whole-device node.

**Current limits (worker runs).** The node routes worker HTTP and HTTPS requests through the [worker outbound gate](nodes.md#worker-outbound-gate). LINA keeps secret values out of its own model requests. Masking and scans check logs, commits, and uploads for literal values. They cannot guarantee detection of every representation. The single vault and the service-account token's permissions bound exposure.

**Current limits (conversations).** In conversation shell commands, the model writes the command sent to `lina-agent-runtime`. A command that transforms a secret before printing or writing it can evade string masking. Fixed per-service recipes where the model names a service without writing raw commands are not built yet.
