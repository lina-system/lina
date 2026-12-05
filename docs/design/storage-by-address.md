# Storage by address: the DB, the forge and a large-file store

The design that lina#1578 asks for. Storage is three addresses, so no single machine's disk limits LINA. The issue's
Decided section is taken as settled and is not argued here. Each section below answers one item of the issue's Done
when, in its order, as data, rules and the reason for each. All seven build issues are built, and what each built is
in [README.md](../core/README.md#storage), [verify.md](../core/verify.md#files), [runner.md](../core/runner.md),
[desk.md](../core/desk.md), and [storage.md](../core/storage.md). [Forgetting](#forgetting) is not built yet, as it
waits for the forge's forget path, and [Reads elsewhere](#reads-elsewhere) builds nothing. The last section lists the
build issues and their status.

The large-file store is an S3 endpoint from the settings. The design uses only what the first such store is known to
do: path-style addresses, a signed PUT and GET, a sha256 the store checks at upload and answers to a HEAD, a list and
a delete. It uses no versioning, no object lock, no tags, no bucket policy, no lifecycle rule, no multipart upload
and no copy inside the store.

## The numbers

| What | Value | Section |
| --- | --- | --- |
| With a large-file store, a file over this is a pointer and never passes through the core | 8 MiB | [The pointer](#the-pointer) |
| With no large-file store, the largest file, through the core into git | 64 MiB, as today | [The two 64 MiB limits](#the-two-64-mib-limits) |
| The largest large file, in the first cut | 5 GiB | [Direct transfer](#direct-transfer) |
| The life of a signed address | 1 hour | [Direct transfer](#direct-transfer) |
| Before something that nothing names is removed | 7 days | [Objects of a run that is never verified](#objects-of-a-run-that-is-never-verified) |
| A work machine's disk limit, by default | 50 GiB | [A work machine's local copy](#a-work-machines-local-copy) |
| The hold of a silent machine's run | the larger of `--hold`, 30 minutes by default, and the time the run had been running, 12 hours at most | [Away from the core](#away-from-the-core) |
| The core's staging limit | 4 GiB | [The forge away](#the-forge-away) |
| When the three backups run | one time of day, the install's | [Backup and restore](#backup-and-restore) |
| How long the DB's dump, the brain's bundle and each snapshot are kept, and a file forgotten out of the brain is gone | 30 days | [Forgetting](#forgetting) |

## From the Python tree

- **Carried.** The Python tree kept the runs of a work machine that came back. The hold of
  [Away from the core](#away-from-the-core) is that rule, on the lease the Rust core already has.
- **Improved.** Python answered large media with a partial clone and a sparse checkout (`docs/store.md`, "Cloning
  repositories with large media"). The bytes still lived in the forge, so the forge's disk was the limit. Here they
  leave the forge.
- **Carried.** `lina store backup` writes a backup under a partial name and renames it when it is complete.
  `lina-core storage backup` does the same ([Backup and restore](#backup-and-restore)).
- **Dropped.** The limit on a run's input files, `input_max_mb`, and the rule that private inputs are read in place
  and never copied to a work machine. A work machine fetches a large file by its hash instead.

## Settings

Each part of storage is named by one setting. `lina-core serve` reads all of them once, at start, and
`lina-core storage check` ([Backup and restore](#backup-and-restore)) reads the same ones. An address is a flag. A
secret is an environment variable, as `LINA_STORE_DSN` is today, because it holds a password.

| Part | Setting | Read from |
| --- | --- | --- |
| The DB | `LINA_STORE_DSN` | the environment (as today) |
| The forge | `--forge <git url with {repo}>` | the command line (as today) |
| The large-file store | `--large-files <S3 endpoint url>/<bucket>` | the command line (new) |
| The store's credentials | `LINA_LARGE_FILES_KEY_ID` and `LINA_LARGE_FILES_SECRET` | the environment (new) |

Three more flags are new:

- `--large-files-app <url>/<bucket>`: the same bucket as the app reaches it. See
  [the app's address](#the-apps-address). Without it the app is given the first address.
- `--large-files-region <name>`: the region name S3 signing needs. The default is `us-east-1`.
- `--hold <seconds>`: see [Away from the core](#away-from-the-core).

The running core takes no backup and never holds the owner's DSN. `lina-core storage backup` reads
`LINA_STORE_OWNER_DSN` and `--forge`, as an admin command that the install's timer runs
([Backup and restore](#backup-and-restore)).

**Two buckets.** The address names one bucket. The core also uses the bucket of that name with `-brain` added. An
object of the `brain` repository lives in the second, and an object of an area or of the inbox in the first. The
reason is forgetting. A file is forgotten out of the brain, and with a bucket of its own no file of an area can keep
a forgotten object alive ([Forgetting](#forgetting)). The operator makes both buckets. The core makes none.

**Only the core holds the key.** A work machine and the app hold no storage setting. They get signed addresses from
the core. The two credential names join the list of variables the core removes from every command its terminal tool
runs.

**What the core says at start.** One line on standard error for each case, in the form the core uses today:

| At start | The core |
| --- | --- |
| No `LINA_STORE_DSN` | stops with `lina-core: LINA_STORE_DSN must be set` (as today) |
| No `--forge` | starts, and says `lina-core: no --forge: the files of runs stay staged and the Desk answers 502 forge_error` |
| No `--large-files` | starts, and says `lina-core: no --large-files: a file of up to 64 MiB goes through the core into git, as before` |
| `--large-files` with a credential missing | stops with `lina-core: LINA_LARGE_FILES_KEY_ID must be set` (or the other name) |
| `--large-files` with no bucket in the url | prints the usage, as for any bad flag |

A core without `--large-files` answers `503 large_files_off` on every new path of the store. Its two limits stay 64
MiB, and a file up to that size goes through the core into git as a blob, as today. So an install with no large-file
store loses nothing it has today ([The two 64 MiB limits](#the-two-64-mib-limits)).

The core does not call the store at start. A store that cannot be reached shows on the first request that needs it, as
`502 large_files_error`. The forge behaves the same way today.

**What the core keeps on its own disk.** Everything under `LINA_HOME` is staging, cache, scratch or set-up. None of it
is an original of a file.

| Folder | Kind | Holds | Limit |
| --- | --- | --- | --- |
| `artifacts/<run>/` | staging | the small files of a run until the forge has them | 4 GiB in all ([The forge away](#the-forge-away)) |
| `forge/<uuid>/` | scratch | the clone of one forge call | removed when the call ends, and emptied when the core starts |
| `desk/inbox/` | cache | the inbox at its head, for the agents' file tools | one commit, where a pointer stays a pointer |
| `tool-results/`, `scratch/<conversation>/` | scratch | tool output and the terminal tool's folder | removed 30 days after the last write |
| `status/` | cache | health files something else writes | 64 KiB a file (as today) |
| `hooks.json`, `mcp.json`, `mcp-tokens/`, `skills/`, `person/`, `profiles/<agent>/assets` | set-up | what the operator installs and signs in to | pictures 1 MB each (as today) |

Two limits in the table came with build issue 3: emptying `forge/` at start, since a crash can leave a clone behind,
and the 30 days of the scratch folders, which nothing removed before. The set-up is small, does not grow with work, and is put back by
setting the machine up again, so it stays on the core's disk. With a large-file store, no file over 8 MiB is ever on
the core's disk.

## The pointer

**Format.** A pointer is a text file of exactly three lines, each ended by one line feed:

```
lina-large-file 1
sha256 <64 lowercase hex digits>
size <the file's bytes, in decimal>
```

A file whose bytes are exactly that shape is a pointer, wherever it is read. Any other file is itself.

It is a format of LINA's own, not the Git LFS pointer. The bytes can be reached only by an address the core signs,
so no Git LFS client and no forge could fetch them. A forge that knows Git LFS may also treat a Git LFS
pointer as its own: check on a push that it holds the object, or show a file it cannot serve. That was not tested, and
a format no forge knows cannot meet it. The pointer holds the same two facts a Git LFS pointer holds.

The pointer does not name a bucket. The repository does. `brain` is the second bucket, any other the first. The
object's key in the bucket is the sha256 in hex and nothing else. So a write never changes bytes another pointer
names, the same bytes are stored once, and nothing is moved or renamed in the store when a run is verified.

**Which files.** By size alone, on a core with a large-file store: a file of more than 8 MiB (8 × 1024 × 1024 bytes)
is a pointer, wherever it enters, as a run's file or as a Desk save. A file at or under 8 MiB is never one. A core
with no store writes no pointer. The reasons:

- A rule by type needs a list that is never complete, and a small video is fine as a blob.
- 8 MiB keeps documents, pictures and ordinary PDFs as real files in git, where diff, search, a plain clone and the
  agents' file tools work on them. Audio, video, archives and data sets are over it.
- Every Desk read fetches one whole commit of a repository, so a low limit keeps that fetch small.
- It is well under the size at which forges refuse a blob.

**Only the core writes a pointer.** The core writes it when it commits a large file whose object it has checked
([Direct transfer](#direct-transfer)). A file of pointer shape that is handed in as a small file, by a runner or
through the Desk, is refused with `422 pointer_as_file`. So a pointer the core committed always names an object that
arrived. This is Decided 3 for pointers.

**A repository that already holds a large file as a blob.** It is left as it is. The history of a Desk repository is
never rewritten, and the rows of `work.artifacts` name commits, so a rewrite would leave rows that point at nothing.
A blob over 8 MiB that is already in a repository is read as today, through the core. The next save of that path over
the limit is a pointer, like any other. A path's history can so hold blobs and pointers, and each read decides by the
bytes at its commit. The same rule covers the blobs between 8 and 64 MiB that an install made before it had a store.

## Direct transfer

**Handing out an address for an upload.** One request, sent twice. The sender names the file's sha256 and size:

```
{"sha256": "<hex>", "size": <bytes>}
```

- When the store does not hold the object, the core answers `202` with `{url, headers, expires_at}`. The sender does
  `PUT <url>` with exactly those headers and the bytes, then sends the same request again.
- When the store holds it, the core records it and answers that it is recorded.

The request is safe to repeat at any point: after a crash, after a lost answer, or for bytes the store already holds
from another file. The core keeps nothing between the two requests.

**How the core knows the bytes arrived.** It never reads them.

1. The signed address carries the sha256 as a signed checksum header (`x-amz-checksum-sha256`), one of the `headers`
   the sender must send. The store refuses a body that does not match it.
2. On the second request the core sends a HEAD with checksum mode for the key. It records the file only when the
   answer's sha256 and length are the ones the sender named. An object that is missing or differs is treated as
   absent, and the answer is a new address.

So a row or a pointer means the store held those bytes at that moment, as a row of `work.artifacts` means today that
the file arrived with its hash.

**The life of an address.** 1 hour, for an upload and for a download. The store checks the signature when a request
starts, so a long transfer that started in time finishes. An hour lets the app play most media through with range
requests, and a leaked address is soon useless. The asker asks again when the store answers that the address is past
its time. The headers of an upload include the `Content-Type` of the file's extension, so the
store serves media typed.

**The largest large file.** 5 GiB, the most one PUT carries. A larger file is refused with `413 too_large`. Multipart
upload is left out because a multipart object's checksum is not the sha256 of its bytes, so the core could not know
the hash without reading them. 5 GiB is the first cut's limit. What lifts it later is a multipart upload with a list
of part hashes that the core checks, and that is not built.

### `docs/api/runner.yaml`

| Path | Answers |
| --- | --- |
| `PUT /runs/{run}/artifacts/{name}` (as today) | With a store, a body over 8 MiB: `413 large_file`. With no store the limit stays 64 MiB. A body of pointer shape: `422 pointer_as_file`. Staging full: `507 staging_full`. Else as today |
| `POST /runs/{run}/large-artifacts/{name}` (new), with `x-lina-claim` | `202` with the address, or `204` when the row is written. `409 stale_claim` and `422 invalid_name` as for the PUT. `422 small_file` for a size at or under 8 MiB. `413 too_large` over 5 GiB. `503 large_files_off` with no store |
| `GET /large-files/{sha256}` (new) | `200` with `{url, expires_at}`, a signed GET of the first bucket |

A row of a large file is a row of `work.artifacts` like any other, with a new column `large` set. Its `sha256` and
`bytes` are the object's. The check of a run counts it as uploaded. When the run is proven or accepted, the commit
pass of [verify.md](../core/verify.md#files) writes the pointer at `<goal id>/<name>` in place of the bytes. Nothing
of a large file is staged on the core.

A runner asks for a download with its machine token and the hash. Knowing the hash is the proof that it read the
pointer, which is in its clone or quoted in its brief. No claim is needed, since a download changes no run.

### The Desk's paths

| Path | Answers for a large file |
| --- | --- |
| `GET /desk/file` | `200` with `Content-Type: application/vnd.lina.large-file+json` and `{sha256, size, url, expires_at}`. A small file answers its bytes, as today |
| `PUT /desk/file` | With a store, a body over 8 MiB: `413 large_file`. With no store the limit stays 64 MiB. A body of pointer shape: `422 pointer_as_file` |
| `POST /desk/large-file?repo=&path=` (new), behind the owner-device gate | `202` with the address, or `200` with `{commit}`: the pointer is committed as `Save <path>`, the same write as the PUT's. `503 large_files_off` with no store |
| `POST /desk/restore` | unchanged. It writes the pointer of the earlier commit back, and the store still holds that object |
| `GET /desk/diff`, `GET /desk/history` | unchanged. The diff of a large file is the diff of its pointer |
| `GET /desk/search` | matches a large file's name. A pointer's three lines are not searched |
| `GET /desk/tree`, `GET /desk/lookup`, `POST /desk/accept` | unchanged |

The brain's index skips a pointer. A page is text, far under the limit.

### The run's file path

`GET /runs/{run}/artifacts/{name}` of `docs/api/work-client.yaml` answers a large file like `GET /desk/file` does,
with the same content type and the same four fields. It signs from the row's hash, before and after the commit, so
reading a run's large file never needs the forge.

The core signs a download without asking the store. A pointer whose object is gone shows as the store's own 404 to
the one who fetches. The check of [Backup and restore](#backup-and-restore) is what finds those.

### The two 64 MiB limits

With a large-file store, both become 8 MiB, the pointer limit. So one number says which way a file goes. At or under
it, the file goes through the core and into git. Over it, the file goes straight to the store, and into git as a
pointer. The same bytes always take the same form.

With no large-file store, both stay 64 MiB. A file up to that size goes through the core into git as a blob, and a
larger one is refused, as today.

A sender does not know which kind of core it talks to. For a file over 8 MiB it asks the large path first.
`503 large_files_off` says that the core has no store, and the sender then sends the file by the old path. The core
and the runner change in one release, since an older runner would send a 30 MiB file to the old path of a core with a
store.

### The app's address

The store's address may be one the app cannot use: from outside the store's network, or from a page served over TLS
when the store's address is not. The answer is a second address for the same bucket, `--large-files-app`. Signing is
arithmetic over the address and the key, so the core signs for an address it never calls. Every address handed to the
app is signed for the second address, and every address handed to a work machine for the first.

There is no fallback through the core. A relay would make every large byte pass the core again, which is what the
store ends. Without the second address the app is given the first. When it cannot reach it, the app shows the file's
name and size and the error `This device cannot reach the large-file store. Set the app's address on the core.`

It is not known whether the store answers CORS. A page that sends a PUT to another origin needs it. A GET into a
media element or a download does not. `crates/lina-core/tests/large_files.rs` holds an `#[ignore]` test of a real
store's CORS answer for the app, run by hand against that store; it has not yet been run against the operator's store.
Where the store does not answer CORS, whatever serves the second address adds the headers for the app's origin.

## Objects of a run that is never verified

An object is **named** by either of these:

- a pointer in any commit of a repository of its bucket, at the head or earlier
- a row of `work.artifacts` with `large` set and no commit, whose run is not `rejected` or `cancelled`

Once a day the core lists each bucket and removes every object that nothing names and that has been so for 7 days.
The 7 days count from the object's upload, and from the time the last run that named it was rejected or cancelled,
whichever is later. So:

| The object of | Leaves the store |
| --- | --- |
| a run that was rejected or cancelled | 7 days after that |
| a run that is `unverified` | not while it waits. Then it is committed, or it leaves 7 days after the rejection |
| an upload no row recorded: a claim that went stale, a Desk save that was never finished | 7 days after the upload |
| a file whose pointer is in a commit | never, by this rule. The store keeps what the forge's history names, as the forge keeps its blobs |

The 7 days are there so the person and the goal session can still open a rejected run's file while a follow-up run is
planned. An object removed by mistake is in the store's snapshots for 30 days more.

The pass reads the history of each Desk repository for pointers. A pointer is under 128 bytes, so it reads only small
blobs. The same pass removes the staged small files of a run 7 days after the run was rejected or cancelled.

**The pass fails closed.** The core cannot put back what it removed, so the pass removes only on a day it read
everything. It removes nothing from a bucket on a day when the forge could not be reached, when any repository of that
bucket could not be read in full, or when the forge has no repository of that bucket while the bucket holds objects.
The same holds for the staged files. The pass says so in one line on standard error,
`lina-core: the removal pass removed nothing from <bucket>: <why>`, and tries again the next day.

## A work machine's local copy

**What a task folder keeps.** `tasks/<task id>/` keeps `brief.md`, `log.txt` and `work/` between runs, as today, so a
later run of the task continues there. For a task with a repository, `work/` is the clone on the task's branch.

**Fetched large files.** They are kept once for the whole machine, in `files/<sha256>` of the runner's folder, not in a
task folder. The tool fetches one with `lina-runner fetch`, naming a pointer file of its clone or a hash from its brief.
The runner asks the core for the address ([above](#docsapirunneryaml)), fetches the bytes straight from the store,
checks their sha256, and links the file into `work/large/` under the pointer's path, or under its sha256 when a hash
named it. The link is read-only. `/large/` is excluded from git, as `out/` is, so the bytes of a large file can never be
committed in a pointer's place. The runner's note in the brief names the command with its `--disk`. A second task that
needs the same file fetches nothing.

How a goal session chooses a run's input files is not decided here. This design gives the run the means to fetch what
its brief or its clone names.

**The size limit.** `lina-runner run --disk <GiB>`, 50 by default, over `tasks/` and `files/` together. `lina-runner
fetch` takes the same flag. The runner measures before each poll that has room for a run, and before each fetch with the
incoming file counted in, and drops in this order until it is under the limit:

1. Fetched files that no running run links, least recently used first. They cost only a fetch to get back.
2. Task folders, the one whose `log.txt` was written longest ago first. A later run of that task starts from a new
   clone, as it does today when the folder cannot follow its branch.

Never dropped: the folder of a running task and the files it linked. A task is running while the runner holds its
`log.txt` locked, until the run's files are uploaded, so a result still being handed in is kept. When there is still no
room, a fetch fails with `lina-runner: the disk limit of <n> GiB is reached, raise --disk` and the runner asks for no
new run.

A fetched file that no run linked for 30 days is dropped whatever the disk holds. That is the forgetting rule's time
([Forgetting](#forgetting)).

## Away from the core

**The rule: a claim holds its run until another machine takes it or the person cancels it.** Being silent takes
nothing from a machine. The rule is for a run on a work machine. A run the core runs itself keeps today's rule, under
"A run the core runs itself" below.

- **The lease stays as it is.** 90 seconds by default, renewed by each poll. A machine's `running` run whose lease
  ran out is silent. Its row does not change, and it is no longer rejected at that moment.
- **The hold.** For a time after the lease ran out, no other machine may take the run. That time is the larger of
  `--hold` and the time the run had been running when its lease ran out, and never more than 12 hours.
  `lina-core serve --hold <seconds>` is 1,800 by default. Those 30 minutes are longer than a network drop, a restart
  of the core or a deploy. The hold grows with the work at stake: a run of five hours that was silent for 40 minutes
  is worth waiting for, and a fixed 30 minutes would throw it away. 12 hours is the runner's default wall time, so no
  run has more to lose. The time a run had been running is its row's `lease_until` less its `state_at`, so the hold
  needs no new column.
- **After the hold, the run is open.** The next poll of any machine with room and the task's tool may take it. The
  taking is one transaction. In it the silent run becomes `rejected` with cause `lost`, and the task's next attempt
  starts `running` under the new claim. These are the two steps the core takes today when a lease runs out. For a
  machine's run they move from the 10-second pass to the poll that takes the run.
- **Until it is taken or cancelled, nothing is lost.** The first machine's claim holds, however long it was away. Its
  next poll renews the lease, its uploads are accepted and its end report moves the run to `checking`, all as today.
- **Once it is taken, the second machine's result stands.** The first machine's poll lists the claim under `stop`, and
  its upload or end report is answered `409 stale_claim`, as today. Its result is not recorded. Its files stay in its
  task folder until the local copy's limit drops them.

So the core never holds two results of one task and never has to choose between them. At most one run of a task is
live, as the store's index already requires, and no state is added.

**On the work machine.** A runner that cannot reach the core lets the tool finish and keeps `RESULT.md` and the
result's files in the task folder. It retries each upload, then the end report, until the core answers. A large file's
upload needs an address, so it waits for the core too, even when the store can be reached. A runner that was restarted and no longer has its claim is like
any other machine. It may take the run after the hold, and it continues in the task's folder.

**After the core was down.** The leases ran on while it was down. No run is opened before one lease after the core
started, as today, so every runner gets a whole lease to poll again.

**A run the core runs itself.** The plain subagent's run has no machine
([verify.md](../core/verify.md#the-plain-subagent)). The core starts it, holds its claim and renews its lease while
the model works. The poll never hands such a run to a machine, today or after this change, so no poll can take it and
the hold does not apply to it. Its lease runs out only when the core stopped or the run's own task died, so there is
nobody to wait for. The 10-second pass therefore stays, for these runs alone. Its query adds `machine_id IS NULL`. As
today, the pass rejects such a run with cause `lost` and queues its task's next attempt in one commit, and it first
runs one lease after the core started. The core starts the queued attempt within 10 seconds, as today.

**What the person sees.** A run whose lease ran out less than `--hold` ago shows as `running`, as today. Past
`--hold`, the task's item shows the run as silent, with its machine and `last seen <time>`, the time of that machine's
last poll. The row is still `running`. The run's read in `docs/api/work-client.yaml` gains one field for it,
`silent_since`, that time, or null.

The person can cancel a silent run with `POST /runs/{run}/cancel` (new), behind the owner-device gate. The run becomes
`cancelled` with cause `lost`, and the task's next attempt is queued at once, in the same transaction, for any
machine. The cause keeps the run out of the task's count of attempts, as for a lost run. A run that is not shown as
silent is answered `409 not_silent`. The first machine is then answered like one whose run was taken. So a dead
machine delays a task by up to 12 hours only when nobody looks.

When another machine has taken the task, the item shows the first run as `rejected`, cause `lost`, and the new run
under it. Nothing is shown of a result that came back too late. A lost run of the plain subagent shows as today:
`rejected`, cause `lost`, and the new run under it.

## The forge away

This stays as today. A commit the forge refuses or cannot take leaves the staged files and the rows as they were, and
the pass tries again every 10 seconds until the forge is back.

**The limit of staging.** `LINA_HOME/artifacts` holds at most 4 GiB in all. That is over 500 files of 8 MiB, or 64
files of 64 MiB on a core with no store, and small beside any core's disk. A PUT that would pass it is answered
`507 staging_full` and stages nothing. The runner retries it as it retries when the core is away, so the files wait on
the work machines, each within its own disk limit.

A large file is never staged. Its bytes are in the store already, and only its row waits for the forge.

A Desk save with the forge away answers `502 forge_error`, as today, for a small file and for a large one. A large
file's object stays in the store meanwhile, so the app's next request commits the pointer without a second upload.

## Reads elsewhere

No contract assumes that the address read from is the address written to. Everything a reader is given names content,
not a place: a commit id, a sha256, a row's `repo` and `commit`. A write answers the commit it made, and the reader
asks for that commit. So a mirror of the forge or a replica of the DB that is behind answers "not there yet" for
something it lacks, and never other bytes for the same name. The large-file store is read at two addresses from the
first day, since a signed address names its own host. The core's own reads that follow its own writes, such as the
commit pass and the check after a restore, go to the address written to. Nothing is built for this.

## Backup and restore

**What is backed up.** Three things, and nothing else: the store's snapshot, the core's dump of the DB and the core's
bundles of the forge. Off-site backup is out of scope.

**Taking the backups.** The running core takes no backup. One command does, and the install's own timer runs it:

```
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>]
```

It reads `LINA_STORE_OWNER_DSN`, as the other admin commands do, so `lina-core serve` never holds the owner's DSN. It
writes into the folder:

1. `<UTC date>/db.dump`: a `pg_dump` of the DB in the custom format. The owner's connection is needed because
   `lina_app` does not see every row.
2. `<UTC date>/<repo>.bundle`: a `git bundle` of every ref of each Desk repository. Those are the areas, `inbox`, and
   `brain` when the forge has it.

The command writes them into `<UTC date>.partial` and renames the folder when all of it is written. So a day's folder
is complete, and a backup that was interrupted is never taken for one. Then it removes a leftover partial folder and
what is past its time. A backup that fails writes one line to standard error and exits 1. The folder is not under
`LINA_HOME`, and it can be a disk of another machine.

**The time of day** is the install's: one time for the store's snapshot and for this command. The three do not start
at the same instant, so the order is fixed by what points at what. A row names a commit, and a pointer names an
object. The command takes the dump first and the bundles after it, so the bundles hold every commit the dump's rows
name. A pointer committed in those minutes can name an object the snapshot missed. The check lists it. One day's
snapshot, dump and bundles are the "one point in time".

**How long they are kept.** `--keep` is 30 days by default, and the command removes each day's folder that is older.
The 30 days bind the DB's dump, the brain's bundle and the brain's bucket ([Forgetting](#forgetting)). So the command
removes `db.dump` and `brain.bundle` from every folder older than 30 days, whatever `--keep` says. An install may keep
the bundles of the areas and of the inbox longer, with a larger `--keep`. A folder with no dump left is no longer a
point that all three can be restored to.

**The order of a restore.**

1. Stop the core.
2. Choose the day. Restore the store to that day's snapshot, and note the snapshot's name.
3. Restore each repository of the forge from that day's bundle.
4. Restore the DB from that day's dump, with `pg_restore`.
5. Run the check.
6. Start the core.

When a day has no dump, use the newest day before the snapshot that has one. The DB and the forge are then older than
the store. That is the harmless direction, and so is everything the forge and the store hold beyond the DB's point. A
commit no row names is a Desk file with no run, and an object nothing names leaves by the 7-day rule. Work after the
DB's point is lost.

**The check.** `lina-core storage check [--snapshot <name>]` reads `LINA_STORE_DSN`, `--forge`, `--large-files` and
the credentials, as `serve` does. It only reads: rows, the history of each Desk repository, and a list of each
bucket. It changes nothing.

It prints the snapshot's name as given, the time of the DB's newest row and the head of each repository with its time,
so the three points can be read side by side. The command writes nothing, so its output is the record of which
snapshot was restored. Then it prints three lists:

1. **Rows that point at a commit the forge does not have.** Each row of `work.artifacts` whose `repo` and `commit` the
   forge lacks. Also each row with no commit whose file is in neither staging nor the store. Staging is not backed up,
   so a run that was proven and not yet committed at the DB's point has lost its small files. A row of a rejected or
   cancelled run with no commit is left out: the removal pass removes its file on purpose.
2. **Pointers whose object the store does not have.** Each with its repository, path and first commit.
3. **Objects no pointer names.** Each with its bucket, size and upload time, and the run when a row still names it.
   The uploads of runs that are not committed yet are expected here.

It exits 0 when the first two lists are empty and 1 otherwise. What to do about a line is the operator's choice.

## Forgetting

Forgetting a file on the forge is not built today, and a Desk repository's history is never rewritten. This design
does not build it. It fixes what the large-file store does when it is built, and the one time both must meet.

- **The step.** The forge's forget path takes the file out of the repository's history. For a pointer, the same step
  then deletes the object, at once and not after the 7 days, when no pointer left in that bucket's repositories names
  it. When another path still holds the same bytes, the object stays, and the step names those paths so the person can
  forget them too.
- **The brain's bucket.** A file forgotten out of the brain is looked for only in the `brain` repository. The same
  bytes in an area are another object in the other bucket. They are a Desk file, and the person's to forget there.
- **The time: 30 days.** A deleted object is out of every snapshot of the store within 30 days. The backup command
  removes the DB's dump and the brain's bundle after 30 days. So 30 days after a file is forgotten out of the brain,
  no snapshot, bundle or dump holds the file or its pointer. An install that keeps an area's bundles longer keeps a
  file forgotten out of that area in them for that time. A copy made outside these is outside this design.
- **Work machines.** A fetched copy leaves a work machine within the same 30 days
  ([A work machine's local copy](#a-work-machines-local-copy)).

## Build issues

The four expected issues are re-split into seven. The store's work is three issues, since the Desk and the removal
pass each stand on the first. The rule for a machine away from the core is split from the local copy. They share no
code, and the rule depends on nothing, so it can start at once.

| # | Issue | Depends on | Status |
| --- | --- | --- | --- |
| 1 | **A run's large files.** The store's settings and what the core says at start. Signing, the HEAD, the list and the delete in the core. The pointer, the column `large`, the two new paths of `docs/api/runner.yaml`, the runner's upload of a file over 8 MiB, the commit pass writing pointers, the large answer of the run's file path, `422 pointer_as_file`, and the runner's limit down to 8 MiB on a core with a store, 64 MiB as today without | nothing | built (lina#1588) |
| 2 | **The Desk's large files.** `POST /desk/large-file`, the large answer of `GET /desk/file`, the Desk's limit down to 8 MiB on a core with a store, `--large-files-app`, the CORS test, search and the brain's index skipping pointers, and the app's side | 1 | built (lina#1591) |
| 3 | **What nothing names.** The daily pass over the buckets and staging, which fails closed, the staging limit with `507 staging_full`, emptying `forge/` at start, and the 30 days of the scratch folders | 1 | built (lina#1592) |
| 4 | **Away from the core.** `--hold` and the hold that grows with the run's time, the taking in the poll, the 10-second lost pass narrowed to the runs with no machine, the runner's retry of uploads, `silent_since` and `last seen` on the task's item, and `POST /runs/{run}/cancel` | nothing | built (lina#1593) |
| 5 | **A work machine's local copy.** `lina-runner fetch`, `files/`, `work/large/`, `--disk` and the order of dropping | 1 | built (lina#1594) |
| 6 | **Backups and the check after a restore.** `lina-core storage backup` with `--keep`, its dump of the DB and bundles of the forge, the 30 days of the dump and of the brain's bundle, and `lina-core storage check` | 1 | built (lina#1595) |
| 7 | **Settings and document wording.** `docs/core/README.md` says that storage is three addresses and names the large-file store and a work machine's local copy. `verify.md`, `runner.md` and `desk.md` say what is built | 1 to 6 | built (lina#1596) |

Of the issue's expected list, item 1 became issues 1, 2 and 3. Item 2 became issues 4 and 5. Item 3 became issue 6,
and item 4 became issue 7.

Forgetting gets no issue of its own. Its step is one part of the forge's forget path, to be written into that issue
when it exists. It depends on issue 1.

The core needs no S3 library for issue 1: it already has `hmac`, `sha2` and an HTTP client, and signing is those.
