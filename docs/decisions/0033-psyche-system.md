# 0033. Three agent engines run on one runtime, inside the Psyche System

**Accepted, not built** · [Decision index](README.md) · [Module map](../development/modules.md) · Extended by [0034](0034-psyche-proposes-core-commits.md), which renames the `storage` and `toolbox` folders

## The choice

A person asks an agent to look into a venue. The agent answers in its own voice and hands the search to a worker. It remembers that a similar venue was too loud last year, and it mentions the cafe where it spent the morning in World. Each part of that answer comes from a different engine, and a contributor who wants to change one part must know where it lives.

The engines that make an agent act, think and live form one system, the **Psyche System**. The core stands beside it.

| Folder | Name | What it does |
| --- | --- | --- |
| `psyche/agent-runtime` | Icarus | Runs agents: sessions, model calls and tools |
| `psyche/behavior-engine` | Pieria | Decides how an agent acts: voice, character, roles, and what to hand to a worker |
| `psyche/cognition-engine` | Moirai | Remembers and understands |
| `psyche/world-engine` | Cradle | Moves the world the agents live in |
| `psyche/storage` | Mnemosyne | Keeps and recovers what the core commits |
| `psyche/toolbox` | Larnax | Holds reviewed workflows, kits and skills |

Pieria, Moirai and Cradle are the three **agent engines**. They run on Icarus and never import one another.

The core keeps identity, permissions, the record of who is responsible, and proof that work is done. Pieria suggests who should take a piece of work. Only the core [records that someone accepted it](0011-acceptance-moves-responsibility.md).

A folder has the name of its role, and the brand name stands beside it in documentation. The one exception is `psyche/` itself, because the group has no shorter description of its role.

## Alternatives

**Leave ten modules side by side.** Nothing moves. But the folders then hide that three engines share one runtime, and `agents/`, which holds only shared rules and worker instructions, does not look like an engine at all.

**Call the folder `agent-engine`.** It would sit next to `agent-runtime`, which was itself called the engine until its rename. Readers would mix them up. "Behavior" says what sets it apart from cognition and world.

**Use brand names for the folders.** `moirai/` means nothing to someone who opens the repository for the first time.

**Put the three engines inside the Icarus folder.** They run on Icarus but are not parts of it, and Icarus must stay usable without them. The [module graph](../../contracts/module-graph.json) states who may depend on whom.

**Put the core inside the system.** The engines and the records they may not change would then look like equals. When an engine stops, identity, permissions and work must still be there.

## Consequences

Today the folders are still `agent-runtime/`, `agents/`, `cognition-engine/`, `storage/` and `toolbox/` at the top of the repository. There is no world engine folder, and `core/src/world` holds identity, so it stays in the core. [One change](https://github.com/lina-system/lina/issues/3052) will move the folders before `0.1.0`. It keeps program and package names, settings, stored data and the release archives as they are.

Moving the folders does not give the engines their full job. Much of how an agent speaks and hands over work is still put together in the core. That code moves later in small steps, first what belongs to Icarus, then Pieria, Moirai and Cradle, and each step must behave as before. The world engine's folder appears with its first real code.

A later change must keep the engines independent of one another, and must keep every commit of facts, permissions and completion in the core. Moirai and Cradle have [their own licence terms](../licenses.md), which follow their files to the new place.
