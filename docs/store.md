# Core database

> Architecture: [Storage (Mnemosyne)](ARCHITECTURE.md#storage-mnemosyne)

All structured persistent state lives in PostgreSQL with `pgvector` under `storage/postgres/` (Docker Compose project `lina-server`, service `db`, volume `lina-server-pgdata`, init script `storage/postgres/initdb/10-lina-store.sh`). Applied migrations in `storage/postgres/migrations/` are immutable.

## Schemas

One schema per domain of [ARCHITECTURE.md](ARCHITECTURE.md), plus `public` for shared platform tables.

| Schema | Holds |
| --- | --- |
| `talk` | conversations, turns, `session_lines`, messages, message parts, tool calls, summaries, notices |
| `goals` | goals, tasks (with `held_by`, the to-dos a task waits on before its first run), runs, the person's answers each run reached and read (`run_answers`), artifacts, the failed commits of a run's files (`commit_failures`), the outward acts of a task (`acts`), the Forge issue number of a code task (`forge_issues`), todos, decisions (the goal plan's own; approval decisions are in `permissions`), retros, versioned rated lessons (`lessons`), the lesson versions each run received (`run_lessons`), reports, their versions and each version's images |
| `memory` | raw sources and spans, `standing_rules`, `corrections`, Brain pages, aliases, lines, and line sources ([pages.md](core/pages.md)), `summaries` and `summary_inputs`, embeddings (one table for each width: `embeddings_2048` (`halfvec`), and `embeddings` for the 1,024 values of earlier releases; `embedding_model` names the one in use) and chunks, people and their links, and the search function |
| `channels` | outside messenger accounts, rooms, messages, poll health and the progress of the import of earlier messages ([channels.md](core/channels.md)) |
| `learning` | learning review evidence, pending review queue, and append-only `learning.reviews` outcomes ([learn.md](core/learn.md)) |
| `world` | agents, the owner, tastes |
| `permissions` | call grants, decisions, writes a run may make outside its task folder (`write_grants`), pairings, secret store connections and uses |
| `public` | shared core tables: `schema_migrations`, `events`, `model_calls`, `settings`, web push (`push_subscriptions`, `pushes`), the scheduler (`routines`, `fires`) and the node registry (`nodes`, `node_asks`, `node_probes`); migration `0220` moved `routines`, `fires`, `nodes` and `node_asks` out of `goals` |

The `report` tool saves inline Markdown images such as `![Sales](charts/sales.png)` with the version in `goals.report_images`. The file must pass the same working folder check as `@file:`. A report can have up to 16 PNG, JPEG, GIF or WebP pictures totaling 20 MiB. Each file must match its extension and decode within 8192 pixels per side and a 64 MiB allocation limit. The stored body uses `images/0`, `images/1` and so on. `GET /api/lina/reports/{id}/images/{position}?version=1` reads through `goals.report_items` with the same access as the report. Omit `version` for the latest version.

- [`storage/postgres/renames.tsv`](../storage/postgres/renames.tsv) maps every renamed object, from before migration `0206` and later, to its current name (tables, views, sequences, functions, domain types, indexes). `data report --before` reads it to match old reports against renamed tables.

## Goal digest sizes

Each main `goal_turn` request stores a JSON object in `public.model_calls.digest`. Its `bytes` counts the rendered digest and `window_cut` counts extra bytes removed after the three [section limits](core/goals.md). Each of `decisions`, `tasks` and `results` records bytes sent (`bytes`), item counts (`whole`, `lined`, `left_out`) and bytes removed from the items (`cut`). Earlier rows, subagent requests and other purposes have SQL NULL. Gateway token counts stay in `usage`.

A `turn`, `goal_turn` or `subagent` row also keeps `conversation_id`, since a ledger row outlives its turn, and `cache_evidence`: the prompt-cache facts the gateway reported for the request and the core process that sent it. Rows of other purposes and rows written before these columns existed have SQL NULL in both. A compaction is kept on its conversation instead: the update of `talk.conversations` that places a summary in the prefix also appends the time to `compacted_at`, so the next request of the conversation is read against it even after a failed turn or a restart of the core.

## Roles and row-level security

| Role | Used by | Access |
| --- | --- | --- |
| `lina` | `lina-core migrate`, `storage backup`, `keep`, `PATCH /agents/{agent}` | cluster superuser (`LINA_STORE_OWNER_DSN`) |
| `lina_app` | `lina-core serve`, `storage check` (`LINA_STORE_DSN`) | scoped to `lina.agent_id` via `lina_agent_rows` / `public.lina_apply_agent_rls`; shared reads on `scope = 'agents'` and `*` rows; restrictive person/group `holder` RLS (`public.lina_apply_holder_rls`, `public.lina_current_holders()`, `public.lina_current_person()`) on every `memory` table with `agent_id`, `talk.conversations`, and `talk.messages`, plus owner-only restrictive RLS on `goals.goals`, `goals.todos`, `goals.decisions`, and `goals.decision_feedback` (unnamed-person default `lina.holder_default_owner` stays `'on'` until multi-person chat opens); `talk.stored_files()` gives the removal pass and `storage check` the distinct large-file pointers (sha256, size) of every agent's messages and nothing else of a message, not the message or its agent; any agent's scope may call it |

- Agent-scoped queries run inside `Store::scoped` (`SET LOCAL lina.agent_id`). Shared goal and dispatch queries run inside `Store::shared`, where RLS hides agent-private rows.
- `memory.milestones` identifies a project page's deliverable, kind and occurrence. `memory.correct_milestone` records a claim and its evidence in the page's scope. A repeated source key returns the original claim. `memory.support_claim` attaches another line in that scope to the current claim by ID. `memory.milestone_due` reads the interval from recording up to, but excluding, replacement. Deleting the last supporting line removes the claim even from historical reads. The previous claim keeps its replacement time, so the current date stays unknown.
- `memory.dependencies` records which task or reminder takes its value from which milestone, task or description. A correction, or a forget that removes a claim's last evidence, writes the claim, one numbered `memory.graph_events` row, one `memory.impact_runs` row (also for zero) and the affected consumers in `memory.impact_captures` in the same transaction. Numbers run without a gap in each scope, which is one `agent_id` and one `holder`. `memory::impact::impact` returns the current uses, the unsettled captures and the new matches, or `Unavailable` when a walk passes 32 levels or 10,000 rows, a run row is missing, or that revision changed another milestone than the claim or milestone the read starts from. A read that starts from a task is not checked for that. A capture stays open until `memory::impact::settle`, and `memory::impact::fenced` reports it to a `READ COMMITTED` transaction. Deleting a page ends the bindings that describe a milestone of it and erases their words. An agent uses only scopes it can read. A shared transaction works for everyone.
- Writers on the correction path lock in this order: the forget lock (`memory::forget::LOCK`; a forget, an index, the withdrawal of a stale tool result and an edit of a queued message with pasted or forwarded text alone, `remember` shared through `hold_off`), the messages a forget names, the events lock (goals writers and a forget), the graph lock, memory source rows, `memory.graph_scopes`, milestones and claims, dependencies, captures, `goals.task_deadlines`, follow-ups, `public.outgoing`. Corrections, bindings and send checks share the graph lock (`memory.share_graph`, inside the functions they call). A transaction that deletes pages, lines or what lines cite, such as an edit that removes pasted or forwarded text from a queued message, calls `memory.lock_graph` before the first delete and has it alone, so corrections and bindings never meet its deletes in another order. A forget reaches conversations, goals and proposals while it holds the events lock, and an index reaches goals while it holds the graph lock, so a transaction that will need either lock takes it before it locks such a row. The graph lock does not keep out other writers of lines: `remember` holds the forget lock for that. A transaction that writes a line and then corrects a milestone calls `memory::forget::hold_off` and then `memory.share_graph` before its first row. Within one transaction, `memory::impact::lock_bindings` takes the scopes of every task and milestone before the first claim is read, and `memory::impact::fenced` checks every consumer in one call.
- `memory.standing_rules` enforces immutability and tombstone erasure via triggers and `memory.record_standing_rule(...)`; writes require an owner conversation source turn.
- `memory.summaries` carries `stream_kind` (`talk` or `room`, with only `talk` written today), `stream_id`, `agent_id`, and `holder` (`owner`, ready for #144); `memory.summary_inputs(summary_id, ordinal, agent_id, holder, source_kind, source_id, revision)` records each summary's exact ordered inputs and `id:xmin` revisions in the same compare-and-set transaction inside `memory.store_summary`. Both tables enforce `lina_agent_rows`, `memory.summary_inputs` grants `lina_app` `SELECT, INSERT` and cascades on summary deletion, and `memory.summaries_for_message(bigint)` walks `summary_inputs_source` alone across all depths.
- The `rule` tool quotes the current message in `statement` and records its `source_uid`. The default target is `agent:<id>`. Only an explicit instruction for everyone gets `*`. Intake filters store an `item` type and a `source`, `person` or `room` in `filter_match`. Consumers select active versions of kind `filter`.
- Rules and corrections start with `check` set to `prompt`. A checker calls `memory.rule_outcome(rule_id, version, outcome, evidence)` for the version it saw. The third consecutive `no_effect` result returns a one-line retirement offer. Only the person ends the rule.
- A work correction cites `message_uid` and keeps the person's `said` text. A declined card instead cites `permissions.decisions.decision_id` and keeps `action` and `target` in `detail`. A volunteered reason cites `reason_uid` and follows `correction_id` to active rules derived from the card.
- `permissions.decisions` is append-only: triggers refuse a delete, a `TRUNCATE` and any change except to `undo` and `spent_by`, for the owner role too. A row cites stored sources by id in `evidence.sources`, and a delete on `talk.messages`, `memory.sources`, `memory.spans`, `memory.lines` or `channels.messages` appends a `withdrawn` row for each decision that cites a deleted row. Later judgments read `permissions.standing_decisions`, which leaves those decisions out ([permissions.md](core/permissions.md#sources-and-withdrawal)).

## Migrations

`lina-core migrate` connects with `LINA_STORE_OWNER_DSN` and applies pending `NNNN_<name>.sql` files from `storage/postgres/migrations/` inside individual transactions recorded in `public.schema_migrations`.

- Never edit or delete an already applied migration.
- Never add destructive `DROP`, `DELETE`, or `TRUNCATE` statements (`scripts/ci/check_migration_data.py`). Reviewed drops must be listed in `REVIEWED_DROPS` in that script; `CASCADE`, `DELETE`, and `TRUNCATE` remain rejected.
- Migration `0206` moves tables to domain schemas and drops the old schemas (`brain`, `channel`, `reports`, `roster`, `vec`, `work`) once empty. `lina-core migrate` moves `schema_migrations` from `memory` to `public` once before reading it.
- Migrations `0002`, `0003`, and `0015` grant to `honcho` (dropped by `0204`), and `0016` creates `lina_refiner` (dropped by `0205`). Because PostgreSQL roles are cluster-wide, `lina-core migrate` creates `honcho` without login on fresh stores before `0002`, and `0204`/`0205` drop each role once no other database in the cluster holds grants to it.
- New migrations must take the next number above `main` before merging (`scripts/ci/check_migration_numbers.py`). Out-of-order files below the highest applied version are refused.

## Backups and integrity checks

```sh
lina-core storage backup <folder> --forge <git url with {repo}> [--store-container <name>]
lina-core storage check --forge <git url with {repo}>
lina-core data report <file> [--before <report>]
```

- `data report` inspects all user tables inside one read-only snapshot transaction (`LINA_STORE_OWNER_DSN`), recording column lists, row counts, and order-independent MD5 row digests. With `--before`, it exits `0` only on `"only additions"` and `1` if any row changed or vanished. Two kinds of rows a migration writes again in place count as `rewritten by a migration`: a table `storage/postgres/renames.tsv` marks `rows`, when the report was taken before it moved; and a column a migration of `IN_PLACE` in `core/src/data_report.rs` sets from one value to another (`0212`, `public.events.source`), only when that migration ran after the report and only for the rows its transaction wrote (their `xmin` is its ledger row's), which must hold the new value and, with the old one put back, give the report's count and digest.
- `storage backup` writes `db.dump` (`pg_dump`, or the store container's with `--store-container`) and Forge bundles under `<folder>/<UTC date>/`. `storage check` verifies DB, Forge refs/blobs, and large-file objects after restore.
- Restoring a dump taken before migration `0204` or `0205` into a fresh cluster requires `CREATE ROLE honcho NOLOGIN` (pre-`0204`) or `CREATE ROLE lina_refiner NOLOGIN` (pre-`0205`) first; `lina-core migrate` drops them afterward.
