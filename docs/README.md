# LINA documentation map

The manifesto sets the purpose, and only the owner approves a change to it. Agent roles describe how several agents work together and who answers for a result. They follow the regular review process. The [decision records](decisions/README.md) hold the lasting boundaries, among them [five rules against over-engineering](decisions/0004-personal-and-team-authority.md#the-constitution), and each module's documents hold its rules.

| Question | English | 한국어 |
| --- | --- | --- |
| Why does LINA exist? | [Manifesto](MANIFESTO.md) | [선언문](MANIFESTO.ko.md) |
| Who am I talking to, who can help, and who owns the result after a handoff? | [Agent roles](AGENT-ROLES.md) | [에이전트 역할](AGENT-ROLES.ko.md) |

If an example conflicts with the manifesto or a decision record, follow the manifesto or the record. Check the implementation and tests before relying on a capability. Track gaps in issues.

| Task | Start here |
| --- | --- |
| Find a design goal, what is missing and how to verify it | [Design map](DESIGN-MAP.md) · [Cards](../.design-map/map.json) · [Policy](../.design-map/POLICY.md) · [What cannot run yet](development/not-running-yet.md) |
| Understand why a design choice was made | [Design decision records](decisions/README.md) |
| Meet the engines behind the agents | [Psyche System](../README.md#psyche-system) · [What exists today](https://github.com/thisisjun786/psyche#what-exists-today) |
| Find the responsible module | [Product modules](#product-modules) · [Module names](development/modules.md) · [Shared contracts](#shared-contracts) |
| Follow a request | [Agents](#agents) · [Agent runtime](#agent-runtime-icarus) · [Verification](#from-request-to-verification) |
| Trace a memory or simulated event | [Cognition](#cognition-engine-atropos) · [World simulation](#world-engine-clotho) · [Access](#authority-and-recovery) |
| Identify a program or store | [Apps](#apps) · [Services](#services) · [Storage](#storage-mnemosyne) |
| Give an agent a specific assignment | [Assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md)) |
| Add a reusable method to Themis | [Themis guide][guide] ([한국어][guide-ko]) |
| Design a screen or workflow | [Design guide](../DESIGN.md) · [UX laws](design/ux-laws.md) · [Design](design/README.md) · [Apps](#apps) · [Themis](#library) |
| Submit or operate a change | [Development](development/README.md) · [Server operations](operations/README.md) · [Releases](releases/README.md) |

## Product modules

The [module map](development/modules.md) distinguishes LINA source from shared code in Psyche. Links to Psyche point to the revision that holds the moved code and documentation. Psyche is `PIERIA · KERNEL`, `MOIRAI · AGENT ENGINES` and `GAIA · FOUNDATION ENGINES`: one kernel, two engines and twelve modules ([LINA 0001](decisions/0001-lina-is-a-product-on-psyche.md)). The linked revision still uses earlier names, such as Moirai for Atropos, Cradle for Clotho and Larnax for Themis.

- **Primary:** [Core server](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md)
- [Module names](development/modules.md) · [Module boundaries](#shared-contracts) · [API index](api/README.md)

### Core

- **Primary:** [Core module](../core/README.md) · [Conversation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) · [Turns in the new core](core/talk.md) · [Goals and evidence](core/goals.md) · [Multi-step goals](design/multi-step-execution.md) · [External messages](core/channels.md) · [Capture](core/capture.md) · [Permissions](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) · [Views](core/views.md)
- [Goal API](../contracts/openapi/goals.yaml) · [Conversation API](../contracts/openapi/talk.yaml) · [Core data](store.md#schemas) · [Voice evaluation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/voice.md)

### Agents

- **Primary:** [Agent roles](AGENT-ROLES.md) · [에이전트 역할](AGENT-ROLES.ko.md) · [Agents module](../agents/README.md) · [Assignments](design/agent-roles-guide.md) · [역할 배정](design/agent-roles-guide.ko.md) · [Request routing](core/kinds.md) · [Multi-agent routing](design/multi-agent-routing.md) · [Routines](core/routines.md)

### Agent runtime (Icarus)

- **Primary:** [Execution protocol](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) · [Model selection](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/model-uses.md) · [Runtime workspace in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/agent-runtime/README.md)
- [Subagents](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#subagents) · [Process isolation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#process-isolation-and-lina-entry) · [Test gateway](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mock.md)

### Cognition engine (Atropos)

- **Primary:** [Cognition engine in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/cognition-engine/README.md) · [Memory and Brain](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md) · [Information feed](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/feed.md) · [Learning](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/learn.md) · [Ontology](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md)
- [Briefings](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#frozen-session-briefing) · [Source records](core/channels.md)

### World engine (Clotho)

- **Primary:** [Identity and world simulation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md)
- [World API](../contracts/openapi/world.yaml) · [Memory](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md)

### Storage (Mnemosyne)

- **Primary:** [Storage module in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/README.md) · [Files and backup](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md) · [Database](store.md)
- [Deployment](operations/install.md)

### Apps

- **Primary:** [Web client](../apps/README.md) · [Native clients](../apps/native/README.md) · [Chat](design/chat.md) · [Web screens](design/web-app.md) · [Cards](design/cards.md) · [UX laws](design/ux-laws.md) · [Views](core/views.md)
- [Pending questions](core/goals.md#questions-nobody-answers) · [Sending to a goal](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#message-destinations)

### Services

- **Primary:** [Services module](../services/README.md) · [Worker nodes](core/nodes.md) · [Machines](core/machines.md) · [Previews](core/preview.md) · [Helper](../services/helper/macos/README.md) · [Bridges](core/channels.md)
- [Node API](../contracts/openapi/platform-node.yaml) · [Telegram bridge](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#telegram-bridge-lina-telegram) · [Screen access](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#owner-client-gate)

### Shared contracts

- **Primary:** [Frame protocol](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) · [Server API](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) · [Event stream](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/events.md) · [Contracts module](../contracts/README.md)
- [Platform](../contracts/openapi/platform.yaml) · [Permissions](../contracts/openapi/permissions.yaml) · [Goals](../contracts/openapi/goals.yaml) · [Memory](../contracts/openapi/memory.yaml) · [Nodes](../contracts/openapi/platform-node.yaml)

### Library

Psyche maintains Themis (earlier Larnax), the library of reusable methods.

- **Primary:** [Built-in assets](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md) · [External connectors](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mcp.md)
- [Themis guide][guide] · [테미스 작성 기준][guide-ko] · [Scenarios](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md#scenario-review) · [Routing](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#two-axis-request-routing-and-kind-labels)

[guide]: https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md
[guide-ko]: https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.ko.md

## From request to verification

- **Primary:** [Goal completion](core/goals.md) · [Conversation turns](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) · [Routine results](core/routines.md)
- [Worker grants](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md#worker-runs-and-current-limits)

## Authority and recovery

- **Primary:** [Grants](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) · [Budgets](core/spend.md) · [Secrets](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md) · [Domain strings and signatures](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/crypto.md) · [Recovery](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) · [Backup](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md)
- [Approval cards](design/cards.md#questions-and-approvals) · [Permission API](../contracts/openapi/permissions.yaml) · [Recovery](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md)

## Development and evaluation tools

- Follow [delivery](development/delivery.md) for issues and pull requests. Use [CI](development/ci.md) to find required checks.
- Choose an [evaluation tool](development/README.md#evaluation-tools) for scripted runs, voice, goal verification, browser tasks, or turn latency.
- After changing this map, [check the links in both directions](development/README.md#check-the-documentation-map).
- [Review documentation changes offline](development/docs-viewer.md) in Korean or English.

## Operations and delivery

- [Install or upgrade a server](operations/install.md). See [server operations](operations/README.md) for backups and recovery.
- Follow [versioning](development/versioning.md) to prepare a release. Check [licenses](licenses.md) for third-party notices.

Older links for [delivery](delivery.md), [versioning](versioning.md), and the [domain name upgrade](upgrade-domain-names.md) point to the current guides.
