# Tools

Migration `0040_core_tool_calls.sql` adds `memory.tool_calls`.

| Table | What it holds |
| --- | --- |
| `memory.tool_calls` | one tool call of a round, by conversation and call id, with its turn and state: `staged`, `done` or `unknown`. Its result is the call's tool row in `memory.messages` |

## The tool round

Each request offers the core's own tools, one section each under [The tools](#the-tools). A reply that ends with tool calls is a round. A
reply whose arguments are not all JSON (empty arguments count as `{}`) is neither stored nor run, and the model is asked
again; the third such reply in a row is stored with `{}` in place of each invalid call's arguments, and each call gets
an error result without running. Of identical calls, same name and same arguments in any key order, the first is kept.
One transaction then stores the reply's messages as assistant rows, with the kept calls in the last one's `tool_calls`
(an empty row carries them when the reply said nothing), and stages each call in `memory.tool_calls`; this happens
before any tool runs. A call id the conversation already has is not run again: one that is `done` gets its stored
result, any other gets an `outcome_unknown` error. The other calls run, together unless one writes a path another
touches, and one transaction stores every result as a row with role `tool`, its `tool_call_id`, `tool_name` and the
result's JSON as content, in the order of the reply, and sets each staged call `done`. The next request is read from the
store again, so it carries both. A result over its tool's budget, or the largest results of a round over 200,000
characters, are saved under `LINA_HOME/tool-results` and the model reads a preview with the saved path. When the same
call, same tool and arguments, fails or gives the same result five times in a row, the turn ends with a plain reply that
says so, stored and streamed as its final answer. The final answer, a reply with no calls, completes the turn as in
[How a turn is stored](talk.md#how-a-turn-is-stored),
and the turn's usage is that of its last call. A turn that fails mid-round keeps its rows, but no
later request carries them, and its staged calls become `unknown`; the history shows the owner's messages and the
assistant rows with text of complete and interrupted turns, never a tool row.

## The tools

### `patch`

`patch` edits files in place, in one of two modes with one fixed schema. In `replace` mode (the default) it takes `path`,
`old_string`, `new_string` and `replace_all`, and finds the text with fuzzy matching, so small whitespace and indentation
differences do not break it; the result says how many replacements were made and by which strategy. In `patch` mode it
takes a V4A patch (`*** Begin Patch`, `*** Update File:`, `*** Add File:`, `*** Delete File:`, `*** Move File:`) that may
touch several files. Every path is checked and every new content is made in memory before anything is written, so a
refusal, a text that does not match, or an Add of a file that exists changes nothing. The checks and the refusals are
those of [`write_file`](#write_file): a relative path resolves against the agent's `workdir`, and a write the policy denies
is refused with the reason. An instruction file such as `AGENTS.md`, or a path through `.git` or `.ssh`, asks the person
first; see [Questions](questions.md). A file that changed after it was checked is not overwritten or deleted: the call
says so and the model reads the file again. Since a failed match quotes the file's nearest lines back, `patch` refuses a file `read_file` refuses (an
environment file or a credential store), and masks secrets in what it quotes as `read_file` does. If a write fails after others went through, the result lists which were
written. The result lists the files modified, created and deleted.

### `read_file`

`read_file` resolves a relative path against the agent's `workdir`, never the core's own directory. It refuses,
with the reason and without reading, an environment file such as `.env`, a credential store under `LINA_HOME`
(and under each of its profiles), and a device file. What it does read has secrets masked before the model sees it.
A private key block is masked on every line it touches, whichever part of it a page holds.

### `write_file`

`write_file` writes the whole content of a file, creating missing folders. A relative path resolves against the agent's
`workdir`. It refuses, with the reason and before writing a byte, a path in a system folder such as `/etc`, a credential
under the person's home (`~/.ssh`, `~/.aws`, `.netrc` and similar), and a credential or session store under `LINA_HOME`
and each of its profiles. A path is judged after its symlinks are followed, each before a later `..`; a path through a symlink that leads nowhere is refused, and so is a target that is not a regular file (a directory, FIFO, socket or device, or a `/proc` file that never ends), before anything is read. A file a patch moves keeps its mode. A write to an instruction file (`AGENTS.md`,
`CLAUDE.md`, `SOUL.md`, `.cursorrules`, in any folder and any case) or through `.git` or `.ssh` asks the person first,
and the file is not touched until the person approves; a rejection reaches the model as a refusal. The content goes to a
temporary file in the same folder and is renamed over the target, so a reader sees the old file or the new one, and an
existing file keeps its mode. If the file appeared, vanished or changed between the check and the rename, nothing is
written and the model is told to read the file again. The result gives `bytes_written` and the path written.

Before the first write of a turn, `patch` and `write_file` take a Git checkpoint of the agent's `workdir`: a commit on the
`checkpoint` branch of a shadow repository at `LINA_HOME/checkpoints/<sha256 of the folder's canonical path>`, which
leaves the folder's own `.git` alone. The folder's `.gitignore` applies, and build output, caches, binaries, `.env` files and
logs are left out. A folder of more than 50,000 files is not checkpointed, and a checkpoint that fails never stops the
write. To get a file back as it was:

```sh
git --git-dir "$LINA_HOME/checkpoints/<hash>" --work-tree <workdir> checkout checkpoint -- <path>
```
