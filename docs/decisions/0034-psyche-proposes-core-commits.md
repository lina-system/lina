# 0034. Psyche proposes, the core commits, and two foundation engines keep what lasts

**Accepted, partly built** · [Decision index](README.md) · Extends [0033](0033-psyche-system.md) · Extended by [0035](0035-lina-is-built-on-psyche.md)

## The choice

A person asks what changed in a new contract. The agent compares the two versions but misses an appendix, and the person points it out. Next month a third version arrives. For the answer to be better, something must have kept both contracts, noticed why the appendix was missed, and changed the method that is used next time. Those are three jobs, and none of them may declare the work done.

**Psyche proposes. The core commits.**

1. The core wakes an engine and hands it only the material and permissions it may use.
2. The engine thinks or acts within them and returns its result to the core.
3. Only what the core has checked becomes a record. When an engine stops, identity, permissions, records and unfinished work are still there, even where [the product stops until the engine is back](0016-required-module-failure-stops-product.md).

The Psyche System has six engines. Icarus is the runtime. The other five form two groups:

| | Agent engines | Foundation engines |
| --- | --- | --- |
| Engines | Pieria, Moirai, Cradle | Mnemosyne, Larnax |
| What they give | What differs between agents: behavior, understanding, a life | What all agents stand on: records and methods |
| How they decide | With a model, on Icarus | By fixed rules, without a model |

**Mnemosyne is the storage engine** (`psyche/storage-engine`). It keeps the database, the Forge and large files as one record, finds what is missing or damaged, restores all three to the same moment, and makes sure that what a person withdrew does not come back with a backup. Mnemosyne knows whether a record is intact. Moirai knows what it means.

**Larnax is the method engine** (`psyche/method-engine`). It finds the method that fits a request, puts the parts together, fixes their versions for the run, and tests a method before it is used again. The workflows, kits and skills are its material. Larnax never grants a permission, runs a tool or decides that work is done.

**What happened belongs to Cradle, and what it means to an agent belongs to Moirai.** Each engine decides its part. The core checks and commits both, and keeps no second copy of a World event among its work records. Two agents meet in a cafe: that is Cradle's. They grew closer: that is Moirai's. Affection for the person, friendship between agents, moods and tastes are therefore all Moirai's.

A World event is an original record. It is a fact inside World, nobody rewrites it to suit a later story, and it is backed up like any other original. It proves nothing about the real world and creates no promise or permission there. Deleting a message later does not undo what already happened in World. The engine may understand it differently the next time it thinks.

## Alternatives

**Treat storage and the library as folders of files.** That is how they look today. But the work of restoring a record or testing a method then has no owner, and it spreads through the core.

**Give affection to the world engine.** Feelings would sit beside the events that cause them. But an agent's closeness to a real person is not fiction, and switching World off must not end it.

**Let an engine write its own records.** There would be one step fewer. Each engine would then need its own checks for permission and provenance, and a fault in one could change what the person relies on.

**Call World events derived data.** Everything that is not a real fact could then be rebuilt. But a day that an agent lived cannot be computed again.

## Consequences

The folders `storage/` and `toolbox/` take their new names in Psyche's own repository, [right after the code moves there](https://github.com/lina-system/lina/issues/3052), together with the code packages that carry LINA's name. This replaces the two names in 0033. Stored data and release archives stay as they are.

Much of both foundation engines is still inside the core's code. Backup, restore and removal are there, and so are the code that selects and reads methods and the code that keeps agents' own skills. The core and the engines both [belong to Psyche](0035-lina-is-built-on-psyche.md), so this code can move to its engine step by step, and nothing waits for it. Checks of permission and completion stay in the core.

Larnax does not yet test everything it hands out: a skill that an agent writes is [active at once](https://github.com/lina-system/lina/issues/2606). Official methods still change only [through a reviewed release](0020-library-layers-and-skill-ownership.md), whatever an agent learns.

Affection, friendship and tastes are still in the world code. [Issue 3069](https://github.com/lina-system/lina/issues/3069) moves them before `0.1.0`.

A later change must keep a model out of the foundation engines, and must keep the commit of every record in the core.
