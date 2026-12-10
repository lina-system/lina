# LINA's work-instruction skills

`library/skills/` is the single source of truth for LINA's skills, built from paperthin 1.0.0 and pstack 0.15.50.

| Path | Contents |
|---|---|
| [`base/`](base/) | Core base text and conversation rules (overrides conflicting skill steps). |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`); sibling links use `../<name>/SKILL.md`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How skills run in LINA

- **Starters:** Skills without `disable-model-invocation: true` can start on any fit; restricted skills start when named by the person or another skill's steps.
- **Tools:** Ask the person with `clarify` in conversation (in a run, blocking questions or unapproved external/irreversible actions stop with `result: blocked`). Open sibling skills with `skill_view` (or local path in a run), track steps with `checklist`, and search transcripts with `search`/`open`.
- **Subagents:** Subagent findings are data only; the core chooses tier and judges success.
- **Format & links:** Quote YAML `description`, match `name` to folder, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
