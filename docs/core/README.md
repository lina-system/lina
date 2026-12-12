# Core server (`lina-core`)

`crates/lina-core` is the core process of `lina-server` ([ARCHITECTURE.md](../../ARCHITECTURE.md)). Agent-scoped queries run inside `Store::scoped` (`SET LOCAL lina.agent_id`); cross-agent goal and dispatch queries run inside `Store::shared`, where PostgreSQL RLS hides agent-private rows ([docs/store.md](../store.md)). Only one `lina-core` instance attaches to a database at a time under an exclusive session advisory lock.

## Storage

- **Database.** PostgreSQL with `pgvector` (`LINA_STORE_DSN` as `lina_app` for `serve` and `storage check`; `LINA_STORE_OWNER_DSN` as `lina` for `migrate`, `storage backup`, `keep`, `roster`, and `PATCH /api/lina/agents/{agent}`).
- **Forge.** `--forge <git url with {repo}>` backs Desk repos (areas, `inbox`) and Brain (`brain`) with bare Git repositories today. Files up to 8 MiB store as Git blobs (up to 64 MiB when no large-file store is configured).
- **Large-file store.** Optional S3 backend via `--large-files <S3 url>/<bucket>` (`--large-files-app`, `--large-files-region`, `LINA_LARGE_FILES_KEY_ID`, `LINA_LARGE_FILES_SECRET`) stores files above 8 MiB under `<bucket>` (Desk) and `<bucket>-brain` (Brain) behind 1-hour presigned URLs. The built-in local large-file backend described in [ARCHITECTURE.md](../../ARCHITECTURE.md#storage-layout) is not built yet.
- **Local `LINA_HOME`** (default `~/.lina`). Temporary staging (`artifacts/`, 4 GiB cap), caches (`desk/inbox/`, `status/`), scratch (`forge/` cleared on startup; `tool-results/`, `scratch/` and the conversations' work folders `work/` pruned after 30 days), the files of the engine's sessions (`engine/sessions/<conversation>/`, checked every hour and removed at the first check a day or more after their last write, so at most 25 hours), copies kept before a command deletes or writes over files (`kept/`, removed after 30 days or above 20 GiB, [permissions.md](permissions.md)), and install files (`mcp.json`, `mcp-tokens/`, `skills/`, `person/`, `agents/`). On start `serve` moves an existing `profiles/<agent>` folder to `agents/<agent>` when that does not exist yet.
- **[Session files](engine.md).** On every machine, the engine writes session text under `LINA_ENGINE_HOME` only after the core masks it. This covers long command and tool output, fetched pages, text blobs from MCP tools, and text that file tools write to `local://`. The engine keeps images in memory and skips the document conversion cache. MCP results carry PNG, JPEG, GIF, and WebP images inline. The engine converts other images it can decode in memory to PNG and converts PDF, DOCX, PPTX, XLSX, and EPUB documents to text. The result names the type and size of media it cannot use, including audio, video, HEIC, HEIF, and AVIF. The engine saves no media file. On a supported Linux server, Landlock confines conversation commands to their scratch folder for writes. A goal turn and its subagents cannot run a program or redirect command output to a file. Without Landlock, including on macOS, a command can write directly into the session folder. The engine can mask that file only after the call, so the original bytes can remain if the engine stops first.

Run `lina-core migrate` to apply pending SQL files from `services/store/migrations/` via `LINA_STORE_OWNER_DSN`. Run backups and consistency checks with `storage backup` and `storage check` ([storage.md](storage.md)).

## `lina-core serve`

`lina-core serve --listen <addr> --engine <lina-engine>` serves `/api/lina/*` (`docs/api/{talk,goals,board,desk,push,settings}-client.yaml`, `nodes.yaml`). With `--app <folder>` (a build of `app/`, which must hold `index.html`) it also serves that folder under `/app/` without a token, so one process answers for the API and the web app.

- **Required external service.** A Magpie model gateway is required (`MAGPIE_BASE_URL`, default `http://127.0.0.1:3425/v1`; `MAGPIE_API_KEY`, required even when the gateway takes none).
- **Required env.** `LINA_STORE_DSN`, `LINA_STORE_OWNER_DSN`, `LINA_APP_TOKEN` (`X-Lina-Token` or paired device token), `MAGPIE_API_KEY`.
- **Optional env.** `LINA_HOME`, `LINA_EMBEDDING_MODEL` (default `qwen3-embedding-8b`, probed on start and disabled if rejected), `LINA_PUSH_VAPID_PRIVATE_KEY`, `LINA_SECRETS_TOKEN`, `LINA_LARGE_FILES_KEY_ID`, `LINA_LARGE_FILES_SECRET`.
- **Flags.** `--app`, `--cors-origin`, `--forge`, `--goal-driver on|off`, `--hold` (default `1800`s), `--large-files`, `--large-files-app`, `--large-files-region`, `--lease` (default `90`s), `--owner-agents`, `--owner-devices`, `--owner-login`, `--secrets`, `--spool` (runs `keep` every 5m via owner DSN), `--tailscale`, `--ticket-life`, `--tool-limit` (default `60`s).

## Owner-client gate

Owner-sensitive writes (settings changes and rollbacks, `PATCH /api/lina/agents/{agent}`, device pairing mutations, Desk and Brain direct edits, and approval-card answers) require a registered owner Tailscale device when `--owner-login` and `--owner-devices` (and optionally `--owner-agents`) are set. Unadmitted callers see `writable: false` on reads and receive `403` on writes. Settings writes also require `If-Match` against the current `ETag`.

## Telegram bridge (`lina-telegram`)

`crates/lina-core/src/bin/lina-telegram.rs` is a thin client bridge that forwards authorized owner Telegram chats to `lina-core` over `/api/lina/*` using `X-Lina-Token`. It keeps no memory or business rules of its own. Everything the owner sends reaches the core as parts with `X-Lina-Client: telegram`: the text or caption as a text part (a `forwarded` part when Telegram marks the message as forwarded, with `from` naming the original sender or chat in plain words and `date` the time it was first sent), the largest size of a photo as an image part, and a document as a file part, or as an image part when its media type is `image/*`. The bridge fetches photos and documents from the Bot API. A file of 8 MiB or less goes in the message. A file above 8 MiB is saved to a temporary file in the bridge's temp folder while the bridge works out its sha256 and size from the stream, then the bridge asks `POST /talk/files`, puts the bytes at the signed address when the large-file store does not hold them, and names the file in the message by its sha256 and size. The model is told the file's name, media type and size, and never sees its content. The bridge decides by the bytes that arrive, not by the size Telegram announces, and it removes the temporary file whether the transfer works or fails. A picture above 8 MiB travels this way too, so the model is told its name and does not see it. If the core runs with no large-file store, the owner is told that this LINA takes files up to 8 MiB. A file above 5 GiB is refused, and Telegram may refuse to hand over a big file at all, which the owner is told as well. Stickers, voice messages and locations are dropped.

## Reference docs

- [engine.md](engine.md): `lina-engine` build, wire v1 protocol, process isolation, and DB cut-over runbook
- [nodes.md](nodes.md): `lina-node` join/poll protocol, worker runs, leases, and current external coding tools
- [storage.md](storage.md): Forge, large-file store, `storage backup`, and `storage check`
- [goals.md](goals.md): goal driver loop, limits, `RESULT.md` verification
- [pages.md](pages.md): Brain and raw-memory layers, RLS, frozen briefing layout, and background refiners
- [permissions.md](permissions.md): terminal command rules, copies kept before a delete or an overwrite, decision rows and undo
- [secrets.md](secrets.md): `op` vault backend, redaction rules, `secrets check`, and current containment limits
- [channels.md](channels.md): `keep` spool and external channel import, `leave-out`, and `roster` linking
- [mcp.md](mcp.md): `LINA_HOME/mcp.json`, per-agent allowlists, OAuth tokens, and timeouts
- [mock.md](mock.md): `lina-mock-magpie` scripted gateway and `scripts/mock-core.sh`
- [voice.md](voice.md): `lina-core voice check` persona evaluation harness
