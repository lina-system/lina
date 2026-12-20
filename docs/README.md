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
| Give an agent a specific assignment | [Assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md)) |
| Write a reusable library entry | [Library guide](../library/LIBRARY-GUIDE.md) ([한국어](../library/LIBRARY-GUIDE.ko.md)) |
| Design a screen or try the prototype | [Design notes](design/README.md) and the [client-core contract](#client-core-ux-contract) |
| Trace work through the system | [Work and knowledge](#work-knowledge-and-client-contract), [core domains](#core-domains), and [domain rules](#core-domain-rules) |
| Look up a request or response | [API schemas by task](api/README.md) and the [core server](core/README.md) |
| Find a module, its packages and binaries | [Module names](development/modules.md) |
| Locate a process or its data | [Runtime](#runtime-layout), [storage](#storage-layout), [device boundaries](#device-and-execution-boundaries), and [recovery](#concurrency-and-failure-recovery) |
| Follow an agent run | [Sessions](#sessions-and-execution-flow) and [nodes and workers](#nodes-and-workers) |
| Find a built-in skill or connect a service | [Built-in library](#built-in-library) and [extensions](#optional-extensions-connectors-plugins-and-custom-skills) |
| Submit a change or evaluate a run | [Development](development/README.md) and [evaluation tools](development/README.md#evaluation-tools) |
| Install a server or check a release | [Server operations](operations/README.md) and [release notes](releases/README.md) |

For each architecture topic, read the **Primary** documents first. The other links take you to the architecture rule, related contracts, examples, and tools.

## Work, knowledge, and client contract

- **Primary:** [Goals and verification](core/goals.md), [memory and Brain](core/pages.md), [routine results](core/routines.md), [storage](core/storage.md), [views](core/views.md)
- [Architecture](ARCHITECTURE.md#work-knowledge-and-client-contract) · [External channels](core/channels.md) · [Goals API](api/goals.yaml) · [Platform API](api/platform.yaml)

### Client-core UX contract

- **Primary:** [Cards](design/cards.md), [chat layout](design/chat.md), [web app screens](design/web-app.md)
- [Architecture](ARCHITECTURE.md#client-core-ux-contract) · [Unanswered questions](core/goals.md#questions-nobody-answers) · [Conversation](core/talk.md) · [Telegram bridge](core/README.md#telegram-bridge-lina-telegram)
- API schemas for [talk](api/talk.yaml), [goals](api/goals.yaml), [world](api/world.yaml), [permissions](api/permissions.yaml), and the [shared platform](api/platform.yaml)

## Runtime layout

- **Primary:** [Core server](core/README.md), [web app](../app/README.md), [native apps](../app/native/README.md), [engine](../engine/README.md)
- [Architecture](ARCHITECTURE.md#runtime-layout) · [Installation](operations/install.md) · [macOS helper](../helper/macos/README.md) · [Mock gateway](core/mock.md)

### Storage layout

- **Primary:** [File placement, backups, and consistency](core/storage.md), [PostgreSQL schemas, row-level security, and migrations](store.md)
- [Architecture](ARCHITECTURE.md#storage-layout)

### Device and execution boundaries

- **Primary:** [macOS helper](../helper/macos/README.md), [machine roles and upkeep](core/machines.md)
- [Architecture](ARCHITECTURE.md#device-and-execution-boundaries) · [Owner-client gate](core/README.md#owner-client-gate) · [Nodes](core/nodes.md) · [Web app](../app/README.md)

### Concurrency and failure recovery

- **Primary:** [Core locks and events](core/README.md), [turns and recovery](core/talk.md)
- [Architecture](ARCHITECTURE.md#concurrency-and-failure-recovery) · [Process isolation](core/engine.md#process-isolation-and-lina-entry) · [Database](store.md)

## Core domains

- **Primary:** [Conversation](core/talk.md), [request kinds](core/kinds.md), [goals](core/goals.md), [model choices](core/model-uses.md), [memory](core/pages.md), [ontology proposal](core/ontology.md), [learning](core/learn.md), [channels](core/channels.md), [world](core/world.md), [permissions](core/permissions.md), [agent roles](AGENT-ROLES.md) ([한국어](AGENT-ROLES.ko.md)), [assignment examples](design/agent-roles-guide.md) ([한국어](design/agent-roles-guide.ko.md))
- [Architecture](ARCHITECTURE.md#core-domains) · [Database schemas](store.md#schemas) · [Voice evaluation](core/voice.md)
- API schemas for [talk](api/talk.yaml), [goals](api/goals.yaml), [world](api/world.yaml), and [permissions](api/permissions.yaml)

### Core domain rules

- **Primary:** [Permissions and approvals](core/permissions.md), [budgets](core/spend.md), [secrets and redaction](core/secrets.md), [channels and roster](core/channels.md)
- [Architecture](ARCHITECTURE.md#core-domain-rules) · [Shared core platform](core/README.md#shared-core-platform) · [Memory](core/pages.md) · [Approval cards](design/cards.md#questions-and-approvals) · [Platform API](api/platform.yaml) · [Permissions API](api/permissions.yaml)

## Sessions and execution flow

- **Primary:** [Engine protocol and session state](core/engine.md)
- [Architecture](ARCHITECTURE.md#sessions-and-execution-flow) · [Engine](../engine/README.md) · [Subagents](core/engine.md#subagents) · [Goals](core/goals.md) · [Conversation](core/talk.md) · [Mock gateway](core/mock.md)

## Nodes and workers

- **Primary:** [Node protocol and worker runs](core/nodes.md), [web previews](core/preview.md)
- [Architecture](ARCHITECTURE.md#nodes-and-workers) · [Node API](api/platform-node.yaml) · [Worker access to secrets](core/secrets.md#worker-runs-and-current-limits)

## Built-in library

- **Primary:** [Library contents and structure](../library/README.md)
- [Architecture](ARCHITECTURE.md#built-in-library) · [How LINA works](../library/base/how-lina-works.md) · [Talking to the person](../library/base/talking-to-the-person.md) · [Cards and questions](../library/base/cards-and-questions.md) · [Request routing](core/talk.md#two-axis-request-routing-and-kind-labels) · [Permissions](core/permissions.md) · [Scenario review](../library/README.md#scenario-review)

## Optional extensions (connectors, plugins, and custom skills)

- **Primary:** [MCP servers and agent allowlists](core/mcp.md)
- [Architecture](ARCHITECTURE.md#optional-extensions-connectors-plugins-and-custom-skills)

## Development and evaluation tools

- Follow [delivery](development/delivery.md) for issues and pull requests. Use [CI](development/ci.md) to find required checks.
- Choose an [evaluation tool](development/README.md#evaluation-tools) for scripted runs, voice, goal verification, browser tasks, or turn latency.
- After changing this map, [check the links in both directions](development/README.md#check-the-documentation-map).
- [Review documentation changes offline](development/docs-viewer.md) in Korean or English.

## Operations and delivery

- [Install or upgrade a server](operations/install.md). See [server operations](operations/README.md) for backups and recovery.
- Follow [versioning](development/versioning.md) to prepare a release. Check [licenses](licenses.md) for third-party notices.

Older links for [delivery](delivery.md), [versioning](versioning.md), and the [domain name upgrade](upgrade-domain-names.md) point to the current guides.
