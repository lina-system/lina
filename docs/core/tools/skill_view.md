# `skill_view`

`skill_view` loads a skill that [`skills_list`](skills_list.md) names. With `name` alone it returns `{"name",
"description", "content", "path", "linked_files"}`: `content` is the whole `SKILL.md` with `${HERMES_SKILL_DIR}` set to
the skill's folder and `${HERMES_SESSION_ID}` to the conversation id, `path` is the folder, and `linked_files` the
skill's other regular files as relative paths, sorted. With `file_path`, a path inside the skill's folder, it returns
that file as `{"name", "file", "content"}`. An absolute path, a `..`, or a path that leaves the folder through a symlink
is refused, as are a missing file, a file that is not UTF-8 text, an unknown name, a skill the agent's role may not
start, which is refused as unknown, and a name two folders of the same tier share: the core refuses to guess and names
both folders.

A skill's frontmatter may list `required_environment_variables`, each a name or a `{name, prompt}` mapping. A variable
is set when the person gave the conversation a value for it: a variable only the core's own environment holds counts as
unset, since a command of a turn on the engine does not see it. When one is not set, the call asks the person with a
card ([questions.md](../questions.md#a-secret-answer)), one variable per call, with the choice `Skip`, and the answer
comes as a new turn. An answer goes into the conversation's shell in the core's memory only, so the engine's commands
for that conversation see it; it is in no stored row, event, log line or result, the [history](../questions.md#in-the-history)
shows only that an answer came, and a restart forgets it with the shell. `Skip` leaves the variable unset and is not
asked again until a restart, unless a call passes `ask`, a list of the skill's variable names, which asks again for each
skipped one named there; the `note` of a skipped variable says so. A variable still unset is named in `missing_environment_variables`, with a `note` that
starts `Setup needed before using this skill: `, and the skill is returned all the same. A variable whose name is not a
shell variable name, or that the conversation's commands depend on (see
[engine.md](../engine.md#the-engines-environment)), is never asked for: the skill is returned with a `note` that the
name cannot be set. Words typed into the conversation do not answer the question; only its card does.
