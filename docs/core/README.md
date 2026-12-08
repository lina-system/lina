# The Rust core (`lina-core`)

`crates/lina-core` is the Rust core. No Python code reads or writes the core's columns and tables, except that two
Python paths read `memory.messages.turn_id` to leave the rows of a core turn alone ([lock.md](lock.md)).

Rust code reaches an agent's rows only through `Store::scoped` (`crates/lina-core/src/store.rs`): one transaction
on a `lina_app` connection that sets `lina.agent_id` for that transaction only.

The work functions run in `Store::shared`: one transaction on a `lina_app` connection with no `lina.agent_id` set.
It commits and rolls back as `Store::scoped` does; every table with the agent policy shows no row in it.

## Storage

Storage is three addresses, so no single machine's disk limits LINA.

- **The DB.** `LINA_STORE_DSN` (`lina_app` role for `lina-core serve` and `lina-core storage check`;
  `LINA_STORE_OWNER_DSN` for `lina-core migrate`, `lina-core storage backup` and the [keep job](keep.md) of
  `lina-core serve`).
- **The forge.** `--forge <git url with {repo}>` holds the Desk repositories (each area, `inbox`, and `brain` when the
  forge has it) and every file of 8 MiB or less, or up to 64 MiB on a core with no large-file store
  ([verify.md](verify.md#files), [desk.md](desk.md)).
- **The large-file store.** `--large-files <S3 endpoint url>/<bucket>` is an S3 endpoint holding every file over
  8 MiB under its sha256 across two buckets (`<bucket>` for runs, areas, and `inbox`; `<bucket>-brain` for `brain`),
  while the forge holds a three-line pointer in its place ([verify.md](verify.md#files), [desk.md](desk.md)). Only the
  core holds `LINA_LARGE_FILES_KEY_ID` and `LINA_LARGE_FILES_SECRET`. Work machines and the app use one-hour signed
  addresses from the core.

Everything under `LINA_HOME` is staging (`artifacts/`, up to 4 GiB), cache (`desk/inbox/`, `status/`), scratch
(`forge/`, emptied at start; `tool-results/` and `scratch/`, entries removed 30 days after their last write), or
set-up (`hooks.json`, `mcp.json`, `mcp-tokens/`, `skills/`, `person/`, `profiles/`). None of it is an original of a
file.

A work machine's local copy keeps its task folders (`tasks/`) and one shared folder of fetched large files
(`files/<sha256>`, linked read-only into `work/large/` by `lina-runner fetch`) inside its runner folder, bounded
together by `lina-runner run --disk <GiB>` (50 GiB by default), with unused fetched files dropped after 30 days
([runner.md](runner.md)).

The running core takes no backup. `lina-core storage backup` writes a DB dump and forge bundles, and
`lina-core storage check` checks the DB, forge, and large-file store against each other after a restore
([storage.md](storage.md)).

## Updating a store

`lina-core migrate` applies each pending file in `services/store/migrations`.

The one store that needs a file applied by hand was made before `0117_todo_note.sql` merged and after
`0118_work_secret_uses.sql`. `migrate` refuses `0117`, because that number is below `0118`, and applies
nothing. Run these two statements as the store owner.

```sql
ALTER TABLE work.todos ADD COLUMN note text;
INSERT INTO memory.schema_migrations (version, name) VALUES ('0117', '0117_todo_note.sql');
```

## `lina-core serve`

`lina-core serve --listen <addr>` serves these, nothing else:

- `GET /api/lina/agents/{agent}/talk` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `POST /api/lina/agents/{agent}/talk` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `POST /api/lina/agents/{agent}/talk/stop` of [`docs/api/talk-client.yaml`](../api/talk-client.yaml)
- `GET /api/lina/work/items/{item_id}/talk` and `POST /api/lina/work/items/{item_id}/talk` of
  [`docs/api/talk-client.yaml`](../api/talk-client.yaml) ([goal.md](goal.md))
- `GET /api/lina/approvals`, `POST /api/lina/approvals/{request_id}` and `POST /api/lina/clarify/{request_id}`
  ([questions.md](questions.md))
- `POST /api/lina/events/ticket` ([events.md](events.md))
- the events socket ([events.md](events.md))
- `POST /api/lina/devices/{name}/restart` of [`docs/api/board-client.yaml`](../api/board-client.yaml) ([devices.md](devices.md))
- `POST /api/lina/devices/{name}/sign-in` of [`docs/api/board-client.yaml`](../api/board-client.yaml) ([devices.md](devices.md))
- `POST /api/lina/push/subscriptions` of [`docs/api/push-client.yaml`](../api/push-client.yaml) ([push.md](push.md))
- `POST /api/lina/push/subscriptions/remove` of [`docs/api/push-client.yaml`](../api/push-client.yaml) ([push.md](push.md))
- `PATCH /api/lina/work/settings` of [`docs/api/settings-client.yaml`](../api/settings-client.yaml) ([settings.md](settings.md))
- `POST /api/lina/work/settings/rollback` of [`docs/api/settings-client.yaml`](../api/settings-client.yaml) ([settings.md](settings.md))
- `POST /api/lina/pairings`, `POST /api/lina/pair`, `GET /api/lina/pairings` and `POST /api/lina/pairings/{id}/remove`
  of [`docs/api/settings-client.yaml`](../api/settings-client.yaml) ([pairing.md](pairing.md))
- `GET /api/lina/person/avatar` of [`docs/api/board-client.yaml`](../api/board-client.yaml) ([settings.md](settings.md))
- `POST /api/lina/runner/poll`, `POST /api/lina/runner/runs/{run}/end` and
  `PUT /api/lina/runner/runs/{run}/artifacts/{name}` of [`docs/api/runner.yaml`](../api/runner.yaml), with a machine
  token ([runner.md](runner.md), [verify.md](verify.md))
- `POST /api/lina/runner/runs/{run}/large-artifacts/{name}` and `GET /api/lina/runner/large-files/{sha256}` of
  [`docs/api/runner.yaml`](../api/runner.yaml), with a machine token ([runner.md](runner.md), [verify.md](verify.md))
- `GET /api/lina/runs/{run}/artifacts/{name}` of [`docs/api/work-client.yaml`](../api/work-client.yaml)
  ([verify.md](verify.md))
- `POST /api/lina/runs/{run}/cancel` of [`docs/api/work-client.yaml`](../api/work-client.yaml) ([runner.md](runner.md))
- `GET /api/lina/notices`, `POST /api/lina/notices/{id}/read` and `POST /api/lina/notices/read` of
  [`docs/api/work-client.yaml`](../api/work-client.yaml) ([notices.md](notices.md))
- `GET /api/lina/agents/{agent}/automations`, `POST /api/lina/agents/{agent}/automations/{id}/pause`, `.../resume` and
  `.../run`, and `DELETE /api/lina/agents/{agent}/automations/{id}` of
  [`docs/api/work-client.yaml`](../api/work-client.yaml) ([routines.md](routines.md#automations))
- `GET /api/lina/desk/tree`, `GET` and `PUT /api/lina/desk/file`, `POST /api/lina/desk/large-file`,
  `GET /api/lina/desk/history`, `GET /api/lina/desk/diff`, `POST /api/lina/desk/restore`,
  `GET /api/lina/desk/lookup` and `GET /api/lina/desk/search` of [`docs/api/desk-client.yaml`](../api/desk-client.yaml) ([desk.md](desk.md))

`lina-core serve` reads `LINA_STORE_DSN` (the `lina_app` role), `LINA_STORE_OWNER_DSN` (for `PATCH /agents/{agent}`,
[agents.md](agents.md)), `LINA_APP_TOKEN`, `MAGPIE_API_KEY`,
`MAGPIE_BASE_URL` (default `http://127.0.0.1:3425/v1`), `LINA_EMBEDDING_MODEL` (default
`qwen3-embedding-8b`, which keys every stored vector;
[refine.md](refine.md#the-embed-refiner)) and `LINA_HOME`, where the core's credential stores live
(default `~/.lina`); a missing or empty one of the first three stops it with a message that names the variable.

With `LINA_EMBEDDING_MODEL` unset, the core uses `qwen3-embedding-8b`. That name keys every stored vector. At start the core reads the gateway's model list, and when the name is not on it the embed refiner does not run. The core writes one line that names the variable.

It reads `LINA_PUSH_VAPID_PRIVATE_KEY`, the VAPID key it pushes with, once when it starts; without one push is off
([push.md](push.md)). The flags `--owner-agents <a,b>`, `--owner-devices <a,b>`, `--owner-login <login>` and
`--tailscale <command>` (default `tailscale`) name the devices the app's writes are taken from; without them nobody
writes through the app ([settings.md](settings.md)). The flag `--forge <git url with {repo}>` names the forge that
holds the runs' files and the Desk ([verify.md](verify.md#files), [desk.md](desk.md)); without it the files of a run
stay staged and every Desk path but the lookup answers `502 forge_error`. Each forge call clones into a folder of its
own under `LINA_HOME/forge/`, and the core empties that folder when it starts, since a crash can leave a clone behind.
Once a day the core removes from the buckets and from staging what nothing names, and from `tool-results/` and
`scratch/` each entry 30 days after its last write ([verify.md](verify.md#files)).
The flag `--large-files <S3 endpoint url>/<bucket>` names the large-file store, where each file over 8 MiB of a run or
a Desk save goes under its sha256 instead of through the core ([verify.md](verify.md#files), [desk.md](desk.md)); a url
with no bucket prints the usage. The bucket of that name with `-brain` added is the second bucket, for the objects of
the `brain` repository; a run's file, an area's file, or an inbox file goes to the first. The operator makes both
buckets, and the core makes none. `--large-files-region <name>` is the region S3 signing needs, `us-east-1` by default.
`--large-files-app <url>/<bucket>` is the same bucket as the app reaches it. Every address handed to the app is signed
for it, and without it the app is given the first address. With `--large-files`, a missing or empty
`LINA_LARGE_FILES_KEY_ID` or `LINA_LARGE_FILES_SECRET` stops the core with a message that names the variable, and the
terminal tool removes both from every command it runs. The core does not call the store at start. A store it cannot
reach shows as `502 large_files_error` on the first request that needs it. Without `--large-files` every path of the
store answers `503 large_files_off`, and a file of up to 64 MiB goes through the core into git, as before. A core
started without one of the two flags says so in one line on standard error:
`lina-core: no --forge: the files of runs stay staged and the Desk answers 502 forge_error`, and
`lina-core: no --large-files: a file of up to 64 MiB goes through the core into git, as before`. `--hold <seconds>`
(1,800 by default) sets the shortest hold for a silent work machine's run ([runner.md](runner.md)).
`--safe-mode on` runs no shell hook and sends no webhook ([hooks.md](hooks.md)); it is `off` by default.
`--engine <lina-engine>` runs each turn of an app conversation on the engine, with its home in `LINA_HOME/engine`
([engine.md](engine.md#a-turn-on-the-engine)); without it every turn runs on the core's own loop. The flag is
temporary: it goes when that loop is deleted.
`--spool <spool file>` names the collectors' spool that the keep job reads every 5 minutes ([keep.md](keep.md)). The
job connects with `LINA_STORE_OWNER_DSN`, so a core with `--spool` needs it in its environment; the core starts
without it, and each run of the job then fails. Without `--spool` the job stores nothing, and the core says so in one
line on standard error: `lina-core: no --spool: the keep job stores nothing`.
`--secrets <vault>` names the install's one vault and `LINA_SECRETS_TOKEN` the token that reaches it, read once when
the core starts ([the secrets design](../design/secrets.md)). Secrets are on only with both, and the core does not call
the backend at start. Without one the core starts and says which in one line on standard error:
`lina-core: no --secrets: every secrets operation answers secrets_off`, or
`lina-core: no LINA_SECRETS_TOKEN: every secrets operation answers secrets_off`. The answer then is
`Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN.` The interface
is the `Secrets` trait in `crates/lina-core/src/work/secrets.rs`, with the `Secret` type, which cannot be printed,
compared, serialised or logged. Its backend runs the command-line program `op` as a child process, and
`lina-core secrets check --secrets <vault>` proves the token against the vault ([secrets.md](secrets.md)). With both,
the core reaches the vault through that backend (`terminal`, [`secrets`](tools/secrets.md), the `plan` tool and the
claim); a build with the `test-tools` feature reaches the stand-in that keeps its items in memory in its place only when `LINA_CORE_STAND_IN`
names a file of its items, as the integration tests do.
Every request to the talk paths carries `X-Hermes-Session-Token` equal to `LINA_APP_TOKEN` or to the token of a
paired device ([pairing.md](pairing.md)), else it is answered `401 unauthorized`.
`--cors-origin <origin>` answers CORS for that one origin on the talk route, `POST /api/lina/events/ticket` and the
events socket only. The value is the origin as the browser sends it (`http` or `https`, an ASCII host, optional port). A
matching `OPTIONS` is answered `204` and does not pass the token check. A real request from that origin still passes
the token check. Unset, or from any other origin, the core sends no CORS header.

## Parts

Each part of the core has its own file. A new part adds its file and one line here, in file-name order.

- [agents.md](agents.md): the agent rows and `lina-core agent set`
- [brain.md](brain.md): the brain's private and shared pages and lines, the index of the page files, the person refiner
- [channels.md](channels.md): `lina-core keep channels`, the channel messages and the people roster
- [desk.md](desk.md): the Desk's repositories on the forge, its paths, who writes, and the inbox the agents read
- [devices.md](devices.md): what the owner asks of a work machine: a restart or a sign-in
- [events.md](events.md): the events socket and the events the core appends
- [goal.md](goal.md): the goal session, its digest and note, the driver's rules and limits, and the tools by kind
- [hooks.md](hooks.md): the shell hooks and outbound webhooks of `LINA_HOME/hooks.json`, and when each fires
- [verify.md](verify.md): verifying an ended run, the files of a run and the plain subagent
- [keep.md](keep.md): `lina-core keep`, which stores the collectors' external messages raw, masked and once
- [lock.md](lock.md): one core for each store, recovery at start, and the two Python paths that leave core rows alone
- [mcp.md](mcp.md): the MCP servers of `LINA_HOME/mcp.json`, which agent may use which, and the trust card
- [mock.md](mock.md): the mock model, its script file, and `scripts/mock-core.sh`
- [notices.md](notices.md): the one-line notices an agent tells the person, their sentence, and their read
- [pairing.md](pairing.md): pairing a device with its own app token, taking one back, and the token check
- [point.md](point.md): messages that point at a work item or a report, and who writes them
- [push.md](push.md): the push key, the devices to push to, and the sender
- [questions.md](questions.md): approval and clarify questions to the person, and their answer paths
- [compress.md](compress.md): when a turn compresses its conversation, and what a compression writes
- [redact.md](redact.md): what `file_content` masks
- [refine.md](refine.md): the refine loop off the turn path, the nightly batch, the summary, extract, promote,
  consolidate and embed refiners and their tables
- [reports.md](reports.md): the view `work.reports` and the reads of reports
- [runner.md](runner.md): the runner protocol of a work machine, the lease, the hold, the lost-run rule, and a work
  machine's local copy
- [routines.md](routines.md): `lina-core routine set`, the routines' tick and the core's jobs
- [secrets.md](secrets.md): the secrets interface, the `op` backend and `lina-core secrets check`
- [settings.md](settings.md): the table `work.settings`, the reads and writes of the work settings, and who may write
- [sources.md](sources.md): the originals an agent read, kept whole, and the spans of them a line cites
- [storage.md](storage.md): `lina-core storage backup` and `lina-core storage check` after a restore
- [talk.md](talk.md): the talk route, how a turn is stored, and the stop path
- [telegram.md](telegram.md): `lina-telegram`, the thin Telegram test client of the talk route
- [tools.md](tools.md): the tool round, and the links to each tool's file
- [voice.md](voice.md): `lina-core voice check`, which scores an agent's answers against its persona
- [work.md](work.md): the work record: its tables, functions, views, and the item read
