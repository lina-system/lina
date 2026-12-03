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
is set when the conversation's [`terminal`](terminal.md) shell has it with a value, or, before the conversation ran a
command, when the core's own environment does as a command would see it. When one is not set, the call first asks the
person in the app ([questions.md](../questions.md)), one variable per call, with the choice `Skip`. An answer goes into
the conversation's shell only, so the next commands see it; it is in no stored row, event, log line or result, the
[history](../questions.md#in-the-history) shows only that an answer came, and a restart forgets it with the shell. A
variable still unset is named in `missing_environment_variables`, with a `note` that starts
`Setup needed before using this skill: `, and the skill is returned all the same.
