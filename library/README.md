# Built-in library

> Architecture: [Built-in library](../ARCHITECTURE.md#built-in-library)

`library/` holds LINA's certified built-in assets admitted through repository review and checks ([ARCHITECTURE.md](../ARCHITECTURE.md#built-in-library)). Nothing in `library/` is created or modified at runtime; owner settings and custom skills live in core storage.

| Path | Contents |
| --- | --- |
| [`base/`](base/) | Base rules prepended to conversation and goal sessions. Overrides any conflicting playbook or work kit. |
| [`skills/`](skills/) | Flat skill folders (`SKILL.md`, `scripts/`, `references/`) currently packaging both playbooks and work kits; sibling links use `../<name>/SKILL.md`. |
| [`kits/`](kits/) | One folder per kind of work, holding the kit's manifest and sample config ([format](kits/README.md)). A kit's skills and code stay in `skills/`. |
| [`NOTICES.md`](NOTICES.md) | Pinned upstream commits and full MIT notices (mirrored in `LICENSES/`). |

## How assets load today

- **Base rules.** Prepended by `lina-core` to the fixed leading prompt of conversation and goal sessions. Worker runs do not receive them today: the node builds the worker brief from the task, its guidance and the work kit (#163 moves workers onto a `lina-engine` bundle).
- **Playbooks.** Today the core lists skills by agent role for conversations and supplies the library index to goal sessions. The [routing design](../docs/core/talk.md#two-axis-request-routing-and-kind-labels) uses the same playbook parts for all agents. On routed conversation turns only, `talk` combines the work target with the execution method and attaches the matching parts to the turn. The fixed prompt stays unchanged.
- **Task handoff.** A run's brief opens with the task's handoff contract: the kind of work, what to reach, the done-when, the proof to bring, the outward steps allowed, and the repository and base ([docs/core/goals.md](../docs/core/goals.md#task-handoff-and-proof)). It names no playbook: the worker picks its own from its work kit.
- **Work kits (worker runs).** A work kit is assigned to a worker run from `library/skills/` by task kind (#538). No agent role rule applies to it, and `disable-model-invocation` is ignored on work-kit skills. A kit declares what it needs and may do in `kits/<kind>/manifest.yaml`, which the core parses from the text its build holds ([kits/README.md](kits/README.md)).
- **Tools.** Ask the owner with `clarify` in conversation; in a worker run, blocking questions or unapproved approval-floor actions stop with `result: blocked`. A conversation agent opens a sibling skill with `skill_view`, and a worker run reads it at its path with `read`. Track steps with `todo`, and search records with `search`/`open` (`lina_recall`/`lina_open` in a worker run).
- **Subagents.** Subagent findings are data only; `lina-core` enforces limits and judges completion.
- **The code kit.** [`kits/code/`](kits/code/) holds its manifest, adapter page and agent. A code run gets every folder in `skills/` except the manifest's lists: `on_request` skills come only when the task names them, and `never` skills, meant for a machine's human user, never reach a run. The worker prompt carries `follow-playbook` and then the adapter page, which wins where they differ.
- **Format and links.** Quote YAML `description`, match `name` to the folder name, and keep `## Workflow` calls acyclic (`## Rules` mentions are non-blocking).
