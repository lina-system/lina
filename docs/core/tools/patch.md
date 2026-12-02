# `patch`

`patch` edits files in place, in one of two modes with one fixed schema. In `replace` mode (the default) it takes `path`,
`old_string`, `new_string` and `replace_all`, and finds the text with fuzzy matching, so small whitespace and indentation
differences do not break it; the result says how many replacements were made and by which strategy. In `patch` mode it
takes a V4A patch (`*** Begin Patch`, `*** Update File:`, `*** Add File:`, `*** Delete File:`, `*** Move File:`) that may
touch several files. Every path is checked and every new content is made in memory before anything is written, so a
refusal, a text that does not match, or an Add of a file that exists changes nothing. The checks and the refusals are
those of [`write_file`](write_file.md): a relative path resolves against the agent's `workdir`, and a write the policy denies
is refused with the reason. An instruction file such as `AGENTS.md`, or a path through `.git` or `.ssh`, asks the person
first; see [Questions](../questions.md). A file that changed after it was checked is not overwritten or deleted: the call
says so and the model reads the file again. Since a failed match quotes the file's nearest lines back, `patch` refuses a file `read_file` refuses (an
environment file or a credential store), and masks secrets in what it quotes as `read_file` does. If a write fails after others went through, the result lists which were
written. The result lists the files modified, created and deleted.

Before its first write of a turn it takes the checkpoint described in [`write_file`](write_file.md#the-checkpoint).
