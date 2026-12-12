# Agent world (`world`)

> Architecture: [Core domains](../../ARCHITECTURE.md#core-domains)

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../../ARCHITECTURE.md#core-domains) places agent identity, personas, relationships and closeness, mood, tastes, inner reflection, and the internal feed (SNS) in the `world` domain. Today, `crates/lina-core/src/world/` implements agent configuration (`agent.rs`), per-agent folder migration (`folders.rs`), and the `world` database tables (`world.agents`, `world.owner`, `world.tastes` in [docs/store.md](../store.md#schemas)). Per-agent closeness, mood, inner reflection, and the internal feed are not built yet.

## Agents and settings

- **Schema.** `world.agents` stores each agent's identity and runtime settings; `world.owner` stores the owner profile (including the default keeper agent `lina_agent`); `world.tastes` stores per-agent tastes.
- **Configuration (`crates/lina-core/src/world/agent.rs`).** Agent attributes (`--model`, `--reasoning-effort`, `--persona`, `--display-name`, `--specialty`, `--timezone`, `--workdir`, `--role`, `--color`, `--mcp-servers`) update through `lina-core agent set` or owner-gated `PATCH /api/lina/agents/{agent}` (using `LINA_STORE_OWNER_DSN`).
- **Model validation.** When model listings are loaded from the Magpie gateway (`Levels::read`), agent updates validate that the requested model is listed and that `reasoning_effort` is supported for that model.

## Agent folders and persona injection

- **Folders (`crates/lina-core/src/world/folders.rs`).** Per-agent install state lives under `LINA_HOME/agents/<agent>`. On `lina-core serve` startup, `folders::adopt` moves any legacy `LINA_HOME/profiles/<agent>` folder into `agents/<agent>` once without overwriting an existing `agents/<agent>` directory.
- **Prompt placement (`crates/lina-core/src/prompt.rs`).** At session start, the core assembles the frozen system prompt as `BASE` rules, followed by the shared `briefing` (`conduct` rules, owner card, relationship card), followed by the agent's `identity` (`display_name`, `specialty`) and `persona` at the end of the system prompt to preserve cross-agent prefix cache sharing and voice fidelity ([pages.md](pages.md#frozen-session-briefing)).

## Persona evaluation

Offline persona and voice evaluation (`lina-core voice check`) is documented in [voice.md](voice.md).
