# Permissions (`permissions`)

`crates/lina-core/src/permissions/` decides, before each call of the engine's own tools, whether it runs, is blocked, or waits for the person's answer on an approval card (`host.rs` asks `policy::rule`). This page covers what it does around a terminal command that deletes or writes over files.

## Rules for a terminal command

`policy::command` reads the command text and gives one of four answers:

| Answer | When |
| --- | --- |
| Block | A hard-line rule matches (the root, the home folder or a system folder deleted, a disk formatted, the machine shut down). |
| Card | Any other danger rule matches, or, on a machine whose terminal is not held to its scratch folder, the command writes outside that folder. |
| Keep | Every rule that matches is a delete or a drop of uncommitted changes (`rm -r`, `rm` of a path, `find -delete`, `find -exec rm`, `xargs rm`, `git clean -f`, `git reset --hard`), and nothing in the command reaches another machine or process (`ssh`, `docker`, `tmux`, `eval`, and the rest of the hold's list). |
| Allow | No rule matches. |

A Keep command runs once the core has kept a snapshot of what it may change. When none can be kept, it asks with the same card as before. `policy/must_stop.rs` pins the commands that must keep stopping and the deletes that run on a snapshot.

## Snapshots

What a terminal command changes cannot be known from its text before it runs: a path built in a variable, a script, a pipe, or a program that deletes without `rm`. So before a command it lets run (Allow, Keep, or a card the person approved), the core keeps a snapshot of the scope the command may write, not of its targets (`permissions/keep.rs`):

- **The scope.** The folder the command runs in and each existing path its text names (absolute, under `~`, `$HOME` or `$TMPDIR`, or climbing with `..`), each widened to the top of its git work tree. Reading the text only adds paths to the scope; it never makes a command safe. The scratch folder is left out, since it is disposable, and so is `LINA_HOME`, which holds the core's and the engine's own state, also when the folder the command runs in holds it. A path the command names that holds the store asks instead.
- **Read-only commands keep nothing.** A short list of programs that change nothing (`ls`, `cat`, `grep`, `rg`, `find` without an action, `git status`, `git log`, `git diff` and a few more), with no redirect that writes a file, no substitution and no `bash -c` (`policy/command/scope.rs`).
- **Inside a git work tree.** The changes to tracked files are a stash commit held by `refs/lina/kept/<handle>-<n>`, with the branch and commit HEAD was on. Since that ref lives in the repository, the repository's own `.git` folder goes to the store too, so an undo can rebuild it when the command removed it, or the objects of the kept commit when it pruned them. Every other file, untracked or ignored (a `.env` too), goes to the store. A file the command began or stopped tracking counts as changed, so an undo puts it back after git resets the index. Folders a build or a package manager makes again are left out, except the files in them git tracks, and never the folder the command runs in, a path it names, or a folder on the way to them: `target`, `node_modules`, `.venv`, `venv`, `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`, `dist`, `build`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache`, `.gradle`, `.dart_tool` and `DerivedData`. A repository whose changes cannot be stashed (a merge in conflict) keeps nothing, so the command asks.
- **Elsewhere.** Every file of the scope goes to the store.
- **The store.** Files are kept by content under `LINA_HOME/kept/objects/`, once whatever their name, and each command's manifest (path, kind, mode, size, change time, hash) is `LINA_HOME/kept/snapshots/<handle>.json`. Change time is the file system's (ctime), which any write moves, also one that puts the modification time back; the modification time is kept too, and an undo puts it back. A file whose size, change time, mode and inode match the last manifest of its root (`LINA_HOME/kept/latest/`) is not read again. Nothing is hard-linked or cloned: a link changes with a write in place, and a clone needs a file system that makes one. The store holds the person's files as they were, secrets too, so its folder is readable by its owner alone (`0700`, files `0600`). No agent reads it either: the file tools refuse a path in it and a search through a folder that holds it, and a command is refused when a path it names lies in it, when it searches a folder that holds it, or when it names `kept` from inside `LINA_HOME`. Rows and undo answers name paths, never what a file holds.
- **Limits.** A snapshot holds at most 200,000 files and folders and 2 GiB of kept files (`LINA_KEEP_MOST_FILES`, `LINA_KEEP_MOST_BYTES`). A scope larger than that, or one that would be the root, the home folder or a folder that holds the store, cannot be kept: the command asks on its own card, on the approval floor (`unkept`), since no backup could undo it.

Git calls of the keeper run with none of the core's keys in their environment, and with no fsmonitor or hook. A terminal held to its scratch folder keeps nothing.

## Decision rows

Each snapshot writes a row of `permissions.decisions`: the kind (`kept`), the command, the choice, the rules it met and the scope's roots as evidence, the undo handle, and the time. The core sends nothing to the person for a row. When the command's result line comes back from the engine, or when the turn ends, the core records how each root looks then (`LINA_HOME/kept/snapshots/<handle>.after.json`: each entry's kind, mode, size, change time and inode, and HEAD, branch and index for a work tree), and the handle gets a digest of it.

`POST /api/lina/decisions/{id}/undo` (owner device) undoes a row. It undoes what the command changed and nothing else: each entry that differs between the snapshot and how the command left it goes back as the snapshot holds it, or goes when the command made it, and git puts a work tree back first when the command moved its HEAD, its index or a tracked file. It refuses with `409` and changes nothing when the command has not ended yet, when one of those entries changed again after the command, when a folder it would remove or replace holds anything the command did not leave there, when git puts tracked files back and any file git tracks (in HEAD, in the kept changes or now, also one missing before) changed after the command (the undo would land on a newer change, and the message names the paths), or when the handle is already used up. What changed elsewhere in the scope after the command is left as it is.

The daily removal pass removes snapshots older than 30 days, then the oldest while the store takes more than 20 GiB. Each removal is a `removed` row, and the snapshot and the stored files no other snapshot needs go only after that row is written.
