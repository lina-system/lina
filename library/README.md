# Built-in library

`library/` holds LINA's certified built-in assets admitted through repository review and checks ([ARCHITECTURE.md](../ARCHITECTURE.md#built-in-library)). Nothing in `library/` is created or modified at runtime; owner settings and custom skills live in core storage.

| Path | Contents |
| --- | --- |
| [`base/`](base/) | Base rules prepended to conversation and goal sessions. Overrides any conflicting playbook or work kit. |
| [`workflows/index.yaml`](workflows/index.yaml), [`workflows/how/`](workflows/how/), [`workflows/what/`](workflows/what/) | The methods and targets a request is sorted by (#522, #537): one table of each key, its wording, and its label pieces, and a file of text for each method and each target. `lina-core` compiles them in at build time; the `kind` tool of a conversation turn names a method (required) and a target (optional) and hands back the composed playbook. |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`) holding role-scoped skills, worker skills, and the thinking skills translated into `library/workflows/`; sibling links use `../<name>/SKILL.md`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How assets load today

- **Base rules.** Prepended by `lina-core` to the fixed leading prompt of conversation and goal sessions. Worker runs do not receive them today: the node builds the worker brief from the task, its guidance and the work kit (#163 moves workers onto a `lina-engine` bundle).
- **Playbooks (conversation turns).** Composed from `library/workflows/` (shared across all agents, compiled into `lina-core`) when the `kind` tool names a method and an optional target, and stored as that tool call's result on the turn ([docs/core/kinds.md](../docs/core/kinds.md)). Role-scoped skills in `library/skills/` remain loadable on demand with `skill_view`.
- **Work kits (worker runs).** A work kit is assigned to a worker run from `library/skills/` by task kind (#538). No agent role rule applies to it, and `disable-model-invocation` is ignored on work-kit skills.
- **Tools.** Ask the owner with `clarify` in conversation; in a worker run, blocking questions or unapproved approval-floor actions stop with `result: blocked`. Open sibling skills with `skill_view` (or a local path inside a run), track steps with `checklist`, and search transcripts with `search`/`open`.
- **Subagents.** Subagent findings are data only; `lina-core` enforces limits and judges completion.
- **Format and links.** Quote YAML `description`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
