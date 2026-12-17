# API schemas

[Documentation map](../README.md) · [Core domains](../README.md#core-domains) · [Client-core UX contract](../README.md#client-core-ux-contract)

Use the OpenAPI schema for paths, parameters, and response fields. The core reference explains how the server handles the request.

| Task | OpenAPI schema | Core reference |
| --- | --- | --- |
| Send a message or search conversations | [talk.yaml](talk.yaml) | [Conversation](../core/talk.md) |
| Find a goal or follow a run | [goals.yaml](goals.yaml) | [Goals and verification](../core/goals.md) |
| Look up an agent or load an avatar | [world.yaml](world.yaml) | [Agent world](../core/world.md) |
| Undo a decision or list connections | [permissions.yaml](permissions.yaml) | [Permissions](../core/permissions.md) |
| Read settings or list automations | [platform.yaml](platform.yaml) | [Shared core platform](../core/README.md#shared-core-platform) |
| Join a node or poll for work | [platform-node.yaml](platform-node.yaml) | [Joining and polling](../core/nodes.md#joining-and-polling) |

For a schema change, follow the [API contract procedure](../../.agents/skills/api-contract/SKILL.md). It covers [generated client types](../../app/src/api/) and contract tests.
