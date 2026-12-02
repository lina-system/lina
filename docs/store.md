# The memory store

All memory lives in one Postgres with pgvector, run in Docker and set up by LINA. The Honcho server
(api and deriver), built from `services/honcho`, runs beside it and keeps its tables in schema `ltm`.

| Schema | Holds |
| --- | --- |
| `memory` | messages, the identity registry (`identities`, `identity_keys`) |
| `ctx` | context summaries |
| `ltm` | long-term memory (the Honcho server's tables) |
| `vec` | embeddings |
| `brain` | the brain's pages, aliases, links, timelines, atoms, merges and proposals ([brain.md](brain.md)) |
| `reports` | reports and their versions (lina#263, "Reports" below) |

## Installing

```sh
lina store install   # also run by `lina install`
lina store status
```

`install` needs Docker (Docker Desktop on a Mac). It builds the Honcho image from
`services/honcho`, starts the database, runs Honcho's migrations as one job, starts the api and the
deriver, and runs the smoke test (`GET /health`, `POST /v3/workspaces/list`, and the Alembic
revision in `ltm.alembic_version`). Run on a machine that already has a store, it upgrades instead
(see below).

The files are in `services/store/`: `compose.yaml` (compose project `lina-store`) and
`initdb/10-lina-store.sh`, which runs once on an empty cluster. They and `migrations/` are package data of
`services.store`, so an installed wheel carries them; the Honcho build context (`services/honcho`) is not
packaged, and `install` needs a source checkout for it. One store serves every profile, so
its settings are under the LINA root, not a profile home, in `store/`:

| File | What it is |
| --- | --- |
| `store.env` | Generated on first install (mode 0600): the three role passwords, the ports (Postgres `54320`, Honcho `8000`, both on 127.0.0.1) and the data volume's name |
| `honcho.env` | Honcho settings such as LLM and embedding keys (`LLM_*`, `EMBEDDING_*`); read by the api, deriver and migration job. Install and upgrade add the embedding defaults it does not set yet (see Configuration) and leave the lines already there alone |
| `backups/` | Backup generations |

## Roles and row-level security

The default `memory.store_reader` setting is `auto`. With `auto` or an unset key, lexical search
looks for `lina-store-reader` in the absolute entries of the service's `PATH`, then in the
installation's `bin` directory. It never uses a checkout build. `lina install` uses Cargo to install
the locked reader in the managed `bin` directory and then removes its build directory. The reader
is optional: when Cargo is missing or the build fails, `lina install` prints why, still installs or
upgrades the store, and a later `lina install` retries the reader. When the executable is missing
or the OS cannot launch it, search returns Python lexical results and logs one fallback warning
per process.

Set `memory.store_reader` to `rust` to require the executable or to `python` to select Python.
A required executable that cannot start, or a Rust child that starts but fails a read, reports
the affected sources in `skipped`. This holds under `auto` too once the child has started: a
failed read is a reader or store fault that a silent Python retry would hide, and the Python
reader would meet the same store. The failure is logged once per process and doctor shows it.
Run `python -m plugins.memory.lina.store_reader doctor`
in the service environment to see the effective backend, binary path, managed Cargo version,
binary digest and probe result. A binary supplied outside the managed installation has no
managed version receipt. The digest identifies the file that doctor found.

Each process keeps up to eight store connections, with one child and one pipe worker per DSN.
This caps the number of idle PostgreSQL sessions while allowing different stores to read concurrently.
When the pool is full it evicts the least recently used idle child. A request waits up to 12 s for
its store's child to be free, then has its own 12 s to read, so time spent queued never shortens
the read. Requests to the same store share a connection and run in order of acquisition. Each
transaction sets the requesting profile's `lina.agent_id` and runs read-only. Selecting Python
closes the cached Rust connection for that store. The persistent reader stays the default. On the synthetic parity store its latency matches the
Python reader. A new process per request takes about three times as long.

| Role | Used by | Can |
| --- | --- | --- |
| `lina` | `lina store` (over the container's local socket) | everything (cluster superuser) |
| `lina_app` | agents | read and write its agent's rows in `memory`, `ctx` and `vec`; also read shared `memory.messages` rows with `scope = 'agents'` and their `vec` chunks (owner `*`) |
| `lina_refiner` | the refiner (lina#198), by `SET ROLE` | NOLOGIN; read, add and retire entries of the shared word list `memory.word_list` and add its pairs (`memory.word_pairs`), nothing else |
| `honcho` | the Honcho server | own schema `ltm` and migrate it; SELECT and INSERT on `memory.messages`, REFERENCES on its `message_id`, and USAGE on schema `memory`; read and write its own vectors (kinds `message` and `document`) in `vec.embeddings`, nothing else in `vec` |

Every table in `memory`, `ctx`, `ltm` or `vec` that has an `agent_id` column gets row-level
security when it is created (or gains the column): an event trigger enables and forces it and adds
the policy `lina_agent_rows`. A session says which agent it acts for with
`SET lina.agent_id = '<agent>'`; it then sees and writes only that agent's rows, and with no agent
set it sees none. The superuser `lina` is not limited by the policy.

The work record's schema `work` is outside the event trigger: each migration that creates a `work` table with
`agent_id` applies the same policy itself through `public.lina_apply_agent_rls` and grants it to `lina_app`
(`0004_work.sql` for the record's tables, `0024_work_artifact.sql` for `work.artifact`, a run's result records,
lina#527).

The `honcho` login is a trusted cross-agent server, not an agent principal. Migration
`0002_honcho_messages.sql` adds role-specific SELECT and INSERT policies on `memory.messages`:
it can read across agents and insert rows with a non-null `agent_id`, including from its
AUTOCOMMIT read sessions. It cannot UPDATE, DELETE or TRUNCATE shared text and has neither
table ownership nor BYPASSRLS. The `lina_app` policy is unchanged. Keep Honcho's database
credentials server-side; Honcho's API authorization still governs workspace access.

For collection, `0002_honcho_messages.sql` grants `lina_app` only EXECUTE on
`memory.honcho_holds_message(bigint)`, not SELECT on `ltm.message_meta`. The
SECURITY DEFINER function has a fixed `pg_catalog` search path and a qualified metadata
lookup; PUBLIC cannot execute it. A boolean is the smallest required access, and the function
can return false before the `ltm` schema or table exists, since store migrations run before
Honcho's migration job. It does not expose metadata columns or grant writes into `ltm`.

Migration 0005 adds a permissive **SELECT-only** policy on `memory.messages` for `scope = 'agents'`.
These owner-level external rows have NULL `agent_id`: every agent can read them, including a session with
no agent set, but the existing write policy still rejects inserting or changing NULL/another agent's rows.
The extra SELECT policy does not grant INSERT, UPDATE or DELETE access.

Migration 0009 does the same for their vectors. `lina store reembed --source messages` writes the `vec.chunks` row
and `chunk` vector of such a row with the shared owner `*` as `agent_id` (`hermes_state_store.SHARED_VECTOR_OWNER`),
which is not a profile name, so no agent's `lina_agent_rows` matches it for a write. The SELECT-only policies
`lina_shared_chunks` (`vec.chunks`) and `lina_shared_chunk_vectors` (`vec.embeddings`, kind `chunk`) let every
agent read rows with that owner, so an agent's vector search finds the shared external messages beside its own rows.
The migration also gives that owner to such vectors written before it with the owner `'None'`.

Migration 0016 adds the owner's word list ([korean.md](korean.md)): `memory.word_list` has no `agent_id`, a
SELECT-only policy lets every agent read it, and `lina_app`'s write grants on it are revoked; only the owner (`lina`)
and `lina_refiner` write it. Its sentence pairs, `memory.word_pairs`, have no `lina_app` grant at all.

## Standing rules

`memory.standing_rules` keeps one row per `(rule_id, version)`. A `conduct` rule records how to work. A `filter`
rule also carries a JSON object `filter_match` and a `filtered_count` starting at zero. Forced row-level security
lets `lina_app` read versions for `agent:<profile>` matching its `lina.agent_id` and shared versions owned by `*`.
Scope `all` uses `*`, scope `agent` uses an agent identity, and scope `place` adds a `channel:`, `source:` or
`goal:` reference to either owner. The store owner `lina` can inspect the full history.

Agents have SELECT on the table. Their only write grant is EXECUTE on
`memory.record_standing_rule(rule_id, source_uid, kind, scope, agent_id, place_ref, statement, status, cites, filter_match)`.
The last three arguments default to `active`, an empty UID array and SQL NULL. The function returns the new
version number. It derives `recorded_by` from the calling session and `said_at` from the cited turn. The source
must be a retained `memory.messages` user turn in a session of the recording agent, with speaker and grade both
`owner`. A gateway note has its own `note:` reference. Earlier citations must belong to the caller and have
owner or agent grade. Every rule version, including a tombstone, has grade `owner`.

Writers serialize on the rule ID. Recording a new active version or ending an active rule marks its predecessor
`replaced` with the successor's version and date in the same transaction. A partial unique index permits one active
version. Text, scope and source are immutable. An `ended` version retains the history. For an explicit erasure
the store owner sets `forgotten_at` on the latest version, the same marker used for messages. A trigger erases
the rule's text, references, match and earlier versions in that transaction. The remaining `forgotten` row
records the rule ID, date and `forgotten_by = 'owner'`. That ID cannot be reused. The SQL operation leaves
the original conversation intact.

## Migrations

Honcho migrates `ltm` itself. Schemas `memory`, `ctx` and `vec` belong to LINA: each
`services/store/migrations/NNNN_<name>.sql` runs once, in its own transaction, and is recorded in
`memory.schema_migrations`. `lina store install` and `lina store upgrade` (also the upgrade rehearsal) run the
pending ones before Honcho's job (`hermes_cli/store_migrations.py`); running them again changes nothing. A new
migration is a new file with the next number; a file that has run is never edited.

`lina-core migrate` applies the same files against the same ledger. The files are compiled into the binary, and
the command connects with the store owner's connection string in `LINA_STORE_OWNER_DSN`.

## Agents, conversations and turns (`lina-core`)

`crates/lina-core` is the Rust core. Migrations `0034_core_turns.sql`, `0035_agent_roster.sql`,
`0038_agent_workdir.sql`, `0040_core_tool_calls.sql` and `0041_pointing_messages.sql` add what the core stores. No
Python code reads or writes these columns and tables, except that two Python paths read `memory.messages.turn_id` to
leave the rows of a core turn alone (below).

| Table | What it holds |
| --- | --- |
| `memory.agents` | one row for each agent; `model`, `reasoning_effort`, `persona`, `timezone`, `display_name`, `specialty` and `workdir` are its settings. The core serves an agent whose row has a model and no `deleted_at`. `reviewer` (default false) marks an agent that only gives verdicts on runs. `lina_app` reads its own agent's row and cannot write it |
| `memory.conversations` | one conversation of an agent, with the system prompt it was created with; `kind` is `app` (the owner's conversation with the agent), `goal` (the conversation of one goal) or `part` (an agent's conversation in a goal it does not own). The partial unique index `conversations_one_app` allows one `app` conversation for each agent |
| `memory.turns` | one turn of a conversation and its state: `queued`, `running`, `complete`, `failed` or `interrupted`. A unique index allows one `running` turn for each conversation |
| `memory.messages.turn_id` | the turn that a message written by the core belongs to; NULL on every other row |
| `memory.tool_calls` | one tool call of a round, by conversation and call id, with its turn and state: `staged`, `done` or `unknown`. Its result is the call's tool row in `memory.messages` |

`lina-core agent set <agent> [--model <name>] [--reasoning-effort <effort>] [--persona <text>] [--timezone <zone>]
[--display-name <text>] [--specialty <text>] [--workdir <absolute path>]` writes or updates one agent row with the
owner's connection string. A flag that is not given keeps the stored value. A time zone that `pg_timezone_names`
does not list is refused. `display_name` is the name the agent goes by (its id when empty) and `specialty` its
field; both default to empty. `workdir` is the agent's working directory, the only base of a relative path its
tools read; it must be absolute, and NULL, the default, means a relative path is refused.
For example:

```sh
lina-core agent set alpha --model <model> --display-name Alpha --specialty "research" --persona "<the agent's voice>"
```

Adding an agent is adding its row: a running core serves it on the next request, with no restart and no code
change.

`lina-core schedule set <agent> <name> [--cron <expr>] [--zone <zone>] [--prompt <text>] [--state on|off]` creates
or changes the agent's schedule `name` in the agent's app conversation, made when the agent has none. It connects
with `LINA_STORE_DSN` (the `lina_app` role), because the work module is the only writer of `work.schedules`. A flag
that is not given keeps the stored value. A new schedule needs `--cron` (five fields), `--zone` (an IANA name) and
`--prompt`, and is `on` unless `--state off` is given. Every set computes the next due time from now, so a resumed
schedule does not fire for the slots it was off.

Rust code reaches an agent's rows only through `Store::scoped` (`crates/lina-core/src/store.rs`): one transaction
on a `lina_app` connection that sets `lina.agent_id` for that transaction only.

### Serving the app's talk route

`lina-core serve --listen <addr> [--ticket-life <seconds>]` serves `POST` and `GET
/api/lina/agents/{agent}/talk` and `POST /api/lina/agents/{agent}/talk/stop` of
[`docs/api/talk-client.yaml`](api/talk-client.yaml), `GET /api/lina/work/items`, `GET /api/lina/work/items/{id}` and
`GET /api/lina/reports/{id}` of [`docs/api/work-client.yaml`](api/work-client.yaml), `GET /api/lina/agents` of
[`docs/api/board-client.yaml`](api/board-client.yaml), `POST /api/lina/events/ticket` and the events socket below,
nothing else. It reads
`LINA_STORE_DSN` (the `lina_app` role), `LINA_APP_TOKEN`, `MAGPIE_API_KEY`, `MAGPIE_BASE_URL` (default
`http://127.0.0.1:3425/v1`) and `LINA_HOME`, where the core's credential stores live (default `~/.lina`); a missing
or empty one of the first three stops it with a message that names the variable. Every request to the talk paths
carries `X-Hermes-Session-Token` equal to `LINA_APP_TOKEN`, else it is answered `401 unauthorized`. Every statement
of a talk request runs in `Store::scoped` for the agent in the path, so a turn sees only that agent's rows.

### The events socket

`GET /api/lina/events` is the WebSocket of `ChangeMessage` in [`docs/api/board-client.yaml`](api/board-client.yaml).
It takes the token in `X-Hermes-Session-Token`, or a one-time ticket as `?ticket=`. A browser cannot set a header
on a WebSocket, so it calls `POST /api/lina/events/ticket` with the token and gets `{ticket, expires_in}`. The
ticket is 32 random bytes. It works once and lasts 30 seconds, or the number of seconds `--ticket-life` names. A used,
expired or unknown ticket, a missing credential, or `?token=` is answered `401 unauthorized` before the upgrade.
The talk paths do not take `?ticket=` or `?token=`.

The cursor is the `seq` of the last event the socket was sent, in decimal. With no `since`, the first message is a
batch at the last `seq` with no events. With a `since` the core can read, it is the events after it, in order. Any
other `since`, such as a number above the last `seq` or a cursor kept from the Python server, gets one resync at the
last `seq`, and the stream goes on from there. After that a socket gets a batch whenever events were appended, at
most every 300 ms, and an empty batch at its cursor after 3 s with nothing to send.

The core appends one event to `memory.events` (migration `0037_core_events.sql`) in the transaction that ends a turn
as `complete` or `failed`, or as `interrupted` by a stop, and in the one that writes a pointing message:
`{source: "talk", kind: "message", id: <agent>}`. A report adds `{source: "reports", kind: "created", id: <the
report>}` (below). The table
has no `agent_id`, because the owner's app reads every agent's changes; `lina_app` can read and add rows but not
change or remove them.

### The work record

Migration `0039_work_record.sql` adds the one work record of the Rust core: goals, their tasks and runs, waits and
machines. The tables have no `agent_id` and no row-level security, because every agent reads the same work.

| Table | What it holds |
| --- | --- |
| `work.machines` | one machine that runs tasks: its name, its keeper, the sha256 of its join code and token, and `removed_at` |
| `work.goals` | one goal of an owner, with its own conversation: title, direction, state `open`, `stopped` or `done`, and `changed_at`, `wake_tries` and `wakes` |
| `work.tasks` | one task of a goal, numbered `n` in the goal: done-when, kind `code` (with a repo) or `other`, brief, optional reviewer, the `after` list of tasks it waits for, state `planned`, `done` or `dropped` |
| `work.parts` | the conversation of an agent that takes part in a goal it does not own |
| `work.runs` | one attempt at a task and its state: `queued`, `running`, `checking`, `reviewing`, `unjudged`, `proven`, `accepted`, `rejected` or `cancelled`. The unique index `runs_one_live` allows one run for each task in the first five states |
| `work.artifacts` | a file a run produced: name, sha256 and size |
| `work.waits` | one thing an agent waits for, mostly from the person: what, why, a recommendation, state `open` or `done` and the answer. The unique index `waits_once` allows one open wait for each `once_key` |
| `work.corrections` | a correction the person gave an agent, about a goal or task |
| `work.retros` | what worked and what failed, written when a goal is done |
| `work.schedules` | one scheduled prompt of an agent: cron, time zone, state `on` or `off` and the next time it is due |
| `work.fires` | one time a schedule fired, and the turn it started |

Rows change only through the functions of `crates/lina-core/src/work.rs`. Each takes the caller's transaction, so a
caller can make several changes and write a message in one commit. Each change first takes the events advisory lock,
then leaves one state for another with one guarded `UPDATE` (or a guarded `INSERT`); from the wrong state it changes
no row and returns false or None. For each row it inserts or moves it appends one event to `memory.events` in the
same transaction: `{source: "work", kind: goal|task|run|wait|machine|schedule, id: <the row's uuid>}`; a fire's
event has its schedule's id. A change to a goal or to one of its tasks, runs or waits also sets the goal's
`changed_at` and resets `wake_tries` to 0. The store holds only the sha256 of a machine's join code and token.

The work functions run in `Store::shared`: one transaction on a `lina_app` connection with no `lina.agent_id` set.
It commits and rolls back as `Store::scoped` does; every table with the agent policy shows no row in it.

`lina-core serve` runs the scheduler's tick every 10 seconds, the first at start. Each schedule that is `on` and due
fires in one transaction of its keeper: the guarded move of `next_due` to the first slot after now, the fire row of
the latest due slot with the earlier due slots counted in `missed`, and the queued turn in the schedule's
conversation. So downtime is caught up with one fire. Of two ticks that race, one fires; the primary key of
`work.fires` also refuses a second fire of a slot. The turn's first message is `[LINA schedule]`, the time in the
agent's zone, a blank line and the prompt, with speaker `gateway`; the turn then runs in the conversation's queue as
a talk turn does. A fire whose turn a restart cut off is not run again: the turn ends `interrupted`, and the schedule
stays `on` and fires at its next slot.

Three views read the record; `lina_app` can select from each:

- `work.goal_stand` gives each goal its `reading`, a `detail` list and `since` (the goal's `changed_at`). The owner
  has the move when a run of the goal is `unjudged`, or when nothing is pending: no run is `queued`, `running`,
  `checking` or `reviewing`, no wait of the goal is open and no task is ready to start. The reading is `done` or
  `stopped` when the goal is in that state; `stuck` when the owner has the move and the goal was woken 3 times or
  more with no change; `running` when the owner has the move; `waiting` otherwise. The detail of `running` and
  `stuck` is what the owner has to do (`plan`, `judge: <task>` or `decide what is next`); of `waiting`, one line for
  each pending thing; of `stopped`, the reason.
- `work.person_waits` lists every open wait, by keeper, then by the time it was opened.
- `work.goal_retro` gives each goal its retro lines, the person's corrections and each redo (a rejected run or a
  dropped task).

`lina_app` can read, add and change these rows but not delete them. The older singular tables (`work.goal`,
`work.run`, ...) are untouched; they go with the Python work module. `work.artifacts`, `work.corrections` and
`work.parts` have no writer yet.

Migration `0042_work_items.sql` adds the item read of the work view (lina#1365, design on lina#1099). Goals, tasks
and waits gain `line`, the one sentence an agent writes for an item's state; goals and waits gain a `due` date; waits
gain `options`, the answers they offer, and the check `waits_recommend_is_an_option` refuses a `recommend` outside a
non-empty `options`. Nothing writes `line` or `options` yet. Two views serve `lina-core serve`'s reads:

- `work.items` gives one row for each goal, task and wait: its kind, title, state, detail, `since`, line, owner,
  doer, `on_person` (an open wait), its goal, task and conversation, and `due`. A goal's state is its
  `work.goal_stand` reading; a planned task is `waiting` while an open wait names it, with one `detail` line for
  each such wait, `running` once it had a run and `not_started` before; a wait is `waiting` or `done`.
  `GET /api/lina/work/items` filters and orders it.
- `work.agents` gives the id, name (the display name, else the id), specialty and reviewer flag of each agent with a
  model that is not deleted. `memory.agents` forces row-level security, so this view runs with the rights of the
  role that ran migrate, as `memory.recover_turns()` does, and shows those four facts only.

### How a turn is stored

The system prompt is assembled when the conversation is created and never changes after: the base text
(`crates/lina-core/src/base.md`), then the agent's name, its field and its persona. Each request to magpie is that
prompt plus the stored messages of the conversation up to the turn's own, in order: every owner's message, every row
of a complete or interrupted turn, and every row of the turn that is running. A call with no stored result is left
out of the request, and so is a row that then holds neither text nor a call. The message of a turn that waits behind it is not in
the request. A conversation runs one turn at a time. A turn row starts `queued`, becomes `running` when every turn
before it has ended, and ends `complete`, `failed` or `interrupted`. A message that arrives while a turn runs is answered
`talk.started` at once, and its turn runs next. The owner's message is written when the turn is queued and stays
when the turn fails, so the next request carries it. A reply splits into messages at a line that holds only
`[next]`; the marker is not stored, and each message is one row, written when the turn completes. The core writes
its rows with `source = 'agent'`, uid `agent:<agent>:<hex>` and the `turn_id` of their turn.

Each request offers the core's own tools: `read_file` and `report` (title, summary, body, line; below). A reply that
ends with tool calls is a round. A
reply whose arguments are not all JSON (empty arguments count as `{}`) is neither stored nor run, and the model is asked
again; the third such reply in a row is stored with `{}` in place of each invalid call's arguments, and each call gets
an error result without running. Of identical calls, same name and same arguments in any key order, the first is kept.
One transaction then stores the reply's messages as assistant rows, with the kept calls in the last one's `tool_calls`
(an empty row carries them when the reply said nothing), and stages each call in `memory.tool_calls`; this happens
before any tool runs. A call id the conversation already has is not run again: one that is `done` gets its stored
result, any other gets an `outcome_unknown` error. The other calls run, together unless one writes a path another
touches, and one transaction stores every result as a row with role `tool`, its `tool_call_id`, `tool_name` and the
result's JSON as content, in the order of the reply, and sets each staged call `done`. The next request is read from the
store again, so it carries both. A result over its tool's budget, or the largest results of a round over 200,000
characters, are saved under `LINA_HOME/tool-results` and the model reads a preview with the saved path. When the same
call, same tool and arguments, fails or gives the same result five times in a row, the turn ends with a plain reply that
says so, stored and streamed as its final answer. The final answer, a reply with no calls, completes the turn as above,
and the turn's usage is that of its last call. A turn that fails mid-round keeps its rows, but no
later request carries them, and its staged calls become `unknown`; the history shows the owner's messages and the
assistant rows with text of complete and interrupted turns, never a tool row.

`POST /api/lina/agents/{agent}/talk/stop` ends the agent's running turn, and every turn that waits behind it, as
`interrupted`; it answers 204 at once, whether or not a turn was running. The handler takes no lock and makes no
store call: it tells the turns of that agent, and each ends itself. A stopped turn is dropped where it waits, on the
model's stream, on a running tool or on a store statement, so a tool it was running ends with it. A connection
whose transaction did not end is closed and never used again, and the statement it left on the server is cancelled,
so the locks of that transaction go at once. A schedule's turn is a turn of the same conversation and ends the same
way. One transaction then ends the turn: its staged calls
become `unknown`, and each of them that may have had an effect gets a tool row with the `outcome_unknown` error, so
every later request tells the model that the call may have run. A staged call that only reads gets no row and so
leaves later requests. Rows the turn had already stored stay, and later requests carry them: the owner's message,
and each finished round with its calls and results. The text of a reply that was still streaming is not stored. The
turn's stream ends with `run.cancelled`, naming the last message of the turn that is stored, then `done`.

`read_file` resolves a relative path against the agent's `workdir`, never the core's own directory. It refuses,
with the reason and without reading, an environment file such as `.env`, a credential store under `LINA_HOME`
(and under each of its profiles), and a device file. What it does read has secrets masked before the model sees it.
A private key block is masked on every line it touches, whichever part of it a page holds.

### Messages that point

A message can point at one item of the work view or one report: `memory.messages.native` holds `ref` as `{kind:
item|report, id}`. A pointing message has no `turn_id`, so no model request includes it, and the history shows it
after the reply last stored when it was written. A card is an assistant row with empty content and a `ref` to an
item; the unique index `messages_one_card` (migration `0041_pointing_messages.sql`) allows one for each item in a
conversation. A pointing message is written with `source = 'core'` and uid `core:<agent>:<hex>`: `lina store gc`
collects only rows of source `agent`, and an agent rename moves only the `agent:`, `heart:` and `honcho:` uids, so
neither touches it, and it has no state.db that would keep it.

Two functions of `crates/lina-core/src/point.rs` write them. `card(conversation, item)` inserts the card once.
`report_save`, which the `report` tool calls, writes in one transaction the `reports.report` row, its
`reports.report_version` row, the pointing message, one `reports` event of kind `created` and one `talk` event. The
report rows carry the agent policy, so the core asks the function `reports.author` (same migration) who wrote a
report and reads it with that agent's rights; that is how it serves `GET /api/lina/reports/{id}`.

### One core for each store

At start `lina-core serve` takes the session-level advisory lock `hashtextextended('lina.core', 0)` on a connection
of its own, outside the pool. If another core holds it, the core exits with `another core holds this store`; when
that connection ends, the core exits too. A core that holds the lock then calls `memory.recover_turns()` (migration
`0036_core_recovery.sql`, replaced in `0040_core_tool_calls.sql`), which ends every turn left `queued` or `running` as
`interrupted` and sets every tool call left `staged` to `unknown`: those belong to a core that died, and their replies
died with it. An interrupted turn keeps the owner's message and every round it had finished, so the next request
carries them; a call left without a result is not in it. The function runs with the rights of the role that ran `migrate`,
which must bypass row-level security to see every agent's turns, as the store's superuser does.

Two Python paths leave these rows alone. `lina store gc` (`collect_unreferenced`) never collects a row that has a
turn, and a profile rename (`move_agent_rows`) moves the rows of the profile's transcript and leaves the rows of a
core turn with their agent row.

## Work repositories

A repository belongs to a work area and can hold the results of many goals. Git owns the files and
history. `work.repo` records the stable area ID, repository name and Git remote in `area_id`, `name`
and `forge_url`. Its primary key is `<area-id>/<name>`. A work area's display name can change without
changing that key. The SQLite work backend uses the same registry.

Set `work.forge` in the root `config.yaml`. The forge operator supplies the provisioning program.
For example, an installation with an internal SSH forge might use:

```yaml
work:
  forge:
    url: "ssh://git@forge.example:2222/results/{repo}.git"
    create_command: ["/opt/forge/bin/ensure-repo", "{repo}", "{url}"]
```

The command runs on the LINA host with separate arguments. `{repo}` expands to the canonical ID
and `{url}` to the Git remote. The program must return zero only when that exact bare repository
is ready, including when it already exists. It must be safe to repeat after an interruption between
provisioning and the database commit. A nonzero exit or the 60-second command timeout rolls back the
registration. Keep credentials out of the URL and the argument list. Git over SSH serves existing
repositories; the operator chooses how the provisioning program requests a new one.

For a disposable local forge, use `file:///absolute/path/to/forge/{repo}.git` as the URL and
`[git, init, --bare, "/absolute/path/to/forge/{repo}.git"]` as the command. A `file://` URL also
exercises Git's network protocol during local clone tests.

```sh
lina repo create A1/album
lina work edit T1 --repo A1/album
```

Use an existing area ID and a slug of 1–63 lowercase ASCII letters, digits, underscores or hyphens,
starting with a letter or digit. The agent tool `repo_create` (toolset `repo`, off by default so the system prompt stays
unchanged; enable it per profile) takes `{"repo":"A1/album"}` when the forge is configured. The CLI and tool both return the registered row as JSON. Repeating either call
returns the same row and remote. New tasks can take `--repo` on `lina work add`. `work.todo_repo`
links a task to at most one result repository. Existing tasks keep their IDs and have no link until
assigned. Use a work database copy when moving a registry and its assignments together.

### Cloning repositories with large media

Keep masters under directories such as `audio/`, `video/` and `design/`. Use Git partial clone
with sparse checkout so a working copy can read the top-level files immediately:

```sh
git clone --filter=blob:none --sparse "$forge_url" album
git -C album sparse-checkout add audio
```

The first command fetches the history, trees and blobs needed for the root checkout. The second
fetches `audio/` on demand. A full clone transfers the media. A blob filter alone also downloads
the files needed for a full checkout, even when they exceed a `blob:limit` threshold. For a repo
that already has large top-level files, start without a checkout and select paths explicitly:

```sh
git clone --filter=blob:none --no-checkout "$forge_url" album
git -C album sparse-checkout set --no-cone '/README.md'
git -C album checkout
```

Enable `uploadpack.allowFilter=true` on the forge. If `receive.maxInputSize` is set, allow enough
space for the **incoming pack**, including overhead and other objects in the push. The server needs
disk space for the full Git objects and their history. A filter-disabled server can fall back to
a full transfer. For an installation check, run `git rev-list --objects --all --missing=print`
in the initial clone and look for `?` followed by the large blob's object ID.

This uses the existing Git SSH transport without an additional storage service. Git LFS, including
its pure SSH transfer mode, needs a server-side LFS implementation to serve the objects. The opt-in
`tests/hermes_cli/test_work_repo_large_clone.py` comparison creates a registered bare repo, pushes
1 GB of synthetic audio, measures full and sparse partial clones, and verifies the bytes fetched on
demand. Run it with `HERMES_RUN_E2E=1 scripts/run_tests.sh --files tests/hermes_cli/test_work_repo_large_clone.py`.

On Git 2.53.0 over `file://`, a full clone of a README and a 1,000,000,000-byte random master took
19.26 s and stored 1,000,306,664 bytes under `.git/objects`. The sparse partial clone took 0.079 s,
stored 2,840 object bytes and checked out the 24-byte README. Adding `audio/` took 18.95 s and
restored the master with its original SHA-256. These are single-run local times.

### Files API

The dashboard's authenticated `/api/lina/files` API serves registered repositories.
Use `GET /areas`, then `GET /areas/{area}/repos`. `GET /inbox` lists registered
repositories whose slug is `inbox`, across areas. Each repository row includes
`area_id` and `name`. Use these as `{area}/{repo}` in the routes below.

| Method and repository route | Request | Result |
|---|---|---|
| `GET tree` | `path` (default root), optional `rev` | `commit` and immediate `entries` with `name` and `type`. An empty repository has a null commit. |
| `GET blob` | `path`, optional `rev` | Exact file bytes and the `X-Git-Commit` header. The server fetches the selected blob in full. |
| `GET preview` | `path`, `limit` (1–1,048,576 bytes) | Prefix of the file exported at HEAD and `X-Git-Commit`. A truncated response is `206` with `Content-Range` giving the full exported size. A complete response is `200`. |
| `GET history` | `path` | `commits` for that path, newest first, with `commit`, `author`, `date` and `subject`. |
| `GET diff` | `path`, `old`, `new` | Plain-text Git patch. Binary changes use Git's binary-file summary. |
| `POST save` | JSON `path`, `base`, `content`, optional `encoding` (`utf-8` or `base64`) | New `commit`, authored by the signed-in dashboard owner's configured display name. |
| `POST restore` | JSON `path`, `base`, `source` | New `commit` with the saved bytes and file mode from `source`. Its parent is `base`. |
| `GET context` | `path` | 파일과 연결된 `artifacts`(실행, 작업, 목표, 경로, 커밋, `kind`가 `draft` 또는 `final`), `runs`, `tasks`, `goals` ID 목록과 파일을 인용한 Brain 페이지(`brain`). |
| `POST artifacts/{id}` | JSON `path`, `commit` | Binds an existing result to a verified regular file at its recorded path. An identical retry returns the same `artifact`. A conflicting binding returns `409`. |

`GET context`의 `brain.pages`에는 조회할 수 있는 타임라인 인용이 줄마다 한 항목씩 담긴다.
각 항목의 `slug`, `title`, `path`는 Brain 페이지의 식별자, 제목, 파일 경로이고, `line`, `date`, `grade`는
인용 줄의 번호, 날짜, 신뢰 등급이다. 날짜가 없으면 `date`는 `null`이다. `commit`은 인용에 적힌 커밋 SHA이며 생략하면 `null`이다.
최신 날짜부터 나열하고 날짜가 없는 줄은 마지막에 둔다. 날짜가 같으면 `slug`, `line` 오름차순으로 정렬한다.
인용이 50개를 넘으면 앞의 50개와 `brain.truncated: true`를 반환한다.
PostgreSQL에서 조회했으나 인용이 없으면 `brain`은 `{"available": true, "pages": []}`이다.
작업 카탈로그가 SQLite이거나 Brain을 읽을 수 없으면 `{"available": false, "pages": []}`이다.

Use full commit IDs from the default branch for revisions. For a write, send the
last observed branch tip in `base`, or `null` for the first commit in an empty
repository. A stale base or a concurrent update returns `409`. Reload before saving
again. Git reads and writes use a bare partial clone and require filter support.

On POSIX hosts, preview uses the forge's `git-upload-archive` service and closes the
stream after the requested prefix. Git export attributes apply, so `export-ignore`
hides a file and `export-subst` may change its bytes and size. The route accepts
literal UTF-8 paths without archive wildcard syntax. An unavailable archive service
returns an error without requesting the full blob. Use `blob` for the exact bytes
at a specific commit.

For the reverse lookup, `GET /api/lina/files/artifacts?item={id}` accepts a run,
task or goal ID. Rows created by the Desk worker can have null `repo` and `commit`.
An explicit binding makes the same result available through the file's `context`
route. The owner accepts drafts through the existing work artifact workflow.

## Messages (`memory.messages`)

Every message is one row in `memory.messages`, the one copy every engine reads. `hermes_state_store.py`
and Honcho's `src/message_store.py` write it. Hermes connections log in as `lina_app` and set `lina.agent_id` to the
profile, so row-level security keeps each profile to its rows. Agents find the store through
`LINA_STORE_DSN` when it is set (a secret: it carries the password), else through `store/store.env`
(`127.0.0.1`, `LINA_STORE_PORT`, user `lina_app`).

| Column | What it holds |
| --- | --- |
| `message_id` | identity, the row's place in write order |
| `uid` | `agent:<profile>:<message uid>` for agent turns; external sources use their own prefix (#18). A later text version of the same Hermes message (see below) is `<uid>#<16 hex of its digest>` |
| `source` | `agent` for agent turns, `core` for the core's pointing messages (`messages` for external messages, #18) |
| `agent_id` | the profile; row-level security applies through it |
| `session_id`, `seq_in_session` | the Hermes session that first wrote the row and its row id there; for a row of a core turn, the conversation id and NULL |
| `conversation_id` | the conversation: from the identity registry for agent turns (#20, [memory-layer.md](memory-layer.md)), null until `lina-memory` resolves the turn; the core's conversation id for a row of a core turn; `messages:<platform>:<room_id>` for external messages |
| `author` | nullable author key: `<platform>:<author_id>` for external messages; NULL for agent rows (not a resolved person) |
| `speaker` | who said it (lina#324): `owner`, `agent`, `gateway`, `outside` or `unknown`, never guessed from the text; see "Speaker kinds" below |
| `speaker_ref` | which one: `agent:<profile>` for the agent, `tool:<name>` for a tool result, `<platform>:<user id>` for a gateway sender (`local:owner` on local surfaces), the `author` of an external message; NULL when the kind names no one |
| `grade` | how far it may be trusted (lina#440): `owner`, `agent` or `external`; see "Trust grades" below |
| `source_id` | where it comes from, as `memory_open` opens it: `msg:<base uid>` for a message, the cited rows for a heart row |
| `role`, `content`, `tool_name`, `tool_call_id`, `ts` | the message; `content` is plain text (the text parts of multimodal content, NUL removed) |
| `tool_calls` | the tool calls as `jsonb` |
| `observed_at` | when the row was written |
| `scope` | `agent` (also `agents`, `person` for later sources) |
| `native` | Hermes-only fields, below |
| `content_sha256`, `forgotten_at` | digest of `content`; set when a message is forgotten |
| `tsv` | generated `to_tsvector('simple', content)`; with the `pg_trgm` index on `content` it serves search |

`native` holds every Hermes per-message field that is not a column: `reasoning`, `reasoning_content`,
`reasoning_details`, `codex_reasoning_items`, `codex_message_items`, `api_content`, the exact `tool_calls`
text (Hermes compares it byte for byte, and `jsonb` reorders keys), the exact content when it is not plain
text (multimodal parts, NUL or lone surrogates; base64 where JSON cannot carry it), `message_uid`,
`platform_message_id`, `finish_reason`, `token_count`, `effect_disposition`, `observed`, `_compressed_summary`,
`absorbed_message_uids`, `tool_call_uids`, `tool_call_uid`, and `payload_sha256` (the version digest).
None of them is filtered or sorted on in Postgres, so none became a column.

### Honcho messages

Honcho stores its per-message fields in `ltm.message_meta`. Its `message_id` is both the
primary key and a foreign key to `memory.messages(message_id) ON DELETE CASCADE`;
Honcho's integer `Message.id` is that same value. Public nanoids remain unique, and queue,
embedding and conclusion citation references resolve against the metadata row. Reads obtain
content from the shared table; a metadata flush inserts or resolves the immutable shared row
on the same connection and transaction. Honcho cannot rewrite that text.

For Honcho-origin messages, `uid` is `honcho:<workspace>:<public_id>`, `source` defaults to
`agent`, and `agent_id` defaults to the workspace name. Trusted internal ingestion may supply
`uid`, `source` and `agent_id` in `internal_metadata`; ordinary API metadata does not grant
access to another agent's identity. Existing UIDs must match both content digest and agent.
The one-to-one metadata primary key means a cloned Honcho placement gets a new shared row
and UID, rather than reusing the original placement's integer identity.

Revision `l13_message_split` migrates existing Honcho text after the store migrations. It
matches existing shared rows by UID or digest/session/time within the agent boundary,
preserves public IDs, and remaps integer references. Its parent `l19_vec_embeddings` has
already moved vectors to `vec.embeddings`; the split preserves their owner IDs. The upgrade's pre-split physical backup and
pinned Honcho image remain the restoration path described below.

Shared message IDs are identities, not chronological positions. Honcho history, token windows,
queue batches and clone cutoffs use `seq_in_session`. ID-valued API and summary boundaries
resolve to that message's session position before comparison. The split remaps both persisted
short and long summary boundary IDs in the same transaction; context starts after the summarized
message, and a late summary cannot overwrite a chronologically newer one.

Deleting shared text cascades to its Honcho metadata and dependent references. Deleting
Honcho metadata does not delete shared text. Direct `document_sources` edges for the deleted
public message ID are detached; document-to-document reasoning edges are not reinterpreted.

A row is never changed after it is written, except `conversation_id`, filled once while it is null (found by base
uid through the partial index `messages_unfilled_base`, which holds only rows still waiting for it), and `speaker`,
filled once from `unknown` when lina-memory decides the turn (below). Hermes writes one message several times: compaction keeps the
archived copy and inserts a live one, a compression child carries the tail of its parent, a prune keeps the
original beside a shortened copy. Copies with the same text share one row; a copy whose text differs gets its
own version row. Deleting a session deletes its `transcript_rows`, never the text: `lina store gc` (also run by the
state.db auto-maintenance) deletes agent-turn rows (`source = 'agent'`, no `turn_id`) no transcript row of the profile points at
and no Honcho metadata row holds once nobody wrote or re-used them for `sessions.message_text_grace_days` (30, at least 2), counting references by
`text_uid`, not by session, and leaving `forgotten_at` rows to the forget path. Only agent turns are collected by
transcript references: a state.db holds only the rows it wrote, so other sources (external messages, #18) keep their
own lifecycle (the forget path, a later collection of their own). `hermes backup` ZIPs and quick snapshots carry the rows their
`state.db` references as `memory-messages.jsonl` (uid, content, content_sha256, ...); restoring one puts missing
rows back (checked against content_sha256) before the restored `state.db` is used.

Both state.db `transcript_rows` (by `text_uid`) and Honcho `ltm.message_meta` (by `message_id`)
may hold a text row. The collection DELETE checks Honcho's hold again at deletion time,
including Honcho-origin rows whose workspace equals a profile and agent rows reused by Honcho.
Profile rename changes the agent and UID prefix of the transcript's rows in place, preserving `message_id` and Honcho's
reference; profile deletion removes local placements, not shared text. Backup restore inserts
missing text and refuses a conflicting UID payload rather than replacing an existing shared row.

Deleting a profile records `memory.agents.deleted_at` in the store owner's transaction.
`lina store gc` also collects that agent's `memory.messages` rows, but only when the deletion
time is **strictly older** than the grace period. Old message timestamps do not shorten this
window: deleting a profile with years of history still preserves its text for the full period.
At the exact boundary its rows remain. Agents with no recorded deletion are never selected
by this sweep; live profiles continue to use the transcript, LCM-X and Honcho reference checks
above. Other schemas keep their existing deletion/cascade rules.

The setting is `sessions.message_text_grace_days` in `config.yaml`, default **30 days**, with
the existing minimum of 2 days. `lina store gc --older-than-days 45` overrides it for that
invocation, for both live-profile orphan text and deleted-profile text. For example:

```yaml
sessions:
  message_text_grace_days: 30
```

Creating or renaming to the same profile name again, importing its profile archive, or restoring its
`state.db` from a backup clears the deletion timestamp. Successful recovery also clears the
filesystem tombstone. Recovery and collection lock the same agent row, so collection cannot
remove text while it is being restored; a failed recovery rolls back the lifecycle change.
The `lina_app` and `honcho` roles cannot change this owner-managed lifecycle table.
Apply migration `0015_agent_deleted_at.sql` with `lina store upgrade` before using these
operations on an existing store. Profiles deleted before this migration have no known deletion
time and are retained; the collector does not infer one from message age or missing directories.

### External messages

Configure `memory.external_messages.spool` in the LINA root's `config.yaml` to the collector's
`spool/events.jsonl`. The default is empty: ingestion does nothing and the CLI says so. This is a host job,
not a profile job. Kakao, Discord, LINE, iMessage, [mail and Slack](sources.md) share the spool; mail and Slack each require an explicit opt-in.

```sh
lina memory external-messages ingest
lina memory external-messages ingest --spool /path/to/synthetic/events.jsonl
```

The existing gateway cron ticker checks every five minutes, once outside its profile loop. A host lock and
persisted size/mtime signature avoid duplicate work across gateway processes and unchanged spools. Collection
completion is observed through appended complete lines, not a collector hook; the collector itself is unchanged.
Neither this job nor its CLI reads the collector's derived SQLite database or writes in its directory; only
`lina store reembed --from-index` reads that index, read-only ("Importing the collector's vectors" below).

The job opens the spool read-only under a shared `flock`, verifies SHA256 of the consumed byte prefix, and
parses only new newline-terminated events. An incomplete tail waits for the next invocation. A truncated or
rewritten consumed prefix stops ingestion with an error; do not reset the cursor to hide a replaced spool.
Prefix verification necessarily reads old bytes, but never re-parses old events. Each batch of 100 lines commits
message versions, current heads and its byte-offset/hash cursor in one owner transaction. A failed batch rolls
back together; earlier committed batches stay valid and a restart resumes after them. The transaction advisory
lock serializes writers even when separate configured paths contain the same global collector uid.

Rows use `source = 'messages'`, `uid = 'messages:<collector uid>'`, NULL `agent_id`, `scope = 'agents'`, and
`role = 'user'`. `content` is force-redacted by LINA before storage and `content_sha256` hashes that stored text.
Only the listed platform/account/room/native-id/author/reply/thread/edit/delete/ingest-path/attachment metadata
and `event_id` survive in `native` (plus the version digest); metadata strings are redacted too. `raw`,
observations and the collector's `sync_checkpoint` are not persisted. Common fields are author → `author`,
channel → `conversation_id`, scope → `scope`, ref → `uid`, forget → `forgotten_at`.

An existing message never changes. A different sanitized payload, edit/delete mark or metadata writes
`messages:<collector uid>#<first 16 hex of SHA256>`; the first payload keeps the unsuffixed uid. The digest
excludes `event_id`, so identical re-collection writes no message row. `memory.external_message_heads` is the
mutable owner-only projection of which version is current: later spool order wins, except an `archive` head
beats a later `live` observation. Distinct losing versions remain available by their own refs. An identical old
version can become current again without reinserting or changing it. A delete mark is another version, not a
physical delete or a forget operation. Cursor/head tables are not accessible to `lina_app`; a future reader
that needs current-only semantics must use this ordering rule rather than assume the greatest message_id wins.
Transcript garbage collection considers only `source = 'agent'`, never these owner-level rows.

### Speaker kinds

Migration `0013_speaker.sql` gives every row a speaker kind, and every writer keeps it: a row inserted without one
(Honcho, external messages, the heart journal, an agent without lina-memory) gets the kind its stored fields decide
(`memory.speaker_by_rule`, a `BEFORE INSERT` trigger), and the same rule backfilled the rows the store held before:

| Stored fields | `speaker` | `speaker_ref` |
| --- | --- | --- |
| `source = 'messages'` (an external message) | `outside` | its `author` |
| `source = 'heart'` (a journal row) | `agent` | `agent:<agent_id>` |
| `role = 'assistant'` | `agent` | `agent:<agent_id>` |
| `role = 'tool'` | `outside` | `tool:<tool_name>` |
| `role = 'user'` with `native._compressed_summary` (the compressor's own row) | `agent` | `agent:<agent_id>` |
| anything else, every other user turn included | `unknown` | NULL |

A user turn's kind is not in its stored fields (its route is not stored), so it is `unknown` until lina-memory
decides it when the turn finishes, from the policy table's route ([memory-layer.md](memory-layer.md)):
`MessageStore.set_speakers` changes `unknown` to the route's kind on the turn's rows and never changes a decided kind.
A backfilled user turn stays `unknown`; it is never taken for the owner.

`lina store owner-backfill` decides those old user turns once, by the rule `lina heart` used before rows had a
kind: a user turn (`source = 'agent'`) whose session's source in the profile's `state.db` is listed in
`heart.owner_sources` (config.yaml; default `telegram`, `desktop`, `tui`, `webui`, `imsg_mac`, `cli`) and whose text,
after a gateway origin header, starts with no machine prefix (`hermes_cli/heart/evidence.py`) becomes `owner`, with
`speaker_ref` NULL (the sender's handle was never stored). A session `state.db` no longer holds leaves its turns
`unknown`. It walks every profile, changes only `unknown` rows, so a second run changes nothing, and without
`--apply` prints per-profile counts and changes nothing. `heart.owner_sources` is read by this command only.

Derived items keep the kinds of their sources: `memory.message_source_speakers` gives a heart journal row's
`source_speakers` (the distinct, sorted kinds of the uids it cites; a cited row that is gone counts as `unknown`), and
`ctx.summary_speakers` an LCM-X summary's (of every message under it, through every condensed level). Both are views
over the stored kinds, so a kind filled later shows at once. Messages LINA writes to Honcho carry `lina_speaker` in
their metadata.

### Trust grades

Migration `0018_grade.sql` (lina#440, design lina#439 section 1) gives every row a `grade` and a `source_id`. The
speaker says who said an item; the grade says how far it may be trusted. Every writer gets them from one `BEFORE
INSERT OR UPDATE` trigger (`memory.messages_trust_grade`, named to fire after the speaker rule), so no writer can
leave them empty, and the same rule backfilled the rows the store held before:

| Row | `grade` |
| --- | --- |
| speaker `owner` | `owner` |
| speaker `agent` or `gateway` (the gateway is part of the system) | `agent` |
| speaker `outside` or `unknown` | `external` (the least trusted wins) |
| the compressor's own summary row (`native._compressed_summary`) | `external`: it restates sources it does not name |
| a heart journal row | the lowest grade of the rows it cites (a cited row that is gone, unreadable or of unknown speaker is `external`); `agent` when it cites none |

A writer may set a lower grade than the rule's, never a higher one, and an `external` row never moves up; a user
turn's grade follows its speaker when `MessageStore.set_speakers` fills it. A heart journal row whose evidence is
known to be from outside (it cites a row of a decided speaker that is `external`, and none of grade `owner` or
`agent`) is refused with a check violation: only owner or agent items change an agent's preferences or voice.
Evidence of unknown speaker is graded, not refused, because an imported trial line cites imported turns no rule can
decide.

Derived items take the lowest grade of their sources: `memory.message_parts.grade` is generated from the note's
speaker and whose words it quotes, and `ctx.summary_grades` gives an LCM-X summary's `grade` and `source_ids`
(`msg:<uid>` of every message under it, through every condensed level; a source the store does not hold is
`external`). `brain.timeline` and `brain.atoms` keep the same three values (0014). Messages LINA writes to Honcho
carry `lina_grade` in their metadata; Honcho's conclusions live in Honcho's own schema and carry no grade, so they
are read as `external`.

### Gateway notes (`memory.message_parts`)

A note the gateway puts in front of an inbound message (an image reading, a voice, audio, video or document note, a
reply quote, a shared room's sender label and channel context;
`gateway/inbound_notes.py`) is a row of `memory.message_parts`, not text of the owner's message: the user row's
`content` is the owner's words, and the model's text with the notes stays in `native.api_content`, so a replay sends
the same bytes. The notes reach the store in the user row's display metadata (`gateway_notes`), which
`put_row_text` writes as parts and drops from what state.db keeps.

| Column | What it holds |
| --- | --- |
| `message_id` | the owner's message (`ON DELETE CASCADE`: the notes go with it) |
| `ordinal` | the order the gateway added them, innermost first |
| `agent_id` | the profile; row-level security (`lina_agent_rows`) applies through it |
| `kind` | `reply_quote`, `image_reading`, `voice_note`, `audio_note`, `video_note`, `document_note`, `trigger_note`, `sender_label`, `channel_context` |
| `speaker` | `gateway` |
| `quoted_speaker`, `quoted_ref` | whose words the note quotes or reads out (a reply quote of the agent's message: `agent`; an image reading: `agent`, its model's reading; channel context: `outside`) and the quoted message's platform id; NULL when it quotes nobody |
| `content`, `tsv` | the note's text and its `simple` tsvector (with a `pg_trgm` index, as on `memory.messages`) |

### Identity links (`memory.identity_links`)

A handle (`source`, `key` of an identity key of kind person: `gateway_user`, `messenger_author`, `local_user`,
`honcho_peer`) joins a person only through a link: `confirmed` (the owner said so), `candidate` (kept with its
`evidence`, joins nothing) or `undone` (kept with the owner's sentence that undid it); a handle is confirmed to one
person at most (`identity_links_one_person`). Every external message's author is a person of the registry under its
own `messenger_author` handle (registered by the migration for the authors already stored, and by lina-memory the
first time a later one is named). Like the other registry tables it has no `agent_id` column. The rules are in
[memory-layer.md](memory-layer.md).

### Heart journal rows

`lina heart write` keeps each journal entry as one row (`hermes_cli/heart/rows.py`), written through
`MessageStore.import_texts`, so a second write of the same entry keeps the row already there:

| Column | What it holds |
| --- | --- |
| `uid` | `heart:<profile>:<16 hex>`: the first 16 hex of the SHA-256 of the entry's canonical JSON (an imported trial line: the line itself), so the same entry always has the same uid |
| `source`, `scope` | `heart`, `agent` |
| `agent_id` | the profile; row-level security (`lina_agent_rows`) makes the row readable and writable by its agent only |
| `session_id`, `role`, `conversation_id` | NULL: an entry belongs to no session |
| `content` | the one-line conclusion `lina heart write` prints: `[Journal] <event> \| reaction <feeling> <note> \| evidence <uids> \| strength <n>` |
| `ts` | the entry's time |
| `native` | `ts` (the exact string self-note citations name), `event`, `feeling`, `note`, `strength`, `via` (`turn` or `review`), `evidence` (the `memory.messages` uids it cites), `pref` when given (`target`, `kind`, `dir`, `route`), `unmapped_evidence` for an imported line whose cited LCM rows did not move, and `payload_sha256` |

`--messages` takes `memory.messages` uids of the agent's own unforgotten turns (`source = 'agent'`).
Each cited agent speaker must have this profile's `agent:<profile>` ref. An outside user turn, including a bot
relay, is also refused, even alongside an owner turn. An entry with no `pref`, or with route
`reaction`, must cite at least one owner message (a row whose stored `speaker` is `owner`, lina#324); `outcome` and
`exposure` entries need not. `lina heart list`,
`review-input` and the self-note check read these rows; `lina heart candidates` reads the placements in
`transcript_rows` and their text here, leaving out forgotten rows. `review-input` includes the same day's
owner messages and replies alongside the journal. `SOUL.self.md` and `heart/changes.jsonl`
stay files in the profile.

`lina heart import --from <hermes home or profile dir> [--dry-run]` (and `lina migrate memory`, after the LCM
rows have moved) carries a trial agent's heart: `SOUL.self.md` and `heart/{preferences.json,changes.jsonl,
temperament-seed.json,quiz,self-backups}` are copied unchanged (files `0600`, directories `0700`; a file that
is already there and differs is skipped and listed), and each `heart/journal.jsonl` line becomes a row. The trial
cites LCM `store_id`s; each maps to `ctx.lcm_messages.text_uid` of the moved row, and one with no moved row is
listed while its entry is kept. Every line is a row or listed as unreadable.

### Personal documents

A document is personal for a job when the owner says so (`mark_personal`, [memory-layer.md](memory-layer.md#personal-documents))
or when its folder, or a folder above it, holds the marker file `.lina-personal`. A job is the session that started it
and every compaction child that continued it. Migration `0023_personal_documents.sql` keeps:

| Table | Holds |
| --- | --- |
| `memory.personal_job_sessions` | `session_id` -> `job_id` (a compaction child joins its parent's job in the transaction that publishes it, before its rows) |
| `memory.personal_marks` | `job_id`, `path`, `how` (`owner` or `folder`), `marked_at` |
| `memory.personal_job_events` | the job's run record: `work_folder` (folders made, per `device`), `cleaned` (`deleted` file count, `outcome`), `refused` (`tool`, `destination`, `why`); never document text |

All three carry `agent_id`, so row-level security keeps each agent to its own rows. `lina_app` cannot update a mark
and can only append to the run record.

`MessageStore.put_text`, the one write path of message text (transcripts, LCM-X's copies), and `put_parts` (gateway
notes) mask ID and account numbers in every text field of a row whose session's job carries a mark: Korean resident
and foreign registration numbers, driver's licence and passport numbers, card numbers (Luhn-checked) and bank account
numbers keep their last four characters (`900101-1234567` -> `******-***4567`). The rules are fixed code in
`hermes_state_personal_numbers.py`; dates, amounts, phone numbers and millisecond timestamps are not matched. The job is
looked up only for a text that has such a number, so other rows cost no query. JSON-backed fields (structured
content, tool call arguments and results, reasoning items) are masked by their decoded strings, so a label that
`json.dumps` escapes (`계좌번호`) is still read, and are serialized again with their shape kept. The unmasked value is
written neither to `memory.messages` nor to `transcript_rows` (whose `content_digest` is taken from the stored text);
the model still reads the live turn as it was.

Derived files of a marked document go under the job's folders on the device that made them, both made through
`agent/personal_work.py` only: `<home>/personal-work/<job>/` and `<temp dir>/lina-personal-<job>/`. When the job
ends (lina-memory's session end, or the end of a `job_folders` block by success, failure or cancel) exactly those two
folders are deleted, never a pattern over their parent, and the count deleted goes to the run record. `read_file`'s
extractor makes its temp copies of a personal document in the job's temp folder and never sends it, or any file in
the job's two folders, to hosted OCR.

### What stays in each profile's `state.db`

`state.db` keeps operational state only: sessions, locks, gateway routing, workers, usage, and
`transcript_rows`, which says where each message sits and holds no text: session, row id, role, tool call
id and name, timestamp, active/compacted/rewound, display order and identity, display metadata (attachments,
reactions, delivery markers), the message and tool-call uids, and `text_uid` pointing at the row in
`memory.messages`. The flags Hermes filters on in its transcript queries (`active`, `compacted`,
`display_order`, `display_identity`, `role`, `message_uid`, `platform_message_id`) are columns there, not in
`memory.messages`, because they belong to one copy, not to the message. `content_digest` and
`tool_call_count` let those queries test content equality and count tool calls without fetching text.
The SQLite full-text indexes are gone. A `state.db` from before (schema version below 33) keeps its old
`messages` table untouched; moving that data in is #24.

A state.db write that adds text writes it to Postgres first, in a transaction that commits just before
SQLite's; a rollback or retry of the SQLite write rolls it back too. A crash between the two commits
leaves a text row nothing points at, never a placement row without text.

### Splitting legacy persona files

Preview the split before starting the destination profiles. Supply one read-only UTF-8 file per
home and use `default` for the installation's root profile.

```sh
lina migrate persona --home /path/to/new-install \
  --source default=/path/to/copies/root.md \
  --source profile-1=/path/to/copies/first.md \
  --source profile-2=/path/to/copies/second.md
```

The default dry run prints a JSON summary and one ledger row per source unit. Blank lines separate
paragraphs. A top-level `- ` starts a list item with its continuation lines and indented sublists.
Lists, headings, and blank lines inside a fenced code block stay with the unit that opens it.
Headings stay with retained content. Comparison collapses whitespace. A unit shared by at least
three homes and at least two thirds of the input homes moves to the common file. Partly shared
units stay in each persona. The ledger flags near matches to single-home units at a `difflib`
ratio of 0.90 or above, taking the larger ratio of the two directions.

Add `--apply` to write `SOUL.common.md`, the remaining `SOUL.md`, and `persona-ledger.jsonl`
in each destination home. `SOUL.common.md` contains that home's common units in source order,
under the headings that most homes share, so the file is byte-identical across homes with the
same common units. A home's leading level-1 title (when deeper sections follow it) names the
home and stays in its persona. A unit under any other heading that cannot travel (one that only
this home has) stays in the persona with that heading, because the heading changes what the unit
says. The stable prompt loads the common file before `SOUL.md` and
`SOUL.overlay.md`. Both persona files travel with the profile when it is cloned, renamed,
or exported and imported. Source files must be outside the destination. An identical rerun is safe.
An existing destination persona can be split if its bytes still match its source. Conflicting
destination files stop the apply before any persona is written.

By default all units are retained. To approve a drop, pass `--drop FILE` with one
`<normalized-sha256>:<reason>` per line, using the digest from the preview. Approval covers each
occurrence of that normalized unit. Each dropped occurrence carries the reason in its ledger row.

### Copying legacy memory into a new agent

```sh
LINA_HOME=/path/to/new-lina HERMES_HOME=/path/to/new-lina \
  lina migrate memory --from /path/to/old-home --source-profile alpha --as alpha-copy \
  --work-dir /path/to/migration-copy --honcho-dump /path/to/honcho.dump \
  --spool /path/to/spool --work-db /path/to/work.db
```

`--source-profile` selects the old profile; global `--profile` still selects the profile running LINA.
The destination is the running LINA root's `profiles/<new name>`, with an independent agent identity.
`--home` defaults to that root; an explicitly different root is refused before copying or writing. Run the
command from the new agent's destination installation, whose store must already be installed and reachable.
Global `--profile` may select a runtime profile within that root; it does not change the source selection.
The command uses SQLite's online backup API, never opens an original
database for writing, and reads only retained snapshots after the copy step. It copies skills, persona
and memory files; credentials are excluded and config is limited to non-secret memory settings.
A symlink inside `skills/`, `memories/`, `memory/` or `personas/` (such as a shared skill linked into a
named profile) is skipped, not followed: its target is neither read nor checked, nothing behind it is
copied, and the report lists it under `skipped_symlinks` as a path relative to the profile. A symlinked
profile directory, `state.db`, `lcm.db`, one of those four directories itself or a named file such as
`SOUL.md` still refuses the profile.
Each database snapshot is consistent on its own, not a common snapshot instant across databases.

The copied Honcho input is a pre-split logical `pg_dump` archive, not a physical store backup. The selected
profile's `honcho.json` supplies its host (`hermes` for default, `hermes_<profile>` for a named profile):
workspace, AI peer, person peer and observation mode. A shared workspace is not imported wholesale. The
migration selects the profile's recall-visible observer/target collections and sessions containing its AI
peer, maps that AI peer to the new agent, and reports excluded other-agent and other-workspace rows.
References from selected rows also retain their necessary session, peer, collection, document or message
ancestors, listed as `dependencies`. This follows references outward; it does not import the ancestor's
unrelated session participants, messages or private recall siblings.
Source transport URLs and keys are not published into the new home; its Honcho config points to the
destination store's local Honcho port.

The new agent's config also carries who its owner is and where its tools run. The source host's `userPeerAliases`
and `pinUserPeer` are copied, and each `--owner-id ID` (repeatable, needs `--honcho-dump`) adds the owner's runtime
id on a platform the agent is reached by (a messenger user id, `uid-<n>` for the CLI, `api` for the API server) as
an alias to `peerName`. Honcho imports the owner's `MEMORY.md`/`USER.md`/`SOUL.md` only into a session whose peer is
`peerName`, so without an alias every messenger session logs `is not the declared owner` and skips them, and any
other id still skips. An `--owner-id` the source aliases to another peer is refused. The config sets
`terminal.cwd` to the agent's own profile directory, `terminal.home_mode: profile` with `<profile>/home` created, and
`terminal.auto_source_bashrc: false`, so the copy's terminal does not start in the host user's home or source that
user's shell profile (lina#706). Only the new agent's files are written; the source profile is never changed. A
multiplexed gateway applies `terminal.cwd` and `terminal.home_mode` per profile (lina#715); what `HOME` alone does
not separate is in [test-copy.md](test-copy.md#9-what-a-copy-cannot-do-yet).

Several source profiles may share one Honcho workspace. Each destination agent receives deterministic
21-character text IDs derived from its name and the source identity; scoped session and ordinary peer names
are preserved. Integer IDs use each destination table's own identity sequence, allocated in source timestamp
order with source ID as the tie-break. The receipt retains these allocated IDs for exact replay, alongside
original IDs and explicit source UIDs. Migrated history lands with IDs after existing destination rows;
the intended first use is a fresh agent store (lina#41), since ID order is not cross-import timestamp order.
Pre-existing rows are never rekeyed. Foreign keys,
citations and typed JSON identity fields use those maps, so importing a second profile cannot link it to the
first agent's rows. Existing matching destination-agent text may still be reused after content verification.

The archive is restored into a disposable database and upgraded with Honcho's actual Alembic chain in
the installed store's Honcho image. No separate Python environment or `--honcho-python` is needed;
that option is only an explicit interpreter override. The API and deriver are never started. Existing
unrelated destination workspaces remain intact. Legacy vectors, including 1536-wide ones, are explicitly
left for `lina store reembed`; migration never calls an embedding endpoint.

With the destination store running and the memory imported, run `lina store owner-backfill`, review each
migrated agent's counts, then run `lina store owner-backfill --apply`. Follow the
[per-agent count and recall checks](test-copy.md#backfill-the-owner-speaker) before running `scripts/agent_acceptance.py`.

Search over the migrated memory is therefore partial until `lina store reembed` finishes: Honcho's searches and
the vector leg of `memory_search` only reach rows that have a vector of the configured model. While the agent's
Honcho workspace has conclusions without one, `honcho_search` (its `partial` field) and the recall prefetch say
`N conclusions are not embedded yet; search is partial ...` instead of a bare empty answer, and `lina doctor` lists
the pending conclusions per Honcho workspace under Memory Vectors. After the migration, in this order:

```sh
# 1. the embedding: section in the new home's config.yaml ("Configuration" below), and its key in .env
lina store reembed --source memory   # 2. the copied Honcho conclusions (and LCM summaries)
lina store reembed --source agent    # 3. the copied agent turns
```

The copied `lcm.db` is imported through LCM-X's existing `PgConnection` route after agent messages and before
Honcho. Host text is matched by session, role, observed time (or legacy timestamp), content digest and
`MessageStore.text_uids_with_digest`; unmatched text uses the same shared writer. The copied work ledger imports the selected profile's
records and relations, renaming its owner to the new agent. Required area/project/goal/run/to-do ancestors
and referenced parent events retain their original owners and are listed separately. This includes a
to-do's closing run and both endpoints of its run relations. The destination work store keeps one migration
profile-to-agent map: an all-profile run registers every name before importing; a single run registers only
its arbitrary `--as` name and refuses a conflicting remap. Mapped owners apply equally to selected rows
and ancestors; unmapped owners remain unchanged. A later owner import promotes only previously receipted
foreign ancestors whose source and stored content still match, in the same work transaction. Other existing
rows are never promoted. Profiles commit separately; an interrupted batch resumes by matching completed
profiles on an identical retry. Counts and manifests compare only the selected subset, not unrelated rows.

The command prints JSON and writes the same result to `--work-dir/migration-report.json`. It includes copy
receipts, per-source accounting and bidirectional manifests, actual duplicate queries, and reference checks.
Agent manifests hash the full immutable text payload, including tool/API fields, not just visible content.
Large agent imports keep hash-only manifests in JSONL sidecars beside the destination state database and
include their paths, counts and file SHA256 values in the report; text is read and verified in bounded batches.
Raw native identities can legitimately have several immutable versions; the report discloses them separately
from duplicate version identities. `ok` means the included migration checks passed; `complete` requires every
step to be counted and ok, including explicit absence and deferred-vector accounting. It does not mean an
embedding endpoint was called. An accounting mismatch exits nonzero.

The copied persona, notes, skills and summaries still say where work status lived on the old machine (its kanban
board, the `hermes kanban` wrapper, `session-queue`, ssh to its hosts), and are copied unchanged. The migration
writes one file of its own instead, `SOUL.overlay.md` in the new agent's profile, loaded into the system prompt right
after `SOUL.md` on every channel: the agent's work record is `lina work` (named by the absolute path of this
install's own `lina`), the old board, `hermes kanban`, `session-queue` and each `--old-host` belong to the previous
machine, and this replaces the copied status lines (lina#719). It is rewritten on every run and, like `SOUL.md`, a
file-tool write to it needs approval. The report's `overlay` names the file, the `lina` it names and the hosts, and
`census` counts, read-only, per class (`old_work_command`, `ssh_to_old_host`, `old_host_name`, `old_path`) the
copied files with a hit, the hits and the files with the most hits. With `terminal.home_mode: profile` the copy's
terminal also puts this install's own launcher directory first on `PATH`, after the login shell's profile ran, so
`lina` and `hermes` resolve to this install even when the host user's profile puts another `lina` or an old wrapper
first; profiles with another `home_mode` keep their `PATH` order.

Repeating the same command verifies and reuses the same snapshots rather than capturing new source data;
it inserts nothing and fails if copied destination messages were lost or changed. Use a new work directory
to capture new source data. External ingestion keeps its cursor in the destination store under the original
spool path, so subsequent live ingestion continues from the copied prefix. If that cursor has advanced,
migration verifies the copy against the original spool's committed prefix and checks every copied message
version without moving the cursor or changing live heads. Later versions are not part of the copied subset.
A changed prefix is rejected; an unavailable original spool cannot prove an advanced cursor's byte prefix.
Honcho reruns verify the imported durable subset rather than demanding that the whole live workspace
remain frozen. Queue consumption and retries are accounted for from the original dump receipt, with
current queue counts reported separately; reruns never recreate consumed jobs. New live rows are outside
the copied subset, while missing imported identities or changed durable content still fail verification.

After checking one profile, `--all-source-profiles --as copied` processes profiles sequentially as
`copied-default`, `copied-alpha`, and so on, retaining each profile's report under the work directory.

### Copying legacy cron jobs

```sh
lina migrate cron --from /path/to/old-home --source-profile alpha --as alpha-copy --work-dir /path/to/migration-copy
```

Run it after `migrate memory`, into the same agent. It reads the old profile's `cron/jobs.json` once into
`--work-dir/cron-snapshot/` (sha256 receipt, symlinks refused; the original is never written) and imports
the copy into the agent's job store. Every job keeps its old id and lands paused (`paused_reason: migrated
copy`) whatever its old state. `deliver` becomes `local`; the old `deliver`, `failure_deliver`, `origin` and
`interpreter` are not carried and are kept as text in the job's `notes`, so a copied chat id is never live.
A rerun finds the ids already present and changes nothing, including edits made to the copy since. The JSON
report (also `--work-dir/cron-migration-report.json`) lists per job its kind, schedule, old `deliver`,
whether its script and workdir resolve in the new home, and what was left out. Scripts travel with the
jobs: each script a job names (`script`, `monitor_script`) is read from the old profile's `scripts/` into
the snapshot (sha256 receipt, symlinks refused) and copied into the agent's `scripts/`, never run; the
report says per job whether it was `copied`, `already_present`, `missing` in the old profile, `refused`,
or `kept_existing` (a different file is already there and is not overwritten). Credentials do not
travel: a script's keys and environment are set up in the new agent by hand. Check each job with
`lina -p alpha-copy cron run <id> --dry-run` before resuming it.

### Migration identity and reference inventory

This inventory follows `services/honcho/src/models.py`, its typed payload consumers, and all 33 Alembic
revisions from `a1b2c3d4e5f6` through `l13_message_split` (whose parent is `l19_vec_embeddings`, not l12).
The identity-changing steps are `d429de0e5338` (peer paradigm/text PKs), `917195d9b5e9` (embedding IDs),
`ec8f94139b02` (queue message/workspace columns), `f1a2b3c4d5e6` (legacy source arrays),
`a7c3e9f1b2d4` (DDL-only normalized document edges), `c4d8e2f6a1b3` (citations), l19 (vector owner IDs)
and l13 (shared text IDs). Other revisions preserve these identities while changing indexes, scoped names,
configuration, counters, tombstones or constraints. The archive is upgraded through that ancestry before
selection; counts describe the upgraded retained graph, not obsolete pre-upgrade tables.

| Id-bearing columns | Destination identity | References and preserved distinctions |
| --- | --- | --- |
| `workspaces.id`, `peers.id`, `sessions.id`, `collections.id` | Deterministic 21-character agent/source IDs | Workspace FKs use `name`, not workspace ID. Queue `session_id` uses the session PK; other session fields use scoped names. Documents refer to collection observer/observed/workspace names, not collection ID. |
| `documents.id` | Deterministic text ID | `document_sources.derived_id`, citation `conclusion_id`, `copied_from`, legacy source arrays and observation-deletion resource/key. |
| `message_meta.public_id` | Deterministic text ID | Embedding `message_id`, citation `message_id`, polymorphic source edges/arrays, summary `message_public_id`, queue `payload.message_public_id`. These are not shared bigint IDs. |
| `memory.messages.message_id`, `message_meta.message_id` | Validated existing text reuse or destination `memory.messages` identity allocation | Queue `message_id`, legacy queue payload integer, both summary integer boundaries, nested document metadata `message_ids`. Receipt retains original pre-l13 integer/public ID and staging-to-destination map. |
| `documents.vec_id` | Destination documents identity sequence; receipt map | `vec.embeddings(kind='document',item_id)` after reembedding; old vectors are deferred. |
| `message_embeddings.id` | Destination embedding identity sequence; receipt map | `vec.embeddings(kind='message',item_id)` for Honcho chunks; its own `message_id` is a text public ID. |
| `queue.id` | Destination queue identity sequence; receipt map | Worker job identity, not message identity. Consumed jobs are not recreated on replay. |
| `session_peers` composite PK | Workspace and selected-AI name mapping | Preserve session name and ordinary peer name; composite name FKs remain within the destination workspace. |
| `document_sources` composite PK | Mapped document/public endpoints | Source may be a document or message public ID. An edge whose source is neither any more (the conclusion outlived its message) is dropped and counted as `source_gone` in `counts.document_sources.excluded` and `excluded`; the conclusion is kept. Keep edge position. |
| `conclusion_source_messages` composite PK | Mapped document and public-message endpoints | Both endpoints are text identities; preserve citation position. |
| `active_queue_sessions.id`, `webhook_endpoints.id` | Excluded from selected imports | Worker leases and webhook endpoints are not migrated memory; zero retained counts do not mean their source tables were empty. |
| Shared text `uid`, registry identities | Destination-qualified Honcho UID or verified existing UID; registry alias resolution | Top-level message metadata UID/agent bindings follow chosen text. Registry IDs are not Honcho nanoids. |

Typed JSON references include both short/long summary boundaries; nested integer `message_ids`; all three
legacy document arrays (`source_ids` column, metadata `source_ids`, metadata `premise_ids`); and document-only
`copied_from`. Valid legacy IDs enter dependency closure before remapping, even in lower-precedence arrays.
Malformed elements, prose `premises`/`sources`, arbitrary nested metadata and URLs are not rewritten.
The reconciler has not necessarily drained legacy arrays: a7c3 is DDL-only.
Cycles (including self-loops) across normalized and retained legacy document references are refused before destination publication; shared-ancestor DAGs remain valid.

Queue payloads distinguish integer message IDs, public message IDs, scoped peer/session names, and deletion
resources: observation deletion uses a document ID (including an already-deleted target); session deletion
uses a session **name**. Encoded work-unit keys remap their workspace/peer slots and observation resource,
not session names, dream types or global reconciler keys. Known webhook payload workspace/peer fields are
typed names; arbitrary event data is opaque. Peer-card metadata changes the selected AI's `<peer>_peer_card`
key, not the card text. Session sequence numbers, edge positions and runtime counters are not identities.

The Honcho JSON report includes `reference_inventory`: class name to occurrence count, including zero-count
classes, for the retained source graph after closure. Counts include identity columns, relational references,
typed JSON references and scoped-name fields inspected/preserved by the remapping contract. Each repeated
array member counts separately; a work-unit key counts once, not once per encoded slot. Generated IDs count
their owner rows; shared-message references exclude separately reported text-row allocations. Legacy raw
array counts are separate from normalized edge counts. These counts are not row totals or vector totals.
The regression runs the real remappers and requires every changed identity field to be covered by the
inventory, so a newly remapped field cannot silently disappear from reporting.

Per-source policies:

- **Agent transcripts:** local placement IDs stay in each destination profile's SQLite store. Shared text
  uses agent-qualified UID/version identity; copied immutable payloads are verified without rejecting later live rows.
- **External messages:** platform/room/native identity plus immutable payload version is globally shared;
  do not rename or duplicate it per profile. Retain the original spool cursor and verify copied versions.
- **Work:** preserve native work IDs. Store-owned profile mappings apply to selected rows and ancestors;
  only receipted unchanged foreign ancestors can later be promoted. Other content collisions fail.
- **Honcho:** each destination agent owns a separate deterministic text-ID graph and receipt-backed positive
  integer allocations. Shared source people/sessions do not cause a global rename. Person registry aliases
  are agent-qualified; equal display names alone do not merge people. Preserve verified conversation aliases.
- **Files and LCM:** file payloads and arbitrary links are not identity-remapped. LCM native IDs are scoped by
  destination agent and remain intact; global surrogate/vector IDs are allocated by the destination and recorded
  in its import receipt. Legacy vectors require compatible model/1024-wide float32 provenance or reembedding.

### Native LCM copies

The source `lcm.db` is opened read-only, without running schema migrations on it. The destination path is routed
with `lcm_x_store.route(path, agent)`; SQLite-shaped inserts pass through its translator and message interceptor,
not a second PostgreSQL text writer. High-level `append` cannot copy history losslessly because it applies ingest
protection and replaces ingestion timestamps. The routed SQL preserves historical placement columns.

The import retains messages, summary nodes and provenance, lifecycle/migration metadata, assertion sources and
relations, prior importer receipts, rollups and their sources/state/invalidations, entities/aliases/keys/notes/events,
host-file revision records, Teams policy/audit records, message relations/host UID bindings, and trajectory corpus,
source/state/asset/transition records and profile metadata. Per-agent native IDs remain unchanged; global rowids
are omitted on insert and mapped in `ctx.metadata`'s `lina_memory_import:v1` receipt. Registry `lcm_conversation`
aliases resolve to the same conversation identity as host transcript sessions.

Query corpus generations/views are caches rebuilt from the imported corpus. FTS tables and their shadow tables
are rebuilt by store indexes. Binary vector accelerators and trajectory vector indexes are rebuilt from retained
text; source backfill leases are not resumed. Unknown populated tables are refused rather than silently dropped.
Every source table receives accounting, including skipped cache rows and their reasons.

LCM-X records the uids it mints for its own rows in `host_uid_bindings` as `kind='engine'`, `store_id=0`. Such a
row names no message and is copied as it is (`engine_uid_bindings` in the report); any other `store_id` that is
no source message still fails.

The SQLite-only fork quarantine (`lcm_fork_quarantined_messages`, written by the fork's repair scripts) is left
out, not copied: the destination has no such table, and the rows it records are raw copies of LCM's own summary
heads or of earlier rows, so their text is held elsewhere and only `restore()` would be lost. An unrestored
quarantined message in its `::fork-quarantine` session that nothing cites (summary nodes, message relations,
assertion sources/assertions/relations, importer receipts, memory note `cites`/`retracts_store_ids`, entity
alias/key `source_store_ids`, and those arrays and override `scope_store_ids` in memory event payloads) is not
copied, nor are its chunk metadata, chunk vectors and host UID bindings;
each table counts them as `skipped` with reason `fork_quarantine_uncited`. A quarantined message something cites
is copied as an ordinary message in its `::fork-quarantine` session. The quarantine records are counted as skipped
(`fork_quarantine_records_left_out`), and `fork_quarantine` in the report gives the record, left-out and kept-cited
message counts.

An LCM tool row whose `tool_name` is NULL while the matched host text has one is copied with the host's name
(`tool_name_from_host` in the report): the host kept a name LCM lost. Two different non-NULL names still fail.

Compatible summary/chunk vectors use the existing 0008 views; other model/width/dtype vectors are counted as
deferred. `lina store reembed --source memory` (also `all`) includes LCM summaries, with separate per-agent progress
and global vector keys. Migration itself never calls an embedding endpoint. The new profile selects LCM-X with
`lcm.store_backend: postgres`; it does not receive an active local `lcm.db` copy.

Reruns compare only receipted copied rows and their native-ID/hash manifests. Newly appended live rows are outside
that subset; missing or modified copied durable rows fail. Text commits before placements through the existing
host writer: a failed placement transaction can leave unreferenced text, but deterministic native UIDs reuse it
on retry and no dangling placement is published. `held_by_context` keeps migrated placements' text alive during GC.

### Search

`session_search` and `SessionDB.search_messages` ask Postgres for the matching rows, then keep the visible
rows of the wanted sessions, roles and sources in `state.db`. A word matches a word of the `simple`
tsvector (`deploy*` any word starting with it); Korean, Chinese and Japanese terms match as substrings
through `pg_trgm`, so a two-character term such as `회의` finds `회의록을`, as the old `cjk_unicode61` bigram
index did. A word query that finds nothing is retried as substrings, then with any of its terms.

### Tests

The tests that touch messages run on a real Postgres with pgvector. `scripts/run_tests.sh` starts one for the
run (system `initdb`/`pg_ctl` when their Postgres has the `vector` extension, else
`docker run pgvector/pgvector:0.8.7-pg15-bookworm`) unless `LINA_TEST_PG_DSN` names one (a superuser DSN of a
throwaway cluster). The cluster gets `services/store/initdb` and the migrations once, each test process its own
database copied from that template, and every test empty tables. Without any Postgres the store-backed tests
skip with one reason; under `CI=true` they fail. The macOS CI job has no Docker: it installs Homebrew `postgresql@18` and `pgvector`
and puts their `bin` on PATH, so the fixture's `initdb` path runs there (the store SQL uses nothing newer than
Postgres 15, which the store image runs).

The `lina-core` tests (`cargo test -p lina-core`) find their Postgres as the Python fixture does. When `pg_config`
is on PATH and its Postgres has the `vector` extension, each test binary starts a temporary cluster with that
Postgres's `initdb` and `pg_ctl` and runs `services/store/initdb` on it. Otherwise it starts one container from the
image that `services/store/compose.yaml` names, with `services/store/initdb` mounted as a real install mounts it.
Either way it then runs `lina-core migrate`, and each test gets its own database copied from that template. The
cluster or the container is removed when the test process ends.

## Reports (`reports`)

Migration `0025_report.sql` adds schema `reports` (lina#263): a long report an agent sends as one chat line and a
link, instead of a long message. `hermes_state_reports.py` reads and writes it; the `report` tool
(`tools/report_tool.py`) is the gateway agents' writer, the core has its own ([above](#messages-that-point)), and
`hermes_cli/web_routers/lina_reports.py` serves it to the client API (`docs/api/work-client.yaml` "Reports").

| Table | One row per | Columns |
| --- | --- | --- |
| `reports.report` | report | `report_id` (`rep_` and 12 hex digits), `agent_id` (the author), `title`, `summary` (one line), optional `card` and `goal` (the ids the client API uses), `private`, `version` (the newest), `created_at`, `updated_at` |
| `reports.report_version` | edit | `report_id`, `version`, `agent_id`, the `title`, `summary` and `body` (markdown) written then, `session_id`, `created_at` |

An update adds a version and moves `report.version` to it; the newest version is the report's body and every
earlier one stays readable (`GET /api/lina/reports/{id}?version=N`). Both tables carry `agent_id`, so the event
trigger (widened to `reports` by 0025, as 0014 did for `brain`) gives them `lina_agent_rows`: an agent reads and
edits only its own reports. `lina_app` has SELECT, INSERT and UPDATE on `report` and SELECT and INSERT on
`report_version`, no DELETE on either. The owner's client API reads as the store owner (`lina`), so the owner sees
every agent's reports.

`private` is set when the report is written from a session whose job carries a personal-document mark (lina#308,
read through `agent/personal_work.py`'s `marks_for_home()` once that module is in the build) or when the tool call
asks for it; it never goes back to false. A private report is served only to the owner's own session: the API
answers 404 for it, and leaves it out of lists, for a request admitted by another principal's bearer token. Every
write appends one line to `<LINA root>/board/reports.jsonl`, the `reports` source of the change stream
(`GET /api/lina/events`), so an open viewer refreshes in place.

## Embeddings (`vec`)

Every source is embedded with one model at one width, so one query vector ranks agent turns, external messages
and Honcho's memory together: `qwen3-embedding-8b` at **1024 dimensions**, the first 1024 values of the model's
vector L2-normalised again (Matryoshka). pgvector indexes `vector` only up to 2,000 dimensions, so 1024 also keeps
one HNSW index. `services/store/migrations/0003_vec_embeddings.sql` creates the tables:

| Table | What it holds |
| --- | --- |
| `vec.embeddings` | one vector per item and model: `kind` (`message`, `chunk`, `summary`, `document`), `item_id`, `agent_id`, `model`, `dim`, `embedding vector(1024)`; primary key `(kind, item_id, model)`; HNSW cosine index |
| `vec.chunks` | the embedded text of `memory.messages`: `chunk_id`, `source`, `agent_id`, `message_ids bigint[]`, `text` (one message per chunk today) |
| `vec.reembed_progress` | where `lina store reembed` stopped, per source and model |

`kind` says what `item_id` points at: `chunk` → `vec.chunks.chunk_id`, `message` → Honcho's
`ltm.message_embeddings.id` (a chunk of a Honcho message), `document` → `ltm.documents.vec_id` (Honcho's
conclusions; their own id is text), `summary` → context summaries (#16). Row-level security applies on
`agent_id` as everywhere. Honcho's rows carry the Honcho workspace as `agent_id`; the `honcho` role never sets
`lina.agent_id`, so the migration grants it `USAGE` on `vec`, `SELECT, INSERT, UPDATE, DELETE` on
`vec.embeddings` and the policy `honcho_rows`, which lets it see and write kinds `message` and `document` only.

A vector search filters its rows (owner, kind, model, the joined chunk or conclusion still there) after the
HNSW index has picked candidates. With pgvector's defaults (`hnsw.ef_search` 40, `hnsw.iterative_scan` off) the
index returns the 40 nearest rows of the whole table, the filter drops most of them, and the search returns
fewer rows than asked for, or none, and misses rows an exact scan finds (#387: on the #148 store of 436k vectors,
recall@5 against an exact scan was 0.875). `MessageStore.search_memory_vectors` and `eval-search` therefore run
their query with `HNSW_FILTERED_SEARCH` (`hermes_state_store.py`): `hnsw.iterative_scan = strict_order`, which
keeps reading the index until the filter lets the limit through, nearest first, and `hnsw.ef_search = 400`. On
that store this gave recall@5 0.975 at about 20 ms a query, against about 1.6 s for an exact scan. Both are
`SET LOCAL`, scoped to the query's own transaction (a savepoint inside a write).

Honcho has no vector columns of its own any more: its revision `l19_vec_embeddings` copies the old vectors only
when `EMBEDDING_LEGACY_MODEL` in `honcho.env` names the model that wrote them and that is the configured model
(`EMBEDDING_MODEL_CONFIG__MODEL`), and then only those as wide as `vec.embeddings`. Honcho's old columns keep no
per-row model, so a vector's width does not say which model wrote it; without that statement nothing is copied.
It logs how many it left (Honcho's message chunks go back
to pending, so its reconciler embeds them again; conclusions wait for `lina store reembed --source memory`) and
drops `documents.embedding` and `message_embeddings.embedding`. At start Honcho refuses to run when
`EMBEDDING_VECTOR_DIMENSIONS` differs from the width of `vec.embeddings`.

### Configuration

The store's embedding model is a setting of the home, not of a profile: `embedding.model` in the root
`config.yaml` (the home's, beside `profiles/`) is the model every agent embeds its queries with and `lina store
reembed` writes, whichever profile runs them, and `lina doctor` counts pending vectors of it. A profile may not
differ: its own `embedding.model` is not read, and `lina doctor` names each profile that sets another one.
`agent/embedding_client.py::home_model` is the one place the name is read. The other `embedding:` keys (endpoint,
key, width) stay per `config.yaml`.

LINA's side reads `embedding:` in `config.yaml`; the key is a secret in `.env` (default name
`LINA_EMBEDDING_API_KEY`, another one through `api_key_env`):

```yaml
embedding:
  base_url: <OpenAI-compatible endpoint ending in /v1>
  model: qwen3-embedding-8b   # through magpie: hub/nous/qwen/qwen3-embedding-8b, as GET <base_url>/models lists it
  dimensions: 1024
  # api_key_env: LINA_EMBEDDING_API_KEY   batch_size: 64   timeout: 60   max_chars: 8000   max_retries: 8
  # max_request_chars: 100000
```

The default `qwen3-embedding-8b` is the bare model id an OpenAI-compatible provider takes. A node whose models come
through magpie (`base_url: http://127.0.0.1:3425/v1`) names a model in magpie's catalog form
`<remote>/<provider>/<id>` (`hub/nous/qwen/qwen3-embedding-8b`) and refuses the bare id; read the name from the
`id` field of `GET <base_url>/models` and set it as `embedding.model` (and as `EMBEDDING_MODEL_CONFIG__MODEL` in
`honcho.env`) before the first `lina store reembed`. The string is part of each row's key in `vec.embeddings`
and `vec.reembed_progress`, so changing it later means re-embedding everything under the new string. When magpie
answers that it knows no model, `reembed` and every other embedding call stop with one line that names
`embedding.model`, the endpoint and the closest embedding model it lists.

`agent/embedding_client.py` is the one client (`POST {base_url}/embeddings`, `dimensions` sent, a full-width
answer cut and renormalised). `truncate_stored` there cuts a vector stored at full width (4096 or 1536) by the
same model to 1024 and refuses one from another model. Honcho is pointed at the same model and width in
`store/honcho.env`. `lina store install` and `lina store upgrade` write the model and width there for you
(`HONCHO_DEFAULTS` in `hermes_cli/store.py`), each key only when the file does not set it yet:

```sh
EMBEDDING_MODEL_CONFIG__TRANSPORT=openai
EMBEDDING_MODEL_CONFIG__MODEL=qwen3-embedding-8b
EMBEDDING_VECTOR_DIMENSIONS=1024
EMBEDDING_MODEL_CONFIG__DIMENSIONS_MODE=always
```

What you add is the endpoint and its key:

```sh
EMBEDDING_MODEL_CONFIG__OVERRIDES__BASE_URL=<the same endpoint>
EMBEDDING_MODEL_CONFIG__OVERRIDES__API_KEY_ENV=EMBEDDING_CUSTOM_API_KEY
EMBEDDING_CUSTOM_API_KEY=<the key>
# Only for the upgrade that runs l19_vec_embeddings, and only when the vectors already in Honcho were written by
# qwen3-embedding-8b at 1024 dimensions; otherwise leave it out and they are re-embedded.
# EMBEDDING_LEGACY_MODEL=qwen3-embedding-8b
```

A key you set in `honcho.env` wins: edit the written line, and install or upgrade will not change it back.
`EMBEDDING_MODEL_CONFIG__TRANSPORT`, `EMBEDDING_MODEL_CONFIG__MODEL` and
`EMBEDDING_MODEL_CONFIG__DIMENSIONS_MODE` may be overridden (the model together with `embedding.model` in
`config.yaml`); `EMBEDDING_VECTOR_DIMENSIONS` must stay the width of `vec.embeddings` (1024), or Honcho does
not start.

The model name must be the same string on both sides: it is part of every row's key, and searches only read
rows of the configured model.

### Reaching models from Honcho

Honcho's api and deriver run in containers, so `127.0.0.1` in `honcho.env` is the container itself, not the
node. A node's magpie listens on `127.0.0.1:3425` only, and a host firewall with INPUT policy DROP also drops
traffic from containers to the host. Point Honcho at one of:

- **The hub's magpie**: an address of the hub's magpie that this node can reach, such as its tailnet name.
- **This node's magpie through the bridge address**: the gateway of the store's compose network, read with
  `docker network inspect lina-store_default --format '{{(index .IPAM.Config 0).Gateway}}'` (for example
  `172.18.0.1`). Magpie (or a forwarder in front of it) must listen on that address, and the firewall must let
  the containers in: `iptables -I INPUT -i br-<first 12 characters of the network id> -p tcp --dport 3425 -j
  ACCEPT` (the id from `docker network inspect lina-store_default --format '{{.Id}}'`).

Then in `store/honcho.env`, with `<address>` one of the two:

```sh
# The LLM callers: deriver, summary, dream and the five dialectic levels (transport openai by default)
LLM_OPENAI_BASE_URL=http://<address>:3425/v1
LLM_OPENAI_API_KEY=<the key magpie takes>
DERIVER_MODEL_CONFIG__MODEL=<a chat model as GET /v1/models lists it>
SUMMARY_MODEL_CONFIG__MODEL=<the same or another>
DREAM_DEDUCTION_MODEL_CONFIG__MODEL=<...>
DREAM_INDUCTION_MODEL_CONFIG__MODEL=<...>
# and DIALECTIC_LEVELS__<MINIMAL|LOW|MEDIUM|HIGH|MAX>__MODEL_CONFIG__MODEL=<...> for each level
# Embeddings: the model is embedding.model in config.yaml, in magpie's catalog form
EMBEDDING_MODEL_CONFIG__OVERRIDES__BASE_URL=http://<address>:3425/v1
EMBEDDING_MODEL_CONFIG__MODEL=<embedding.model, e.g. hub/nous/qwen/qwen3-embedding-8b>
```

Each caller can also take its own address and key (`<CALLER>_MODEL_CONFIG__OVERRIDES__BASE_URL`,
`..._API_KEY` or `..._API_KEY_ENV`); without a key of its own it uses `LLM_<TRANSPORT>_API_KEY` and
`LLM_<TRANSPORT>_BASE_URL`, and the embedding client uses its own `BASE_URL` override only.

`lina store install` and `lina store upgrade` end with a check of this, and `lina doctor` shows it for a
running store (section Memory Store): a key a caller needs and `honcho.env` does not set is named with the
callers that need it, and one `exec` in the api container asks each `*_BASE_URL` it uses for `<base>/models`.
An HTTP answer of any status counts as reached (no key is sent); each address that gives none is one line,
such as `Honcho cannot reach EMBEDDING_MODEL_CONFIG__OVERRIDES__BASE_URL (172.18.0.1:3425/v1/models: [Errno
111] Connection refused)`. The check only warns: the store is installed either way.

### Re-embedding and the quality check

```sh
lina store reembed --source agent|messages|memory|all [--max-rate N]   # default all
lina memory eval-search --questions <file.jsonl> [--honcho-url http://127.0.0.1:8000] [--json out.json]
```

`reembed` runs as the store owner, goes through `memory.messages` (`agent`: roles user and assistant;
`messages`: external messages, whose vectors take the shared owner `*`) and Honcho's conclusions in id order, a batch per transaction (`--batch-size`,
default `embedding.batch_size`), and records the last id of each batch, so a stopped run continues where it
stopped (`--from-start` starts over). It prints a line per batch and, per source, the rows done and the rows left. Renaming a profile moves its
`vec.chunks` rows and their `chunk` vectors to the new agent with its messages, in the same transaction (and back
when the rename fails); `hermes profile migrate-identity` moves any a rename left behind.

An answer of 429 (rate limited) or 5xx is not the end of a run: the client waits for the server's `Retry-After`, or
otherwise 1 s doubling up to 60 s, and sends the same batch again, up to `embedding.max_retries` times in a row
(default 8; a success starts the count over). When the last retry fails too, `reembed` stops with the batches done so
far saved and one line giving the rows left per source and the command that continues the run. `--max-rate N` keeps
the run under N requests per second, so a long run leaves room under a provider limit it shares with other agents
(default: no cap). An agent's own search does not retry: a search inside a turn fails at once instead of waiting.

One request of `reembed` carries at most `embedding.max_request_chars` characters (default 100,000, a value measured
to pass on one endpoint, not a known upstream limit), so a batch of long rows such as LCM summaries goes out as several
requests; the batch is still written in one transaction with its progress row. A request of several texts the
endpoint answers 429 to through every retry is halved and its halves sent instead; a single text that is still refused
stops the run as above, and a timeout or 5xx is not split. The batch line then says `split into N requests`.

`eval-search` scores the top-5 hit rate per source: today's search of each source (the store's full-text search
for `agent` and `messages`, Honcho's conclusion search for `memory`) against one vector search over all of the
agent's rows in `vec.embeddings`, its Honcho workspace's and the shared external messages' (owner `*`). A line of the questions file is
`{"id", "source", "agent", "question", "expected": [refs], "honcho": {"workspace", "observer", "observed"}}`;
a ref is a `memory.messages` uid or a Honcho conclusion id. A synthetic set (36 questions over a 48-item corpus)
is in `tests/fixtures/memory_eval/`.

### Importing the collector's vectors

```sh
lina store reembed --source messages --from-index <collector index.db> [--batch-size 500]
```

The message collector keeps its own derived SQLite index: one full-width vector per chunk of up to ten consecutive
messages of one room. Where `meta.vector_model` is `embedding.model`, `--from-index` cuts those vectors to the
width of `vec.embeddings` with `truncate_stored` (`agent/embedding_client.py`) instead of embedding the text
again. It opens the index read-only (SQLite `mode=ro`), never uses the collector's text, and needs
`embedding.model` and `embedding.dimensions` but not the endpoint. It reads the collector's tables:

| Table | Columns used |
| --- | --- |
| `meta(key, value)` | `vector_model` (e.g. `qwen/qwen3-embedding-8b`) and `vector_dimension` (e.g. `1536`), once for the whole index |
| `chunks(id, source, room_id, start_ts, end_ts, text)` | `id` |
| `chunk_messages(chunk_id, uid, ordinal)` | the chunk's collector uids, in `ordinal` order |
| `chunk_vectors` | sqlite-vec `vec0(embedding float[<dim>] distance_metric=cosine)`, `rowid = chunks.id` |

LINA does not depend on sqlite-vec, so the vectors are read from the shadow tables `vec0` 0.1.x creates:
`chunk_vectors_rowids(rowid, id, chunk_id, chunk_offset)` places a chunk's vector in a block,
`chunk_vectors_vector_chunks00(rowid, vectors)` holds a block's float32 little-endian vectors back to back (one is
`vectors[offset*dim*4 : (offset+1)*dim*4]`), and `chunk_vectors_chunks(chunk_id, size, validity, rowids)` gives
the block's size and a validity bitmap whose cleared bits are deleted cells, which are skipped. The import
refuses an index whose `chunk_vectors_info` `CREATE_VERSION` does not start with `v0.1.`, since another version may
store vectors differently.

A chunk becomes one `vec.chunks` row (`source = 'messages'`, `source_ref = 'collector'`, `message_ids` = the
`memory.messages` ids of `messages:<chunk_messages.uid>` in `ordinal` order, `text` = their LINA text joined by
newlines) and one `chunk` vector of `embedding.model`, both with the shared owner `*`, as `reembed` writes shared
external messages. A collector uid is the message's first version: a message edited later (`#<digest>` versions)
gets the vector under its unsuffixed uid. Left for `lina store reembed --source messages` and counted on the last
line:

- chunks with a message that is not a shared, unforgotten row of `memory.messages` (not ingested yet, forgotten,
  or not `scope = 'agents'`);
- empty chunks (no messages, or only empty text);
- every chunk of an index whose `vector_model` is another model;
- unusable vectors: no live vector for the chunk, a block that is not `size` vectors of `vector_dimension`
  values, fewer values than the table's width, or a zero vector.

The import keeps no cursor and leaves `vec.reembed_progress` alone. A chunk is keyed by its message ids, so a rerun
goes through the index again and inserts nothing it inserted before (`N already in the store`). `reembed --source
messages` skips a message that an imported chunk with a vector of its model covers and counts it (`N covered by
imported collector chunks`), so a same-model message is cut once and never embedded again; only the rest are
embedded.

Model names are compared by the part after the last `/`, exactly otherwise: the collector's
`qwen/qwen3-embedding-8b` (the provider prefix its endpoint uses) is LINA's `qwen3-embedding-8b`, and
`text-embedding-3-small` is another model. Rows are written with the configured `embedding.model` string, the one
searches read.

## Backup and restore

```sh
lina store backup                 # one generation of the whole cluster
lina store backups                # list them
lina store restore [GENERATION]   # default: the newest
```

A generation is `store/backups/<UTC time>/`: `base.tar.gz` (`pg_basebackup` of the whole cluster,
WAL included) and `manifest.json` (its sha256, the Postgres version, every table's row count and
row digest, and the id of the Honcho image `lina-honcho:local` pointed at). The backup also tags
that image `lina-honcho:id-<first 12 hex of the id>`: Docker drops an image whose last tag moves,
and an upgrade moves `lina-honcho:local`. `docker image rm lina-honcho:id-...` frees one once no
backup you keep needs it. The Honcho api and deriver are stopped while it is taken and started again
afterwards. It is written as `.partial-<time>` and renamed when complete, so an interrupted backup
never appears as a generation; the next backup deletes the leftover.

Restore refuses a generation whose archive does not match its sha256, naming the cause. Otherwise
it unpacks the archive into a new volume, switches `store.env` to it, sets the role passwords to the
ones in `store.env` (a cluster from another machine carries that machine's), and compares every
table with the manifest. If anything differs, the store goes back to its previous volume. Before
the api and deriver start, `lina-honcho:local` is tagged back to the image recorded in the manifest,
so Honcho's code matches the restored schema; if that image is not on this machine (a restore on
another machine), the current one is used and `restore` says so. The volume the store used before
is never deleted; `restore` prints its name.

To move the store to another machine, run `lina store install` there, copy a generation into its
`store/backups/`, and run `lina store restore`.

## Upgrading Honcho

After taking a new Honcho release into `services/honcho`:

```sh
lina store upgrade   # or: lina store install
```

1. **Backup**: a new generation.
2. **Rehearsal migration**: the new image is built (the old one stays as `lina-honcho:previous`),
   the backup is restored into a separate compose project (`lina-store-rehearsal`, its own volume
   and ports), the migration job and the smoke test run there, and the rehearsal is removed. If it
   fails, the store is not touched and the old image is tagged back.
3. **One job**: with the api and deriver stopped, the migration job runs once on the store.
4. **Smoke test**: the api and deriver start on the new image and the smoke test runs.

If step 3 or 4 fails, the message names the backup from step 1; `lina store restore <generation>`
puts the store back: the data, and the Honcho image from before the upgrade.
