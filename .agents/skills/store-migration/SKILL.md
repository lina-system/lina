---
name: store-migration
description: "Author and verify PostgreSQL schema migrations and upgrade paths in storage/postgres/migrations/ without losing live data or violating RLS and naming checks."
---

# Store migration

Use this procedure whenever a change adds a migration under `storage/postgres/migrations/`, renames
store objects, or alters PostgreSQL roles or row-level security. Schema layout and role rules live
in [docs/store.md](../../../docs/store.md).

## Rules

1. Never edit or delete an applied migration in `storage/postgres/migrations/`.
2. Name the new file `NNNN_<snake_case>.sql` as [the migrations README](../../../storage/postgres/migrations/README.md) requires.
3. Never use `CASCADE`, `DELETE`, or `TRUNCATE` in a migration. If a reviewed `DROP` is required,
   list the migration path in `REVIEWED_DROPS` in `scripts/ci/check_migration_data.py` in the same
   pull request.
4. Preserve live user data on upgrade: backfill existing rows inside the migration, record object
   renames in `storage/postgres/renames.tsv` when needed for `data report --before`, and keep
   `Store::scoped` vs `Store::shared` RLS boundaries intact.
5. Never reintroduce retired table, column, route, or program names checked by
   `scripts/ci/check_old_names.py`.

## Commands (run from repository root)

1. Verify numbering, data-loss guards, and retired names against `origin/main`:

```sh
python3 scripts/ci/check_migration_numbers.py --base origin/main
python3 scripts/ci/check_migration_data.py --base origin/main
python3 scripts/ci/check_old_names.py
```

2. Run upgrade, data-report, and RLS integration tests:

```sh
cargo test --locked --package lina-core --test memory_suite migrate
cargo test --locked --package lina-core --test memory_suite data_report
cargo test --locked --package lina-core --test store_rules
```

3. For schema or table moves, include an invariant test that seeds a store stopped before the new
   migration, runs `migrate`, and verifies existing rows survive intact.

## Before the last push and before enqueueing

Fetch `main` fresh, run the numbering check against it, then list migration files of queue entries ahead of you. Your number must be above both:

```sh
git fetch origin main
python3 scripts/ci/check_migration_numbers.py --base origin/main
gh api graphql -F owner=lina-system -F name=lina -f query='
  query($owner: String!, $name: String!) {
    repository(owner: $owner, name: $name) {
      mergeQueue(branch: "main") { entries(first: 50) { nodes { position pullRequest { number
        files(first: 100) { nodes { path } } } } } }
    }
  }' --jq '.data.repository.mergeQueue.entries.nodes[]
    | {pr: .pullRequest.number, migrations: [.pullRequest.files.nodes[].path | select(startswith("storage/postgres/migrations/"))]}
    | select(.migrations | length > 0)'
```

If an entry ahead already uses your number or a higher one, renumber and push again, then repeat.
