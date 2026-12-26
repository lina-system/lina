# API schemas

[Documentation map](../README.md) · [Core](../README.md#core) · [Apps](../README.md#apps)

Use the OpenAPI schema for paths, parameters, and response fields. The core reference explains how the server handles the request.

| Task | OpenAPI schema | Core reference |
| --- | --- | --- |
| Send a message or search conversations | [talk.yaml](../../contracts/openapi/talk.yaml) | [Conversation](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/talk.md) |
| Find a goal or follow a run | [goals.yaml](../../contracts/openapi/goals.yaml) | [Goals and verification](../core/goals.md) |
| Look up an agent or load an avatar | [world.yaml](../../contracts/openapi/world.yaml) | [Agent world](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md) |
| List what agents proposed for the information feed, see whether a turn read everything, choose what it follows or undo feedback | [memory.yaml](../../contracts/openapi/memory.yaml) | [Information feed](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/feed.md) |
| Undo a decision or list connections | [permissions.yaml](../../contracts/openapi/permissions.yaml) | [Permissions](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) |
| Hand in outside messages or read their sync progress | [channels.yaml](../../contracts/openapi/channels.yaml) | [Outside channels](../core/channels.md) |
| Read settings or list automations | [platform.yaml](../../contracts/openapi/platform.yaml) | [Shared core platform](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/README.md#shared-core-platform) |
| Register a capture source or read its coverage | [capture.yaml](../../contracts/openapi/capture.yaml) | [Capture](../core/capture.md#registry-writers-and-coverage) |
| Join a node or poll for work | [platform-node.yaml](../../contracts/openapi/platform-node.yaml) | [Joining and polling](../core/nodes.md#joining-and-polling) |

For a schema change, follow the [API contract procedure](../../.agents/skills/api-contract/SKILL.md). It covers [generated client types](../../apps/client/src/api/) and contract tests.
