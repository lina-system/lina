# Built-in library

> Architecture: [Built-in library](../ARCHITECTURE.md#built-in-library)

`library/` holds LINA's certified built-in assets admitted through repository review and checks ([ARCHITECTURE.md](../ARCHITECTURE.md#built-in-library)). Nothing in `library/` is created or modified at runtime; owner settings and custom skills live in core storage.

| Path | Contents |
| --- | --- |
| [`base/`](base/) | Base rules prepended to conversation and goal sessions. Overrides any conflicting playbook or work kit. |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`) currently packaging both playbooks and work kits; sibling links use `../<name>/SKILL.md`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How assets load today

- **Base rules.** Prepended by `lina-core` to the fixed leading prompt of conversation and goal sessions. The core supplies a separate short prompt and brief for a LINA Worker.
- **Playbooks.** Today the core lists skills by agent role for conversations and supplies the library index to goal sessions. The [routing design](../docs/core/talk.md#two-axis-request-routing-and-kind-labels) uses the same playbook parts for all agents. On routed conversation turns only, `talk` combines the work target with the execution method and attaches the matching parts to the turn. The fixed prompt stays unchanged.
- **Work kits (worker runs).** The core selects one version of a kit from `library/skills/` by task kind. The node writes the skill folders outside the checkout. The lead and subagents get the paths in the prompt and use `read` for the bodies. They use `lina_recall` and `lina_open` under the same run claim. See [Worker package](../docs/core/nodes.md#worker-package).
- **Tools.** Ask the owner with `clarify` in conversation; in a worker run, blocking questions or unapproved approval-floor actions stop with `result: blocked`. Open sibling skills with `skill_view` (or a local path inside a run), track steps with `checklist`, and search transcripts with `search`/`open`.
- **Subagents.** Subagent findings are data only; `lina-core` enforces limits and judges completion.
- **Format and links.** Quote YAML `description`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
