# Storage by address: DB, forge, and large-file store

Storage splits across three addresses: Postgres (`LINA_STORE_DSN`), Git forge (`--forge <git url with {repo}>`), and optional S3 large-file store (`--large-files <url>/<bucket>`, `--large-files-app`, `--large-files-region`, credentials `LINA_LARGE_FILES_KEY_ID` / `LINA_LARGE_FILES_SECRET` stripped from engine shells). Everything under `LINA_HOME` (`artifacts/`, `forge/`, `desk/inbox/`, `tool-results/`, `scratch/`, `status/`, `skills/`, `mcp*`) is staging, cache, scratch (30d TTL), or setup — never source-of-truth storage.

## The pointer & direct transfer

- **Size threshold**: `8 MiB` with `--large-files` (`64 MiB` git blobs without; `5 GiB` max PUT). Files `> 8 MiB` store directly to `<bucket>` (runs/areas/inbox) or `<bucket>-brain` (brain) under raw SHA-256 keys; git stores a 3-line pointer (`lina-large-file 1` / `sha256 <hex>` / `size <bytes>`). Core rejects user/runner small uploads forged as pointers (`422 pointer_as_file`).
- **Two-step verified upload** (`POST /runner/runs/{run}/large-artifacts/{name}`, `POST /desk/large-file`): core returns `202` with a 1-hour presigned `PUT` including `x-amz-checksum-sha256`; on retry, core `HEAD`s the object's checksum & size before recording `goals.artifacts` (`large = true`) or committing the pointer. Downloads issue 1-hour presigned `GET` URLs (`--large-files-app` origin when set).
- **Daily GC**: removes unreferenced S3 objects & unverified run staging after 7 days (failing closed if forge/bucket enumeration fails); `LINA_HOME/artifacts` caps at `4 GiB` (`507 staging_full`).

## Away from the core (claims & holds)

- Runner lease defaults to `90s`, renewed per poll. When a machine goes silent, its run stays `running` for `--hold <sec>` (default `1800s`, scaled up to elapsed run time capped at `12h`) before another matching machine may atomically claim the next attempt (`run_take` marks the old run `rejected/lost`, stale uploads get `409 stale_claim`). Silent runs expose `silent_since` and allow manual cancel via `POST /runs/{run}/cancel`.
- Core-hosted plain subagent runs (`machine_id IS NULL`) keep the 10-second lost-lease sweep.

## Work machine local copy

`lina-runner fetch` verifies SHA-256 into shared machine cache `files/<sha256>` and read-only links into `work/large/` (git-ignored). Combined `tasks/` + `files/` stays under `--disk <GiB>` (default `50 GiB`), evicting LRU unused `files/` first (and any untouched > 30d), then oldest `tasks/`.

## Backup and restore

- `lina-core storage backup <folder> --forge <url> [--keep <days>]`: writes `<UTC date>.partial` -> atomic rename with `db.dump` (using `LINA_STORE_OWNER_DSN`) and `<repo>.bundle` for all Desk repos; retains dumps/brain bundles max `30` days.
- `lina-core storage check [--snapshot <name>]`: reconciles DB commits, forge blobs, and S3 objects (read-only; exits `0` when consistent, `1` on dangling refs/missing objects).
