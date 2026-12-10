# Storage backups and integrity checks

Admin commands outside `lina-core serve` ([design](../design/storage-by-address.md#backup-and-restore)):

## `lina-core storage backup`

```
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>]
```

Uses `LINA_STORE_OWNER_DSN` (`PGPASSWORD` via env, never argv) to write `<folder>/<UTC date>.partial/` atomically before renaming to `<UTC date>`:
1. `db.dump` (`pg_dump` custom format) written before git bundles so commits match rows.
2. `<repo>.bundle` for every ref in each Desk area repo, `inbox`, and `brain` if present (missing area/inbox fails).

Cleans `*.partial`, folders older than `--keep` (default `30` days), and `db.dump` and `brain.bundle` older than `30` days.

Nothing runs `lina-core storage backup` on a schedule. Backups the person sets per server are tracked in #587.

## `lina-core storage check`

```
lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                        [--large-files-region <name>] [--snapshot <name>]
```

Read-only post-restore check using `LINA_STORE_DSN`, `LINA_HOME` (clones Desk repos temporarily under `LINA_HOME/forge/`), and S3 credentials. Outputs tab-separated UTC RFC 3339 sections: `snapshot`, `db`, `head` per repo, `rows whose commit the forge lacks`, `pointers whose object the store lacks`, and `objects no pointer names`. Exits `0` only if the first two anomaly lists are empty (`1` otherwise).
