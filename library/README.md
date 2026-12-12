# Built-in library

> Architecture: [Built-in library](../ARCHITECTURE.md#built-in-library)

`library/` holds LINA's certified built-in assets admitted through repository review and checks ([ARCHITECTURE.md](../ARCHITECTURE.md#built-in-library)). Nothing in `library/` is created or modified at runtime; owner settings and custom skills live in core storage.

| Path | Contents |
| --- | --- |
| [`base/`](base/) | Base rules prepended to conversation and goal sessions. Overrides any conflicting playbook or work kit. |
| [`workflows/index.yaml`](workflows/index.yaml), [`workflows/how/`](workflows/how/), [`workflows/what/`](workflows/what/) | The methods and targets a request is sorted by (#522, #537): one table of each key, its wording, and its label pieces, and a file of text for each method and each target. `lina-core` compiles them in at build time; the `kind` tool of a conversation turn names a method (required) and a target (optional) and hands back the composed playbook. |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`) holding role-scoped skills, worker skills, and the thinking skills translated into `library/workflows/`; sibling links use `../<name>/SKILL.md`. |
| [`kits/`](kits/) | One folder per kind of work, holding the kit's manifest and sample config ([format](kits/README.md)). A kit's skills and code stay in `skills/`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How assets load today

- **Base rules.** Prepended by `lina-core` to the fixed leading prompt of conversation and goal sessions. Worker runs do not receive them today: the node builds the worker brief from the task, its guidance and the work kit (#163 moves workers onto a `lina-engine` bundle).
- **Playbooks.** For a conversation turn, `talk` combines the work target with the execution method: when the `kind` tool names a method and an optional target, the matching parts of `library/workflows/` (the same for all agents, compiled into `lina-core`) come back as that tool call's result and stay on the turn, and the fixed prompt stays unchanged ([docs/core/kinds.md](../docs/core/kinds.md), [docs/core/talk.md](../docs/core/talk.md#two-axis-request-routing-and-kind-labels)). The core also lists skills by agent role for conversations, loadable on demand with `skill_view`, and supplies the library index to goal sessions.
- **Work kits (worker runs).** A work kit is assigned to a worker run from `library/skills/` by task kind (#538). No agent role rule applies to it, and `disable-model-invocation` is ignored on work-kit skills. A kit declares what it needs and may do in `kits/<kind>/manifest.yaml`, which the core parses from the text its build holds ([kits/README.md](kits/README.md)).
- **Tools.** Ask the owner with `clarify` in conversation; in a worker run, blocking questions or unapproved approval-floor actions stop with `result: blocked`. Open sibling skills with `skill_view` (or a local path inside a run), track steps with `checklist`, and search transcripts with `search`/`open`.
- **Subagents.** Subagent findings are data only; `lina-core` enforces limits and judges completion.
- **Format and links.** Quote YAML `description`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
