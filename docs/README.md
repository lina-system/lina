# LINA documentation map

Start with the question you need to answer. The manifesto sets the purpose. The architecture defines what the system must guarantee. Both require the owner's approval to change. Agent roles and workflows apply those principles to product design and follow the regular review process.

| Question | English | 한국어 |
| --- | --- | --- |
| Why does LINA exist? | [Manifesto](MANIFESTO.md) | [선언문](MANIFESTO.ko.md) |
| What must the system guarantee? | [Architecture](ARCHITECTURE.md) | [아키텍처](ARCHITECTURE.ko.md) |
| Who am I talking to, who can help, and who owns the result after a handoff? | [Agent roles](AGENT-ROLES.md) | [에이전트 역할](AGENT-ROLES.ko.md) |
| How does LINA plan, hand off, and verify work? | [Workflows](WORKFLOWS.md) | [워크플로](WORKFLOWS.ko.md) |

If an example conflicts with the architecture, follow the architecture. Examples illustrate the design. Check the relevant implementation and tests before relying on a capability. Track gaps in issues.

- To assign work, use the [assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md)). To write a reusable entry, use the [library guide](../library/LIBRARY-GUIDE.md) ([한국어](../library/LIBRARY-GUIDE.ko.md)).
- For a code change, find the matching architecture section below. Read its **Primary** documents first. **Supplementary** links lead to related contracts and examples.
- For the app, start with [design notes](design/README.md). For a service interface, check the [core](core/README.md) and [API schemas](api/).
- To submit a change, follow [delivery](development/delivery.md) and [CI checks](development/ci.md). For a release, see [versioning](development/versioning.md) and [release notes](releases/). To run a server, see [installation and upgrades](operations/install.md).

## Work, knowledge, and client contract

- **Primary:** [docs/core/goals.md](core/goals.md), [docs/core/pages.md](core/pages.md), [docs/core/routines.md](core/routines.md), [docs/core/storage.md](core/storage.md), [docs/core/views.md](core/views.md)
- **Supplementary:** [docs/core/channels.md](core/channels.md), [docs/api/goals.yaml](api/goals.yaml), [docs/api/platform.yaml](api/platform.yaml)
- Product loop across goals, Desk, Brain, Forge, automations, external channel ingestion, proactive notices, feed, and world timeline.

## Client-core UX contract

- **Primary:** [docs/design/cards.md](design/cards.md), [docs/design/chat.md](design/chat.md), [docs/design/web-app.md](design/web-app.md)
- **Supplementary:** [docs/core/goals.md#questions-nobody-answers](core/goals.md#questions-nobody-answers), [docs/core/talk.md](core/talk.md), [docs/core/README.md#telegram-bridge-lina-telegram](core/README.md#telegram-bridge-lina-telegram), [docs/api/talk.yaml](api/talk.yaml), [docs/api/goals.yaml](api/goals.yaml), [docs/api/world.yaml](api/world.yaml), [docs/api/permissions.yaml](api/permissions.yaml), [docs/api/platform.yaml](api/platform.yaml)
- Visual card and chat layout rules in `docs/design/`; core-side completion, unanswered-question, kind-label, and input-normalization contracts in `docs/core/` and `docs/api/`.

## Runtime layout

- **Primary:** [docs/core/README.md](core/README.md), [app/README.md](../app/README.md), [app/native/README.md](../app/native/README.md), [engine/README.md](../engine/README.md)
- **Supplementary:** [docs/operations/install.md](operations/install.md), [helper/macos/README.md](../helper/macos/README.md), [docs/core/mock.md](core/mock.md)
- Entry points for `lina-core`, `lina-server`, `lina-engine`, `lina-app`, native apps, `lina-telegram`, `lina-helper`, and the Magpie gateway.

## Storage layout

- **Primary:** [docs/core/storage.md](core/storage.md), [docs/store.md](store.md)
- Three-store placement, Forge, large-file store, backups, and consistency checks (`storage.md`); PostgreSQL schemas, RLS, and migrations (`store.md`).

## Device and execution boundaries

- **Primary:** [helper/macos/README.md](../helper/macos/README.md), [docs/core/machines.md](core/machines.md)
- **Supplementary:** [docs/core/README.md#owner-client-gate](core/README.md#owner-client-gate), [docs/core/nodes.md](core/nodes.md), [app/README.md](../app/README.md)
- Owner-device screen control (`lina-helper`), owner-client authentication gate, client/helper/node role separation, and upkeep of the person's machines from one roster (`machines.md`).

## Concurrency and failure recovery

- **Primary:** [docs/core/README.md](core/README.md), [docs/core/talk.md](core/talk.md)
- **Supplementary:** [docs/core/engine.md#process-isolation-and-lina-entry](core/engine.md#process-isolation-and-lina-entry), [docs/store.md](store.md)
- Single-core exclusive lock, event `seq` stream, `ETag`/`If-Match` settings locking (`core/README.md`); turn serialization, steering, and startup recovery (`core/talk.md`).

## Core domains

- **Primary:** [docs/core/talk.md](core/talk.md), [docs/core/goals.md](core/goals.md), [docs/core/model-uses.md](core/model-uses.md), [docs/core/pages.md](core/pages.md), [docs/core/learn.md](core/learn.md), [docs/core/channels.md](core/channels.md), [docs/core/world.md](core/world.md), [docs/core/permissions.md](core/permissions.md), [How agents work together](AGENT-ROLES.md) ([한국어](AGENT-ROLES.ko.md)), [Assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md))
- **Supplementary:** [docs/store.md#schemas](store.md#schemas), [docs/core/voice.md](core/voice.md), [docs/api/talk.yaml](api/talk.yaml), [docs/api/goals.yaml](api/goals.yaml), [docs/api/world.yaml](api/world.yaml), [docs/api/permissions.yaml](api/permissions.yaml)
- Logical module and schema contracts for `talk`, `goals`, `memory` (`pages.md`, `channels.md`), `world`, and `permissions`. The role guide distinguishes responsibility for a result from proposed ways to consult another agent.

## Core domain rules

- **Primary:** [docs/core/permissions.md](core/permissions.md), [docs/core/spend.md](core/spend.md), [docs/core/secrets.md](core/secrets.md), [docs/core/channels.md](core/channels.md)
- **Supplementary:** [docs/core/README.md#shared-core-platform](core/README.md#shared-core-platform), [docs/core/pages.md](core/pages.md), [docs/design/cards.md#questions-and-approvals](design/cards.md#questions-and-approvals), [docs/api/platform.yaml](api/platform.yaml), [docs/api/permissions.yaml](api/permissions.yaml)
- Shared core platform separation, approval-floor and snapshot/undo rules, secret isolation and redaction, memory trust grades, lineage cascade, and `leave-out`/`roster` rules.

## Sessions and execution flow

- **Primary:** [docs/core/engine.md](core/engine.md)
- **Supplementary:** [engine/README.md](../engine/README.md), [docs/core/goals.md](core/goals.md), [docs/core/talk.md](core/talk.md), [docs/core/mock.md](core/mock.md)
- `lina-engine` wire v1 protocol, [subagents](core/engine.md#subagents), `env_clear` process isolation, session files, and database cut-over runbook.

## Nodes and workers

- **Primary:** [docs/core/nodes.md](core/nodes.md), [docs/core/preview.md](core/preview.md)
- **Supplementary:** [docs/api/platform-node.yaml](api/platform-node.yaml), [docs/core/secrets.md#worker-runs-and-current-limits](core/secrets.md#worker-runs-and-current-limits)
- `lina-node` join/poll protocol, placement, worker runs, confinement, leases, and pre-egress secret scanning.

## Built-in library

- **Primary:** [library/README.md](../library/README.md)
- **Supplementary:** [library/base/how-lina-works.md](../library/base/how-lina-works.md), [library/base/talking-to-the-person.md](../library/base/talking-to-the-person.md), [library/base/cards-and-questions.md](../library/base/cards-and-questions.md), [Two-axis routing](core/talk.md#two-axis-request-routing-and-kind-labels), [permissions](core/permissions.md)
- Certified built-in assets across four layers: base rules, composable playbooks, work kits, and official scenarios ([scenario review](../library/README.md#scenario-review)).

## Optional extensions (connectors, plugins, and custom skills)

- **Primary:** [docs/core/mcp.md](core/mcp.md)
- MCP server connectors and per-agent allowlists; third-party plugins and owner custom skills are tracked in follow-up milestones.

## Development and evaluation tools

- [docs/core/mock.md](core/mock.md): `lina-mock-magpie` scripted gateway and `scripts/mock-core.sh`
- [docs/core/voice.md](core/voice.md): `lina-core voice check` offline persona evaluation harness
- [docs/core/grade.md](core/grade.md): `lina-core goals grade` real checks and blind review of hard goals
- [docs/core/browser.md](core/browser.md): `tests/browser` fixture task suite and scorer for the browser host
- [docs/core/bench.md](core/bench.md): `turn_path` benchmark of turn, first-text, tool, search and engine-start latency

## Operations and delivery

- [docs/operations/install.md](operations/install.md): installing and upgrading `lina-server`
- [docs/development/ci.md](development/ci.md): GitHub Actions workflows, required checks, and anti-slop lint rules
- [docs/development/delivery.md](development/delivery.md): issue, pull request, review, and merge-queue process
- [docs/development/versioning.md](development/versioning.md): alpha version scheme, release checklist, and version pins
- [docs/licenses.md](licenses.md): AGPL-3.0 licensing and inherited third-party notices
- [docs/operations/upgrade-domain-names.md](operations/upgrade-domain-names.md): one-time upgrade notes from `v0.0.1-alpha.1`
- [docs/design/README.md](design/README.md): rules for authoring design notes under `docs/design/` and `docs/core/`

Run `python3 scripts/ci/check_arch_doc_links.py` after editing the map. It checks the architecture editions for matching line counts, heading positions, and links. Each mapped section ends with a link here. Each **Primary** document links back through its `> Architecture:` header. The design principles and the `Library and extensions` heading span multiple sections and have no single implementation document.
