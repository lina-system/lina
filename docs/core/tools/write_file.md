# `write_file`

`write_file` writes the whole content of a file, creating missing folders. A relative path resolves against the agent's
`workdir`. It refuses, with the reason and before writing a byte, a path in a system folder such as `/etc`, a credential
under the person's home (`~/.ssh`, `~/.aws`, `.netrc` and similar), and a credential or session store under `LINA_HOME`
and each of its profiles. A path is checked after its symlinks are followed, each before a later `..`; a path through a symlink that leads nowhere is refused, and so is a target that is not a regular file (a directory, FIFO, socket or device, or a `/proc` file that never ends), before anything is read. A file a patch moves keeps its mode. A write to an instruction file (`AGENTS.md`,
`CLAUDE.md`, `SOUL.md`, `.cursorrules`, in any folder and any case) or through `.git` or `.ssh` asks the person first,
and the file is not touched until the person approves; a rejection reaches the model as a refusal. The content goes to a
temporary file in the same folder and is renamed over the target, so a reader sees the old file or the new one, and an
existing file keeps its mode. If the file appeared, vanished or changed between the check and the rename, nothing is
written and the model is told to read the file again. The result gives `bytes_written` and the path written.

## The checkpoint

Before the first write of a turn, `patch` and `write_file` take a Git checkpoint of the agent's `workdir`: a commit on the
`checkpoint` branch of a shadow repository at `LINA_HOME/checkpoints/<sha256 of the folder's canonical path>`, which
leaves the folder's own `.git` alone. The folder's `.gitignore` applies, and build output, caches, binaries, `.env` files and
logs are left out. A folder of more than 50,000 files is not checkpointed, and a checkpoint that fails never stops the
write. To get a file back as it was:

```sh
git --git-dir "$LINA_HOME/checkpoints/<hash>" --work-tree <workdir> checkout checkpoint -- <path>
```
