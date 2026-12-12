# Storage, backups, and consistency checks

> Architecture: [Storage layout](../../ARCHITECTURE.md#storage-layout), [Work, knowledge, and client contract](../../ARCHITECTURE.md#work-knowledge-and-client-contract)

`lina-core` owns placement across three stores ([ARCHITECTURE.md](../../ARCHITECTURE.md#storage-layout)): the PostgreSQL database ([docs/store.md](../store.md)), the Forge, and the large-file store. Local `LINA_HOME` folders (`artifacts/`, `desk/inbox/`, `forge/`, `scratch/`, `tool-results/`, `work/`) are caches and staging only, never source of truth.

## Current storage layout

- **Forge (`--forge <git url with {repo}>`).** Today, the Forge is a set of bare Git repositories: one per Desk area, `inbox` (unsorted Desk intake), and `brain` (Brain markdown knowledge). Files up to 8 MiB store directly as Git blobs (up to 64 MiB when `--large-files` is unset). A self-hosted Forge with branches, PRs, and check hooks is the [ARCHITECTURE.md](../../ARCHITECTURE.md#storage-layout) target. A file's version is its git blob id: Desk and Brain reads return it as `ETag`, and a direct edit replaces a file only while it is still the version its writer read ([README.md](README.md)). Core code that writes one file for a person or a tool uses the same check (`Git::replace`, `Git::read_version` in `crates/lina-core/src/forge.rs`).
- **When a repository is made.** The core makes `inbox` with `git init --bare` as it starts, and a Desk area's repository on the first write into it (a save, a restore, a large file, or a run's files committed for a goal in that area). It does so only when `--forge` is on the core's own machine (a `file://` URL or an absolute path). On any other Forge a missing repository stays missing: the write answers `502 missing_repository`, naming the repository, and an administrator creates it on the Forge. A repository the Forge refuses to make answers the same. Reads never make a repository, and the Desk skips an area whose repository is absent. `brain` stays optional and the core never makes it: create it on the Forge to turn the Brain on.
- **Large-file store (`--large-files <S3 endpoint>/<bucket>`).** Today, large-file storage is an optional S3-compatible backend (`--large-files-app`, `--large-files-region`, `LINA_LARGE_FILES_KEY_ID`, `LINA_LARGE_FILES_SECRET`). Payloads above 8 MiB (up to 5 GiB) store by SHA-256 content hash in `<bucket>` (Desk) and `<bucket>-brain` (Brain); Git commits hold a 3-line `lina-large-file 1` pointer instead of the payload. Uploads use a two-step core-verified presigned `PUT` (`202` -> `204`, 1-hour URL) so pointers are never committed for unverified objects. A talk message is a third holder of pointers beside the Forge and runs: a file above 8 MiB goes up with `POST /talk/files` (the same two steps, the core never takes the bytes), and the message's row keeps the file's name, media type, size and sha256 in `native.input.parts`, never its bytes. The core checks that the store holds the object before it admits the message, and holds the object in use until the row is committed. A message with such a file is queued and never steered into a running turn. The core never reads the file, so the model is told only its name, media type, and size. A built-in server-local default backend for installs without external S3 is not built yet.
- **Staging and garbage collection (`crates/lina-core/src/removal.rs`).** Staging under `LINA_HOME/artifacts/` caps at 4 GiB (`507 staging_full`). A daily sweep prunes unreferenced S3 objects and rejected staging files after 7 days (failing closed whenever Forge or talk message reference enumeration is incomplete; the sweep reads message pointers through `talk.stored_files()`) and prunes `scratch/`, `tool-results/` and `work/` after 30 days, and each file of `engine/sessions/` one day after its last write (`ENGINE_SESSIONS_FOR`), with a log line for each.
- **A commit that fails (`crates/lina-core/src/forge.rs`).** The commit pass leaves the run's files staged and tries again on the next pass. Each failed pass is kept in `goals.commit_failures`, so it can be read after the log has rolled: a run's rows in order, passes in a row with one cause in one row (`passes`, `first_at`, `last_at`), a changed cause in the next row, and `saved_at` on the last row once a later commit saved the files. `cause` is the core's own words (`git push: no space left on device`, `git push: push refused`, `git clone: timed out`); what git printed, which can name a URL with its sign-in, goes to standard error alone. On the third failed pass in a row the goal's agent gets one `desk_failing` notice naming the work and the cause, and the commit that saves the files marks that notice read. A goal's end is not told while a commit is owed ([goals.md](goals.md)).

## `lina-core storage backup`

```sh
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>] [--store-container <name>]
```

Uses `LINA_STORE_OWNER_DSN` (`PGPASSWORD` via env, never argv) to write `<folder>/<UTC date>.partial/` atomically before renaming to `<UTC date>`:
1. `db.dump` (`pg_dump` custom format) written before Git bundles so commits match rows. With `--store-container <name>`
   the dump is taken by `docker exec <name> pg_dump` over the container's own socket, for a store that runs in Docker
   on a machine with no PostgreSQL tools ([install.md](../install.md#upgrade)). Without the flag and with no `pg_dump`
   on `PATH`, the backup stops and names the flag.
2. `<repo>.bundle` for every ref in each Desk area repo, `inbox`, and `brain` (missing area or `inbox` fails).

Cleans leftover `*.partial` folders, folders older than `--keep` (default `30` days), and `db.dump` / `brain.bundle` older than `30` days. Nothing runs `storage backup` on a schedule yet; owner-configured backup schedules are tracked in #587.

## `lina-core storage check`

```sh
lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                        [--large-files-region <name>] [--snapshot <name>]
```

Read-only post-restore check using `LINA_STORE_DSN`, `LINA_HOME` (clones repos temporarily under `LINA_HOME/forge/`), and S3 credentials when `--large-files` is set. Prints tab-separated UTC RFC 3339 sections: `snapshot`, `db`, `head` per repo, `rows whose commit the forge lacks`, `pointers whose object the store lacks`, and `objects no pointer names`. A pointer in a talk message counts like a Forge pointer: it is listed (as `talk` and the sha256, never the message or its agent) when the store lacks its object, and its object is not listed as unnamed. A store that cannot answer `talk.stored_files()` fails the check with no result. Exits `0` only when the first two anomaly sections are empty (`1` otherwise).
