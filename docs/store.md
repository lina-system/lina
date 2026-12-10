# The memory store

All persistent state lives in PostgreSQL with `pgvector` under `services/store/` (Docker Compose project `lina-server`, service `db`, volume `lina-server-pgdata`, init script `services/store/initdb/10-lina-store.sh`). Applied migrations in `services/store/migrations/` are immutable.

## Schemas

| Schema | Holds |
| --- | --- |
| `memory` | agents, conversations, turns, `session_lines`, messages, message parts, summaries, search index, `standing_rules` |
| `work` | goals, tasks, todos, decisions, runs, artifacts, settings revisions, machines, pairings, push subscriptions, notices, routines |
| `brain` | pages, aliases, lines, line sources ([brain.md](core/brain.md)) |
| `vec` | embeddings (`qwen3-embedding-8b`, 1,024 dims) and chunks |
| `channel`, `roster`, `reports` | external collector channel intake, people roster, stored reports |

## Roles and row-level security

| Role | Used by | Access |
| --- | --- | --- |
| `lina` | `lina-core migrate`, `storage backup`, `keep`, `PATCH /agents/{agent}` | cluster superuser (`LINA_STORE_OWNER_DSN`) |
| `lina_app` | `lina-core serve`, `storage check` (`LINA_STORE_DSN`) | scoped to `lina.agent_id` via `lina_agent_rows` / `public.lina_apply_agent_rls`; shared reads on `scope = 'agents'` and `*` rows; restrictive person/group `holder` check via `public.lina_current_holders()` |

- Agent-scoped connections run inside `Store::scoped` (`SET LOCAL lina.agent_id`); shared work/dispatch queries run inside `Store::shared` where RLS hides agent-private rows.
- `memory.standing_rules` enforces immutability and tombstone erasure via triggers and `memory.record_standing_rule(...)`; writes require an owner conversation source turn.

## Migrations

`lina-core migrate` connects with `LINA_STORE_OWNER_DSN` and applies pending `NNNN_<name>.sql` files from `services/store/migrations/` inside individual transactions recorded in `public.schema_migrations`.
- Never edit or delete an already applied migration.
- Never add destructive `DROP` / `DELETE` / `TRUNCATE` statements (`scripts/ci/check_migration_data.py`). A migration that must drop is named in that script's `REVIEWED_DROPS` by the pull request that reviews, object by object, what it drops; `CASCADE`, `DELETE` and `TRUNCATE` stay refused there.
- Migrations `0002`, `0003` and `0015` grant to a role `honcho`, and `0204` drops it with the schemas `ctx` and `ltm`. The first-start script makes `ctx` for those early migrations and no longer makes the role: `lina-core migrate` makes it, without login, on a store that has not run `0002`. A role belongs to the cluster, so `0204` takes its login and password away and drops it once no other database of the cluster holds a grant to it.
- Migration `0016` makes a role `lina_refiner` for the two word tables, and `0205` drops the tables and the role in the same way: at once when no other database of the cluster holds a grant to it.
- Every new migration takes the next number above `dev` before merging (`scripts/ci/check_migration_numbers.py`), and refuses to apply out-of-order files below the highest applied version.

## Backups and integrity verification

```sh
lina-core storage backup <folder> --forge <git url with {repo}>
lina-core storage check --forge <git url with {repo}>
lina-core data report <file> [--before <report>]
```

- `data report` inspects all user tables (excluding catalogs) inside one read-only snapshot transaction with `LINA_STORE_OWNER_DSN`, computing column lists, row counts, and order-independent MD5 row digests. With `--before`, it exits `0` only on `"only additions"` and `1` if any row changed or vanished.
- `storage backup` writes `db.dump` (`pg_dump`) and forge bundles under `<folder>/<UTC date>/`. `storage check` reconciles DB, forge refs/blobs, and large-file S3 objects after restore.
- A dump taken before migration `0204` names the role `honcho` as an owner and in grants, and one taken before `0205` names `lina_refiner` in grants. Restoring it into a cluster that has no such role needs `CREATE ROLE honcho NOLOGIN` or `CREATE ROLE lina_refiner NOLOGIN` first; `lina-core migrate` then drops the role.
