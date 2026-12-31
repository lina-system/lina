# LINA documentation map

The manifesto sets the purpose. The architecture defines what the system must guarantee. Both require the owner's approval to change. Agent roles and workflows apply those principles to product design and follow the regular review process.

| Question | English | 한국어 |
| --- | --- | --- |
| Why does LINA exist? | [Manifesto](MANIFESTO.md) | [선언문](MANIFESTO.ko.md) |
| What must the system guarantee? | [Architecture](ARCHITECTURE.md) | [아키텍처](ARCHITECTURE.ko.md) |
| Who am I talking to, who can help, and who owns the result after a handoff? | [Agent roles](AGENT-ROLES.md) | [에이전트 역할](AGENT-ROLES.ko.md) |
| When does LINA start a goal, coordinate work, and verify the result? | [Workflows](WORKFLOWS.md) | [워크플로](WORKFLOWS.ko.md) |

If an example conflicts with the architecture, follow the architecture. Check the implementation and tests before relying on a capability. Track gaps in issues.

| Task | Start here |
| --- | --- |
| Find a design goal, what is missing and how to verify it | [Design map](DESIGN-MAP.md) · [Cards](../.design-map/map.json) · [Policy](../.design-map/POLICY.md) · [What cannot run yet](development/not-running-yet.md) |
| Understand why a design choice was made | [Design decision records](decisions/README.md) |
| Meet the engines behind the agents | [Psyche System](../README.md#psyche-system) · [What exists today](https://github.com/thisisjun786/psyche#what-exists-today) |
| Find the responsible module | [Product modules](#product-modules) · [Module names](development/modules.md) · [Shared contracts](#shared-contracts) |
| Follow a request | [Agents](#agents) · [Agent runtime](#agent-runtime-icarus) · [Verification](#from-request-to-verification) |
| Trace a memory or simulated event | [Cognition](#cognition-engine-moirai) · [World simulation](#world-engine-cradle) · [Access](#authority-and-recovery) |
| Identify a program or store | [Apps](#apps) · [Services](#services) · [Storage](#storage-mnemosyne) |
| Give an agent a specific assignment | [Assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md)) |
| Add a reusable method to Larnax | [Larnax guide][guide] ([한국어][guide-ko]) |
| Design a screen or workflow | [Design guide](../DESIGN.md) · [UX laws](design/ux-laws.md) · [Design](design/README.md) · [Apps](#apps) · [Larnax](#library) |
| Submit or operate a change | [Development](development/README.md) · [Server operations](operations/README.md) · [Releases](releases/README.md) |

## Product modules

The [module map](development/modules.md) distinguishes LINA source from shared code in Psyche. Links to Psyche point to the revision that holds the moved code and documentation. The headings below use the engine names of the architecture. [Psyche System v1.1](decisions/0034-psyche-proposes-core-commits.md#psyche-system-v11) calls the cognition engine Atropos and the world engine Clotho.

- **Primary:** [Core server](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md)
- [Architecture](ARCHITECTURE.md#product-modules) · [Module names](development/modules.md) · [Module boundaries](#shared-contracts) · [API index](api/README.md)

### Core

- **Primary:** [Core module](../core/README.md) · [Conversation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) · [Goals and evidence](core/goals.md) · [Multi-step goals](design/multi-step-execution.md) · [External messages](core/channels.md) · [Capture](core/capture.md) · [Permissions](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) · [Views](core/views.md)
- [Architecture](ARCHITECTURE.md#core) · [Goal API](../contracts/openapi/goals.yaml) · [Conversation API](../contracts/openapi/talk.yaml) · [Core data](store.md#schemas) · [Voice evaluation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/voice.md)

### Agents

- **Primary:** [Agent roles](AGENT-ROLES.md) · [에이전트 역할](AGENT-ROLES.ko.md) · [Agents module](../agents/README.md) · [Assignments](design/agent-roles-guide.md) · [역할 배정](design/agent-roles-guide.ko.md) · [Request routing](core/kinds.md) · [Multi-agent routing](design/multi-agent-routing.md) · [Routines](core/routines.md)
- [Architecture](ARCHITECTURE.md#agents) · [Workflows](WORKFLOWS.md) · [워크플로](WORKFLOWS.ko.md)

### Agent runtime (Icarus)

- **Primary:** [Execution protocol](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) · [Model selection](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/model-uses.md) · [Runtime workspace in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/agent-runtime/README.md)
- [Architecture](ARCHITECTURE.md#agent-runtime-icarus) · [Subagents](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#subagents) · [Process isolation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#process-isolation-and-lina-entry) · [Test gateway](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mock.md)

### Cognition engine (Moirai)

- **Primary:** [Cognition engine in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/cognition-engine/README.md) · [Memory and Brain](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md) · [Information feed](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/feed.md) · [Learning](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/learn.md) · [Ontology](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md)
- [Architecture](ARCHITECTURE.md#cognition-engine-moirai) · [Briefings](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#frozen-session-briefing) · [Source records](core/channels.md)

### World engine (Cradle)

- **Primary:** [Identity and world simulation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md)
- [Architecture](ARCHITECTURE.md#world-engine-cradle) · [World API](../contracts/openapi/world.yaml) · [Memory](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md)

### Storage (Mnemosyne)

- **Primary:** [Storage module in Psyche](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/README.md) · [Files and backup](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md) · [Database](store.md)
- [Architecture](ARCHITECTURE.md#storage-mnemosyne) · [Deployment](operations/install.md)

### Apps

- **Primary:** [Web client](../apps/README.md) · [Native clients](../apps/native/README.md) · [Chat](design/chat.md) · [Web screens](design/web-app.md) · [Cards](design/cards.md) · [UX laws](design/ux-laws.md) · [Views](core/views.md)
- [Architecture](ARCHITECTURE.md#apps) · [Pending questions](core/goals.md#questions-nobody-answers) · [Sending to a goal](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#message-destinations)

### Services

- **Primary:** [Services module](../services/README.md) · [Worker nodes](core/nodes.md) · [Machines](core/machines.md) · [Previews](core/preview.md) · [Helper](../services/helper/macos/README.md) · [Bridges](core/channels.md)
- [Architecture](ARCHITECTURE.md#services) · [Node API](../contracts/openapi/platform-node.yaml) · [Telegram bridge](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#telegram-bridge-lina-telegram) · [Screen access](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#owner-client-gate)

### Shared contracts

- **Primary:** [Frame protocol](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md) · [Server API](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) · [Event stream](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/events.md) · [Contracts module](../contracts/README.md)
- [Architecture](ARCHITECTURE.md#shared-contracts) · [Platform](../contracts/openapi/platform.yaml) · [Permissions](../contracts/openapi/permissions.yaml) · [Goals](../contracts/openapi/goals.yaml) · [Memory](../contracts/openapi/memory.yaml) · [Nodes](../contracts/openapi/platform-node.yaml)

### Library

Psyche maintains Larnax, the library of reusable methods.

- **Primary:** [Built-in assets](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md) · [External connectors](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mcp.md)
- [Architecture](ARCHITECTURE.md#library) · [Larnax guide][guide] · [라르낙스 작성 기준][guide-ko] · [Scenarios](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md#scenario-review) · [Routing](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md#two-axis-request-routing-and-kind-labels)

[guide]: https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md
[guide-ko]: https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.ko.md

## From request to verification

- **Primary:** [Goal completion](core/goals.md) · [Conversation turns](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) · [Routine results](core/routines.md)
- [Architecture](ARCHITECTURE.md#from-request-to-verification) · [Workflows](WORKFLOWS.md) · [워크플로](WORKFLOWS.ko.md) · [Worker grants](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md#worker-runs-and-current-limits)

## Authority and recovery

- **Primary:** [Grants](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) · [Budgets](core/spend.md) · [Secrets](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md) · [Domain strings and signatures](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/crypto.md) · [Recovery](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md) · [Backup](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md)
- [Architecture](ARCHITECTURE.md#authority-and-recovery) · [Approval cards](design/cards.md#questions-and-approvals) · [Permission API](../contracts/openapi/permissions.yaml) · [Recovery](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md)

## Development and evaluation tools

- Follow [delivery](development/delivery.md) for issues and pull requests. Use [CI](development/ci.md) to find required checks.
- Choose an [evaluation tool](development/README.md#evaluation-tools) for scripted runs, voice, goal verification, browser tasks, or turn latency.
- After changing this map, [check the links in both directions](development/README.md#check-the-documentation-map).
- [Review documentation changes offline](development/docs-viewer.md) in Korean or English.

## Operations and delivery

- [Install or upgrade a server](operations/install.md). See [server operations](operations/README.md) for backups and recovery.
- Follow [versioning](development/versioning.md) to prepare a release. Check [licenses](licenses.md) for third-party notices.

Older links for [delivery](delivery.md), [versioning](versioning.md), and the [domain name upgrade](upgrade-domain-names.md) point to the current guides.
