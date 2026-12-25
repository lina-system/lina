# Storage (Mnemosyne)

> Architecture: [Storage (Mnemosyne)](../docs/ARCHITECTURE.md#storage-mnemosyne)

PostgreSQL schema, migrations, bootstrap scripts, object-rename metadata, and the `lina-storage` crate owned by the `storage` product module.

## Contents

- `src/store.rs`: PostgreSQL connection pool, RLS scoping (`scope`/`within`), `OwnerStore`, `CoreLock`, and generic `Store<E>` (zero dependency on `core`).
- `src/http_client.rs`: the one constructor of HTTP clients for the core, nodes and the Telegram bridge; it installs the TLS provider (aws-lc-rs).
- `src/large_files.rs`: S3-compatible and built-in large-file blob store (`LargeFiles`, signed transfers, GC pinning).
- `postgres/migrations/`: forward-only, immutable SQL migrations (`NNNN_<snake_case>.sql`). Never edit or delete an applied migration.
- `postgres/compose.yaml`: pinned `pgvector/pgvector` image and container configuration for PostgreSQL.
- `postgres/initdb/`: first-start initialization scripts creating the roles and database extensions.
- `postgres/renames.tsv`: map of renamed store objects, from before `0206` and later, to their current names for `data report --before`.

Goal-, node-, and permission-coupled forge/artifact orchestration (`core/src/forge*`, `core/src/artifacts.rs`) and CLI subcommands (`storage backup`, `restore`, `check`, `list`, `schedule`, `withdrawals`) remain in `core` until their domain couplings are decoupled (`docs/development/modules.md`). Operational rules live in [docs/store.md](../docs/store.md) and [docs/core/storage.md](../docs/core/storage.md).

## Verification

- `cargo test --locked -p lina-storage`
- `python3 scripts/ci/check_release_migrations.py`
- `python3 scripts/ci/check_migration_numbers.py --base origin/main`
- `python3 scripts/ci/check_migration_data.py --base origin/main`
- `python3 scripts/ci/check_domain_boundaries.py`
