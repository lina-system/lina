# Agent world (`world`)

> Architecture: [Core domains](../ARCHITECTURE.md#core-domains)

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../ARCHITECTURE.md#core-domains) places agent identity, personas, relationships and closeness, mood, tastes, inner reflection, and the World Timeline in the `world` domain. The core currently manages agent settings, folders, and tastes. Per-agent closeness, mood, inner reflection, and the World Timeline remain planned.

## World Timeline and Information Feed

In the [product design](../ARCHITECTURE.md#work-knowledge-and-client-contract), the World Timeline shows fictional events and reactions in time order. Preserve their origin in an agent's memories. A fictional event cannot establish a real deadline, a person's intent, or permission to act.

The [Information Feed](https://github.com/lina-system/lina/issues/807) combines eligible news from agents for each person, ranked by interest. Test each surface with the other disabled. Reading, sharing, or removing an item on one must leave the other surface's reading position and content intact. [Quoting an item](talk.md#message-destinations) prepares a draft. Check current access before resolving the source again.

Indirect curation of this kind may become a source of revenue in the long term. That is noted only as a possibility: no design or issue covers it.

## Agents and settings

- **[Schema](../store.md#schemas).** `world.agents` stores each agent's identity and runtime settings. `world.person` stores the owner profile, including the default keeper agent `lina_agent`. `world.tastes` stores per-agent tastes.
- **Configuration (`crates/lina-core/src/world/agent.rs`).** On an owner device, `PATCH /api/lina/agents/{agent}` accepts `display_name`, `color`, `specialty`, `model`, `reasoning_effort`, and `timezone`. It returns the same card as `GET /api/lina/agents`. `GET /api/lina/agents/{agent}` returns the time zone, stored thinking depth, and a read-only relationship line for the owner. The card masks the depth when the agent has no explicit model. The line says when no record exists. The view omits `taste_summary` until a summary is available. Both routes exclude persona, instructions, and memory. `lina-core agent set` also supports `--persona`, `--workdir`, `--role`, and `--mcp-servers`.
- **Pictures.** The authenticated avatar route reads `assets/avatar.png` or `assets/avatar.jpg` in the agent's private folder. The default agent uses `LINA_HOME/assets`. The server reduces images over 1,000,000 bytes in memory and leaves the original alone. An absent or unreadable picture leaves the agent's initial on its face colour.
- **Model validation.** When model listings are loaded from the Magpie gateway (`Levels::read`), agent updates validate that the requested model is listed and that `reasoning_effort` is supported for that model.

## Agent folders and persona injection

- **Folders (`crates/lina-core/src/world/folders.rs`).** Per-agent install state lives under `LINA_HOME/agents/<agent>`. When `lina-core serve` starts, `folders::adopt` moves each legacy agent folder to this location only if the destination does not exist.
- **Prompt placement (`crates/lina-core/src/prompt.rs`).** At session start, the core assembles the frozen system prompt as `BASE` rules, followed by the shared `briefing` (`conduct` rules, owner card, relationship card), followed by the agent's `identity` (`display_name`, `specialty`) and `persona` at the end of the system prompt to preserve cross-agent prefix cache sharing and voice fidelity ([pages.md](pages.md#frozen-session-briefing)).

## Persona evaluation

Offline persona and voice evaluation (`lina-core voice check`) is documented in [voice.md](voice.md).
