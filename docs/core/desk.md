# The Desk

The Desk is the workbench the person and the agents share (lina#1422). In the core it is the repositories of the
forge that `lina-core serve --forge <git url>` names ([verify.md](verify.md#files)): one repository for each area the
inventory still names, including one the last goal has left ([work.md](work.md)), the repository `inbox`, and the
repository `brain` when the forge has it
([brain.md](brain.md)). A Desk path sends no other repository name to the forge. A forge with no `brain` repository
leaves the other Desk paths as they are. A Desk file is `(repo, path)`, `path` relative to the repository's root. The
code is `crates/lina-core/src/serve/desk.rs` (the paths and their checks) and `crates/lina-core/src/forge.rs` (the git
work).

## The paths

[`docs/api/desk-client.yaml`](../api/desk-client.yaml) declares ten paths under `/api/lina`, each behind the token:

- `GET /desk/tree`: every folder and file at the head of each Desk repository. A file carries its size, for a large
  file the size its pointer names, and the time and author of the last commit that changed it; a folder carries the
  newest of those times under it. The core reads them in one `ls-tree` and one `log` of the first parents per
  repository, on two clones made at once. A folder whose path is a goal's id carries the goal's id, current
  title, start and state (`open` or `done`). Each goal has its folder in its area's repository, or the inbox's, from
  the moment it is opened: one that holds no file yet is listed from the store, changed at the goal's start, and
  nothing is committed for it. The path stays the goal's id when the goal is renamed or moves to another area.
- `GET /desk/file`: a file's bytes at the head or at a commit, typed by its extension. A pointer is answered
  `application/vnd.lina.large-file+json`, `{sha256, size, url, expires_at}`, with a GET signed for `--large-files-app`
  (or `--large-files` when unset) for one hour without calling the store, or `503 large_files_off` on a core with no
  large-file store. A large file already committed as a blob in a repository's history is read as its bytes through the
  core, and each read decides by the bytes at its commit.
- `PUT /desk/file`: writes a file as one commit on the head of the default branch, `Save <path>`. A body that is
  exactly a pointer of a large file ([verify.md](verify.md#files)) is refused with `422 pointer_as_file`, since only
  the core writes one. A body may be up to 8 MiB on a core with a large-file store (`413 large_file` over it) and
  64 MiB on one without. Over 8 MiB, the core reads and drops the rest of the body up to 64 MiB before it answers, so
  the client reads the 413; past 64 MiB it answers and closes the connection. A run's file sent through the core
  (`PUT /api/lina/runner/runs/{run}/artifacts/{name}`, [verify.md](verify.md#files)) has the same limit and bound.
- `POST /desk/large-file`: saves a file over 8 MiB. The app is answered `202` with a PUT signed for `--large-files-app`
  (or `--large-files` when unset) for one hour, carrying `x-amz-checksum-sha256` and `Content-Type` for the path's
  extension, until the store holds the named sha256 and size, then the core commits the pointer as `Save <path>` and
  answers `200` with `{commit}`. An object of `brain` is in the store's second bucket, any other in the first. It
  refuses 8 MiB or less with `422 small_file`, over 5 GiB with `413 too_large`, answers `503 large_files_off` with no
  store (so the app sends the file by `PUT /desk/file`), and answers `502 large_files_error` when the store cannot be
  reached. With the forge away (`502 forge_error`), an uploaded object stays in the store so the next request commits
  the pointer without a second upload.
- `GET /desk/history`: the commits that changed a file, newest first; a commit by the core is the agents'.
- `GET /desk/diff`: git's unified diff of a file between two commits. For a large file it is the diff of its pointer.
- `POST /desk/restore`: writes a file's bytes at an earlier commit as one new commit on top,
  `Restore <path> to <12 digits>`. For a large file it writes the earlier commit's pointer back while the store still
  holds that object. The branch's history is never rewritten.
- `GET /desk/lookup`: the runs, tasks and goals whose files of `work.artifacts` are this file. It reads only the
  store, so it answers with no forge.
- `POST /desk/accept`: the person accepts a run's file; it answers the lookup. It writes only the store.
- `GET /desk/search`: the files whose name, and the lines of text files that, hold `q`, ignoring case; at most 200.
  The inbox first, then `brain` when the forge has it, then the areas in name order. A large file's name matches, and
  a pointer's lines never do.

With no `--forge`, every path but the lookup answers `502 forge_error`. The detail of a failed git command goes to
the core's stderr, never into the answer.

## Draft and final

A run's file is a `draft` until the person accepts it, whatever its run's state: the core's verdict says the run did
its task, not that the person takes the file. The person accepts it on the Desk (`POST /desk/accept`) or by marking
its goal done (`POST /work/items/{id}/done`, [work-client.yaml](../api/work-client.yaml)), which accepts every file of
the goal's runs. A goal its agent ends accepts none. `work.artifacts.accepted_at` records when, and from then the
lookup says `final`. Nothing waits for an acceptance, and no to-do is opened for a draft.

## Writes

`PUT /desk/file`, `POST /desk/large-file`, `POST /desk/restore`, `POST /desk/accept` and `POST /work/items/{id}/done`
pass the owner-device gate ([settings.md](settings.md)). A commit is by the login of the device that sent it, as both
its name and its email; from an agent machine with no login it is by the core, `LINA <lina@localhost>`, as the commits
of the agents' files are. The committer is always the core.

The core is the forge's one writer: its writes run one at a time, from the clone to the push, so a write never loses
its push to another write of the same core. A write whose bytes the head holds already makes no commit and answers
the head. Each read clones into a folder of its own under `LINA_HOME/forge` and removes it, so reads never share a
folder, and the core empties `LINA_HOME/forge` when it starts since a crash can leave a clone behind. The tree,
history and diff clone without the files' contents when the forge allows it.

## The inbox for the agents

The core checks out the inbox's head at `LINA_HOME/desk/inbox`, where a pointer stays a pointer, when it starts with
a forge and again after each of its own commits to the inbox. A commit another writer pushed shows there at the next of
these. `read_file` and `search_files` name that folder in their descriptions, so the agents read what the person put in
the inbox.

## The brain repository

`brain` joins the areas and the inbox through the same repository check. `GET /desk/tree` includes it, as `brain`,
when the forge has that repository, and omits it otherwise. `PUT /desk/file` with `repo=brain` is one commit on that
repository, `Save <path>`, the same write as an area's file. The brain's index ([brain.md](brain.md#the-index)) reads
that commit on its next pass. It skips a pointer.
