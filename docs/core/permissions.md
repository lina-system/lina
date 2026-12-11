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

A Keep command runs once the core has kept a copy of what it deletes. When no copy can be kept, it asks with the same card as before. `policy/must_stop.rs` pins the commands that must keep stopping and the deletes that run on a kept copy.

## Kept copies

Before a command it lets run (Allow, Keep, or a card the person approved) deletes or writes over files, the core keeps a copy under `LINA_HOME/kept/<handle>/` (`permissions/keep.rs`). It names the targets from the command text (`policy/command/reach.rs`):

- **Deletes.** The operands of `rm`, the roots of a `find` that deletes, the roots of a `find` that feeds `xargs rm`, the words an `echo` or a `printf '%s\n'` hands it, split at blanks as `xargs` splits them, the operands written after `rm` itself, what an `ls` hands it (a folder by its entries, which `rm` takes where the command runs), and what `git clean` names in its own dry run with the same force count. Any other `xargs` input, or an `xargs` that splits another way (`-0`, `-d`, `-I`, `-L`), counts as unnamed. A `cp`, `mv` or `install` into a folder keeps the file each matched source would land on. Each is hard-linked when it is on the same file system as `LINA_HOME` and has no other name, so it takes no room, and copied otherwise.
- **Overwrites.** An existing file under a `>`, `>>` or `&>` redirect, a `tee`, `sed -i`, `perl -i` or `ruby -i` operand, or the destination of `cp`, `mv` or `install` (the destination folder itself under `-T`). Each is copied, since a write in place would change a link too.
- **Dropped changes.** `git reset --hard` and `git checkout` keep the repository's uncommitted changes as a stash commit under `refs/lina/kept/<handle>-<n>`, with the branch and commit HEAD was on. A file the index does not track but the commit written out does is copied too, since no stash holds it, and an undo puts it back after the repository. A repository whose changes cannot be stashed (a merge in conflict) keeps nothing, so the command asks. These git calls run with none of the core's keys in their environment, and with no fsmonitor or hook.
- **Unnamed targets.** A command that asked before and names what it changes only through a variable, a substitution or an unknown `xargs` input keeps a copy-on-write clone of the folder it runs in (`cp -c` on macOS, `cp --reflink=always` on Linux). Where the file system makes no clone, the command asks. A command that never asked runs as before.

Nothing in the conversation's scratch folder is kept, since that folder is disposable, and a terminal held to that folder keeps nothing. A keep that would hold more than 100,000 files, copy more than 1 GiB, or reach the home folder, the root or `LINA_HOME/kept` itself keeps nothing, and the command asks.

## Decision rows

Each keep writes a row of `permissions.decisions`: the kind (`kept`), the command, the choice, the rules it met and the kept paths as evidence, the undo handle, and the time. The core sends nothing to the person for a row. When the command's result line comes back from the engine, or when the turn ends, the handle records a print of each kept path (names, kinds, sizes, modes and change times; HEAD and status for a repository).

`POST /api/lina/decisions/{id}/undo` (owner device) undoes a row: it puts each kept copy back to its path and writes an `undone` row. It refuses with `409` and changes nothing when the command has not ended yet, when a kept path no longer matches its print (the undo would land on a newer change, and the message names the paths), or when the handle is already used up.

The daily removal pass removes kept copies older than 30 days, then the oldest while all copies take more than 20 GiB. Each removal is a `removed` row, and the copy's files go only after that row is written.
