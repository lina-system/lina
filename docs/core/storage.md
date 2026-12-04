# Backups and the check after a restore

The running core takes no backup and never holds the owner's connection string. Two admin commands do the rest
(lina#1595, [the design](../design/storage-by-address.md#backup-and-restore)).

## `lina-core storage backup`

```
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>]
```

The install's timer runs it once a day, at the time it takes the large-file store's snapshot. It reads
`LINA_STORE_OWNER_DSN`, since `lina_app` does not see every row, and writes into `<folder>/<UTC date>.partial/`:

1. `db.dump`: `pg_dump` of the DB in the custom format. The password reaches `pg_dump` by its environment, never its
   arguments. `pg_dump` is the one on `PATH`.
2. `<repo>.bundle`: a `git bundle` of every ref of each Desk repository: each area, `inbox`, and `brain` when the forge
   has it. A repository with no ref gets no bundle. A missing area or inbox repository fails the backup.

The dump comes first, so the bundles hold every commit its rows name. Only when all of it is written is the folder
renamed to `<UTC date>`; a second run on one day replaces that day's folder. Then the command removes every
`<date>.partial` folder, every day's folder older than `--keep` days (30 by default), and `db.dump` and
`brain.bundle` from every day's folder older than 30 days, whatever `--keep` says. A folder with any other name is
left alone. A failure prints one line on standard error and exits 1, and leaves the partial folder for the next run to
remove.

## `lina-core storage check`

```
lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                        [--large-files-region <name>] [--snapshot <name>]
```

Run it after a restore, before the core starts. It reads `LINA_STORE_DSN`, `LINA_HOME`, and with `--large-files` the
two credentials, as `lina-core serve` does ([README.md](README.md#lina-core-serve)). It only reads: the rows, a whole
clone of each Desk repository under `LINA_HOME/forge/`, removed at the end, and the list of both buckets. Without
`--large-files` the store is taken to hold nothing.

It prints, in this order:

- `snapshot <name>`, as given, or `snapshot -`;
- `db <time>`: the newest of `memory.events.at` and `work.runs.state_at`;
- `head <repo> <commit> <time>` for each repository, or `head <repo> -` for an empty one;
- `rows whose commit the forge lacks`, then a line `<run> <name> <repo> <commit>` for each row of `work.artifacts`
  whose commit no ref of its repository reaches, and `<run> <name> - -` for each row with no commit whose file is
  neither staged nor, for a large file, an object of the first bucket, unless its run was rejected or cancelled (the
  removal pass removes that file on purpose);
- `pointers whose object the store lacks`, then `<repo> <path> <commit>` for each pointer in the default branch's
  history whose bucket has no object of its sha256 and size, at the first path and commit that hold it;
- `objects no pointer names`, then `<bucket> <key> <size> <upload time> <runs>`, with `files` or `brain`, and the runs
  whose large rows name the object, or `-`.

Fields are separated by tabs and times are RFC 3339 in UTC. It exits 0 when the first two lists are empty, and 1
otherwise. A DB, forge or store it cannot read stops it with one line on standard error and exit 1.
