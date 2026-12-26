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
| Understand why a design choice was made | [Design decision records](decisions/README.md) |
| Find the responsible module | [Product modules](#product-modules) · [Module names](development/modules.md) · [Shared contracts](#shared-contracts) |
| Follow a request | [Behavior engine](#behavior-engine-pieria) · [Agent runtime](#agent-runtime-icarus) · [Verification](#from-request-to-verification) |
| Trace a memory or simulated event | [Cognition](#cognition-engine-moirai) · [World simulation](#world-engine-cradle) · [Access](#authority-and-recovery) |
| Identify a program or store | [Apps](#apps) · [Services](#services) · [Storage](#storage-mnemosyne) |
| Give an agent a specific assignment | [Assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md)) |
| Add a reusable method to Larnax | [Larnax guide](../toolbox/LIBRARY-GUIDE.md) ([한국어](../toolbox/LIBRARY-GUIDE.ko.md)) |
| Design a screen or workflow | [Design guide](../DESIGN.md) · [UX laws](design/ux-laws.md) · [Design](design/README.md) · [Apps](#apps) · [Larnax](#library-larnax) |
| Submit or operate a change | [Development](development/README.md) · [Server operations](operations/README.md) · [Releases](releases/README.md) |

## Product modules

- **Primary:** [Core server](core/README.md)
- [Architecture](ARCHITECTURE.md#product-modules) · [Module names](development/modules.md) · [Module boundaries](#shared-contracts) · [API index](api/README.md)

### Core

- **Primary:** [Core module](../core/README.md) · [Conversation](core/talk.md) · [Goals and evidence](core/goals.md) · [Multi-step goals](design/multi-step-execution.md) · [External messages](core/channels.md) · [Capture](core/capture.md) · [Permissions](core/permissions.md) · [Views](core/views.md)
- [Architecture](ARCHITECTURE.md#core) · [Goal API](../contracts/openapi/goals.yaml) · [Conversation API](../contracts/openapi/talk.yaml) · [Core data](store.md#schemas) · [Voice evaluation](core/voice.md)

### Behavior engine (Pieria)

- **Primary:** [Agent roles](AGENT-ROLES.md) · [에이전트 역할](AGENT-ROLES.ko.md) · [Agents module](../agents/README.md) · [Assignments](design/agent-roles-guide.md) · [역할 배정](design/agent-roles-guide.ko.md) · [Request routing](core/kinds.md) · [Multi-agent routing](design/multi-agent-routing.md) · [Routines](core/routines.md)
- [Architecture](ARCHITECTURE.md#behavior-engine-pieria) · [Workflows](WORKFLOWS.md) · [워크플로](WORKFLOWS.ko.md)

### Agent runtime (Icarus)

- **Primary:** [Execution protocol](core/engine.md) · [Model selection](core/model-uses.md) · [Runtime workspace](../agent-runtime/README.md)
- [Architecture](ARCHITECTURE.md#agent-runtime-icarus) · [Subagents](core/engine.md#subagents) · [Process isolation](core/engine.md#process-isolation-and-lina-entry) · [Test gateway](core/mock.md)

### Cognition engine (Moirai)

- **Primary:** [Cognition engine](../cognition-engine/README.md) · [Memory and Brain](core/pages.md) · [Information feed](core/feed.md) · [Learning](core/learn.md) · [Ontology](core/ontology.md)
- [Architecture](ARCHITECTURE.md#cognition-engine-moirai) · [Briefings](core/pages.md#frozen-session-briefing) · [Source records](core/channels.md)

### World engine (Cradle)

- **Primary:** [Identity and world simulation](core/world.md)
- [Architecture](ARCHITECTURE.md#world-engine-cradle) · [World API](../contracts/openapi/world.yaml) · [Memory](core/pages.md)

### Storage (Mnemosyne)

- **Primary:** [Storage module](../storage/README.md) · [Files and backup](core/storage.md) · [Database](store.md)
- [Architecture](ARCHITECTURE.md#storage-mnemosyne) · [Deployment](operations/install.md)

### Apps

- **Primary:** [Web client](../apps/README.md) · [Native clients](../apps/native/README.md) · [Chat](design/chat.md) · [Web screens](design/web-app.md) · [Cards](design/cards.md) · [UX laws](design/ux-laws.md) · [Views](core/views.md)
- [Architecture](ARCHITECTURE.md#apps) · [Pending questions](core/goals.md#questions-nobody-answers) · [Sending to a goal](core/talk.md#message-destinations)

### Services

- **Primary:** [Services module](../services/README.md) · [Worker nodes](core/nodes.md) · [Machines](core/machines.md) · [Previews](core/preview.md) · [Helper](../services/helper/macos/README.md) · [Bridges](core/channels.md)
- [Architecture](ARCHITECTURE.md#services) · [Node API](../contracts/openapi/platform-node.yaml) · [Telegram bridge](core/README.md#telegram-bridge-lina-telegram) · [Screen access](core/README.md#owner-client-gate)

### Shared contracts

- **Primary:** [Frame protocol](core/engine.md) · [Server API](core/README.md) · [Event stream](core/events.md) · [Contracts module](../contracts/README.md)
- [Architecture](ARCHITECTURE.md#shared-contracts) · [Platform](../contracts/openapi/platform.yaml) · [Permissions](../contracts/openapi/permissions.yaml) · [Goals](../contracts/openapi/goals.yaml) · [Memory](../contracts/openapi/memory.yaml) · [Nodes](../contracts/openapi/platform-node.yaml)

### Library (Larnax)

Larnax is the module for reusable methods. Its source directory is `toolbox/`.

- **Primary:** [Built-in assets](../toolbox/README.md) · [External connectors](core/mcp.md)
- [Architecture](ARCHITECTURE.md#library-larnax) · [Larnax guide](../toolbox/LIBRARY-GUIDE.md) · [라르낙스 작성 기준](../toolbox/LIBRARY-GUIDE.ko.md) · [Scenarios](../toolbox/README.md#scenario-review) · [Routing](core/talk.md#two-axis-request-routing-and-kind-labels)

## From request to verification

- **Primary:** [Goal completion](core/goals.md) · [Conversation turns](core/talk.md) · [Routine results](core/routines.md)
- [Architecture](ARCHITECTURE.md#from-request-to-verification) · [Workflows](WORKFLOWS.md) · [워크플로](WORKFLOWS.ko.md) · [Worker grants](core/secrets.md#worker-runs-and-current-limits)

## Authority and recovery

- **Primary:** [Grants](core/permissions.md) · [Budgets](core/spend.md) · [Secrets](core/secrets.md) · [Domain strings and signatures](core/crypto.md) · [Recovery](core/README.md) · [Backup](core/storage.md)
- [Architecture](ARCHITECTURE.md#authority-and-recovery) · [Approval cards](design/cards.md#questions-and-approvals) · [Permission API](../contracts/openapi/permissions.yaml) · [Recovery](core/talk.md)

## Development and evaluation tools

- Follow [delivery](development/delivery.md) for issues and pull requests. Use [CI](development/ci.md) to find required checks.
- Choose an [evaluation tool](development/README.md#evaluation-tools) for scripted runs, voice, goal verification, browser tasks, or turn latency.
- After changing this map, [check the links in both directions](development/README.md#check-the-documentation-map).
- [Review documentation changes offline](development/docs-viewer.md) in Korean or English.

## Operations and delivery

- [Install or upgrade a server](operations/install.md). See [server operations](operations/README.md) for backups and recovery.
- Follow [versioning](development/versioning.md) to prepare a release. Check [licenses](licenses.md) for third-party notices.

Older links for [delivery](delivery.md), [versioning](versioning.md), and the [domain name upgrade](upgrade-domain-names.md) point to the current guides.
