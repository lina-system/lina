# Agents

Configured agents live in `memory.agents` (migrations `0034` through `0201`).

- **CLI**: `lina-core agent set` / `lina-core agent list` inspect and update model, reasoning effort, workspace, kit, MCP servers, and owner flags.
- **Validation**: gateway checks model names and reasoning effort levels against known catalog limits.
- **HTTP**: `PATCH /agents/{agent}` allows owner devices to update agent settings and emits an `agents` change event.
