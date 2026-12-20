# Storage (Mnemosyne)

> Architecture: [Storage (Mnemosyne)](../docs/ARCHITECTURE.md#storage-mnemosyne)

PostgreSQL schema, migrations, bootstrap scripts, and object-rename metadata owned by the `storage` product module.

## Contents

- `postgres/migrations/`: forward-only, immutable SQL migrations (`NNNN_<snake_case>.sql`). Never edit or delete an applied migration.
- `postgres/compose.yaml`: pinned `pgvector/pgvector` image and container configuration for PostgreSQL.
- `postgres/initdb/`: first-start initialization scripts creating the roles and database extensions.
- `postgres/renames.tsv`: map of pre-`0206` store object names to their current domain-scoped names for `data report --before`.

The `store`, `storage backup`, and `storage check` commands currently live in `crates/lina-core` (`docs/development/modules.md`). Operational rules live in [docs/store.md](../docs/store.md) and [docs/core/storage.md](../docs/core/storage.md).

## Verification

- `python3 scripts/ci/check_release_migrations.py`
- `python3 scripts/ci/check_migration_numbers.py --base origin/main`
- `python3 scripts/ci/check_migration_data.py --base origin/main`
- `python3 scripts/ci/check_domain_boundaries.py`
