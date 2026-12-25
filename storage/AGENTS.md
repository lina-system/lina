# LINA storage

The PostgreSQL schema and its migrations, and the `lina-storage` crate: connections, the large-file store and the one HTTP client. The [README](README.md) lists the parts, and [store.md](../docs/store.md) describes schemas, roles and locks.

For a new table, column or stored function, follow `.agents/skills/store-migration/SKILL.md`. This guide does not repeat its steps.

## Where to look

| Task | Path |
| --- | --- |
| Pools, agent scope, the core lock | `storage/src/store.rs` |
| The `Store` the core uses, a wrapper of this one | `core/src/store.rs` |
| Blobs by SHA-256, signed addresses, S3 | `storage/src/large_files.rs`, [storage.md](../docs/core/storage.md) |
| HTTP clients | `storage/src/http_client.rs` |
| First start: roles, extensions, row security | `storage/postgres/initdb/10-lina-store.sh` |
| Image and settings of the database | `storage/postgres/compose.yaml` |
| Old names and their current ones | `storage/postgres/renames.tsv` |
| How migrations get into the binary | `core/build.rs` |
| Backup, restore, check, data report | `core/src/cli/` |
| Tests of the whole migration chain | `core/tests/memory_suite/migrate.rs` |
| Tests of rules the database holds | `core/tests/store_rules/` |

## Conventions

- The crate depends on no other LINA crate, and `contracts/module-graph.json` allows it `contracts` only. A type of a core domain does not belong here.
- `Store::scoped` runs as one agent and `Store::shared` as none. Both wake the event streams after the commit. `Store::shared_quiet` does not.
- Return `Ok(Err(..))` inside `Store::scoped_attempt` to roll back and still hand the caller a value.
- Use `within` to act as another agent inside a transaction. It puts the old scope back, also after an error.
- The app connects as `lina_app`, which owns no table, so row security always applies. `app_config` refuses any other user. Migrations run as the owner.
- **Row security on a new table.** Since migration `0206` an event trigger adds the agent policy to tables with an `agent_id` column, but only in `talk`, `goals`, `memory`, `world`, `permissions` and `public`. In any other schema, such as `learning`, `channels` or `capture`, call `public.lina_apply_agent_rls` yourself. The `holder` policy is never automatic: call `public.lina_apply_holder_rls`.
- To change a stored function, write it again in a new migration. Start from its latest definition, which may be in a much later file than the first one.
- Gaps in the migration numbers are normal.

## Anti-patterns

- **Editing or deleting a migration that ran.** Stores have it already. `scripts/ci/check_release_migrations.py` compares with the last release tag, so it does not see a change to one merged since.
- **`CASCADE`, `DELETE` or `TRUNCATE` in a migration.** `scripts/ci/check_migration_data.py` refuses them, and any `DROP` that loses data and is not in its reviewed list.
- **A function that touches another domain's tables.** `scripts/ci/check_domain_boundaries.py` reads the latest definition of each function and view in the migrations.
- **Using an old object name.** `scripts/ci/check_old_names.py` takes the names from `storage/postgres/renames.tsv`. It skips the oldest migrations and lists each later one that has to use an old name.
- **Trusting paths in the comments of old migrations.** Some name documents that are gone, and an applied file cannot be corrected. Use [store.md](../docs/store.md).
- **Changing `storage/postgres/initdb/10-lina-store.sh` to fix a running store.** It runs only on the first start of an empty cluster. An existing store needs a migration.
- **Returning a connection to the pool after an aborted statement.** `Lease` in `storage/src/store.rs` closes it and cancels the query, so that it holds no lock.

## Commands

The checks are under [Verification](README.md#verification). `cargo test --locked -p lina-storage` covers the HTTP client and the large files only. The tests of the database are in `core/tests/`, so run these from the repository root too:

```sh
cargo test --locked -p lina-core --test memory_suite migrate
cargo test --locked -p lina-core --test store_rules
```
