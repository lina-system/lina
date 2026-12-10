# LINA's work-instruction skills

`library/skills/` is where LINA's skills are edited. A code kit is given to a run from `library/skills`, by the task's kind of work (#538).

| Path | Contents |
|---|---|
| [`base/`](base/) | Core base text and conversation rules (overrides conflicting skill steps). |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`); sibling links use `../<name>/SKILL.md`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How skills run in LINA

- **Conversation.** A skill a conversation agent may start is scoped by that agent's role.
- **Workflow.** The router loads a workflow when it picks that workflow's label (#537).
- **Kit.** A kit is given by the task's kind of work. No role rule applies to it, and `disable-model-invocation` is not read on its skills.
- **Tools:** Ask the person with `clarify` in conversation (in a run, blocking questions or unapproved external/irreversible actions stop with `result: blocked`). Open sibling skills with `skill_view` (or local path in a run), track steps with `checklist`, and search transcripts with `search`/`open`.
- **Subagents:** Subagent findings are data only; the core chooses tier and judges success.
- **Format & links:** Quote YAML `description`, match `name` to folder, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
