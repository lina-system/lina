# 0034. Psyche proposes, the core commits, and two foundation engines keep what lasts

**Accepted, partly built, amended 2027-01-01** · [Decision index](README.md) · Extended by [0035](0035-lina-is-built-on-psyche.md) and [0038](0038-multi-server-psyche-and-shared-backend.md)

> **Amended 2027-01-01.** The owner settled the names and the boundaries of Psyche System v1.1. Psyche still proposes and the core still commits. The [next section](#psyche-system-v11) is the current rule and replaces the table of six engines, the owner of affection, moods and tastes, and the statement that every World event is fiction. The text from [The choice](#the-choice) on keeps the original reasoning and the names of its time. The [design map](../../.design-map/decisions.json) records the decision as `psyche-v11-three-engines-and-brand`.

## Psyche System v1.1

Two names now mean something else. Read them by date.

| Part | Name | Earlier name | What it owns |
| --- | --- | --- | --- |
| Host | **Pieria** | None | The core slot with Psyche Core as its default, the Icarus runtime, the contracts, the safety floor, the hub for several servers, the clock and the outside channels |
| Agent engines, together **Moirai** | **Clotho** | Cradle | Shared spaces, the events in them, and how agents consult and watch there |
| | **Lachesis** | Pieria | Rules of conduct, when to step in, the agent's own tastes and growth, mood, closeness, forms of address, and the only voice |
| | **Atropos** | Moirai | Facts, experience, what other people like, the factual history of a relationship, and sources |
| Foundation engines, together **Gaia** | **Mnemosyne**, **Larnax**, **RIYA** | Unchanged | Storage, methods, and the gateway to models |

Atropos knows, Lachesis judges and acts, and Clotho hosts what happens around an agent. The engines never import one another. They work together only through the core.

**Core** means whatever product code attaches the engines, whether Psyche Core or LINA Core. It declares:

- **Which engines are required.** If a required one fails and does not recover, [the run stops](0016-required-module-failure-stops-product.md) and nothing stands in for it. The one exception is the switch of the fictional World, which [leaves work as it was](0007-world-and-work-independent.md).
- **Which parts of Lachesis are on.** It picks any combination of rules and judgment, the agent's own tastes and growth, and mood with closeness and address. The kind of product decides none of this in advance, so a coding agent may have feelings and a companion may have none.
- **The initial persona.** It is a starting point and is never locked against growth.

**Feeling never reaches work.** Lachesis returns `Rules` and `Voice` as two types, and whatever judges work never accepts `Voice`. Quality and deadlines stay the same in any mood ([0007](0007-world-and-work-independent.md)), and [no screen shows a feeling](0009-inner-life-shows-in-behaviour.md) or a number for it.

**Clotho hosts many spaces.** Each is `real` or `fiction` and has its own switch and withdrawal policy. LINA's World is one fictional space, and turning it off leaves a room for advice on real work running. A space uses one of four protocols: `observe`, `blind_round`, `turns` or `draft_critique_revise`. Clotho keeps no characters or moods of its own and asks Lachesis and Atropos for them. Psyche runs the room, and the product decides why agents meet and whether to accept the result.

**One ledger, three views.** `psyche_seat` in Mnemosyne is the only original. `psyche_atropos`, `psyche_lachesis` and `psyche_clotho` are separate schemas derived from it. The `PROJECTIONS` list keeps them out of the backup, and a restore rebuilds them. Outward sends go through `Ledger::dispatch`, whose receipts do not depend on the restore, so an older backup cannot send twice.

**RIYA carries a call and never chooses.** The core decides the model and the account. When that one cannot answer, RIYA says so and the core decides what happens next. Icarus never holds a provider's keys.

The owner also settled how an agent behaves:

1. A taste of the person stays a memory in Atropos. When it keeps coming back, Lachesis asks once whether to make it a rule.
2. Conversation and tone rules hold everywhere, for that agent only. Work rules hold in their project, for every agent in it. An unclear rule takes the narrower scope.
3. A clear request applies at once, even against the initial persona. Only an ambiguous conflict is asked about, once.
4. A spoken promise with a clear time is [scheduled by itself and can be cancelled](0024-promised-reports-outlive-notifications.md).
5. "Forget this" gives the model plain tools to tidy up with judgment. There is no separate cascade for feelings ([0003](0003-forget-originals-keep-later-understanding.md)).
6. An agent may move to a closer form of address in the flow of a conversation. Nothing locks it, and the person can correct it in plain words.
7. Everyday life and mood pass between real conversation and World in both directions. Work details and sensitive information do not.

Psyche owns the engines and keeps the full record of [their boundaries](https://github.com/thisisjun786/psyche/blob/main/docs/decisions/0012-pieria-moirai-cradle-and-mnemosyne-boundaries.md). Its code, tables and packages still have the earlier names, and none of the new split is built.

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

The folders `storage/` and `toolbox/` take their new names in Psyche's own repository, [right after the code moves there](https://github.com/lina-system/lina/issues/3052), together with the code packages that carry LINA's name. This replaces the two folder names used before. Stored data and release archives stay as they are.

Much of both foundation engines is still inside the core's code. Backup, restore and removal are there, and so are the code that selects and reads methods and the code that keeps agents' own skills. Psyche [takes these parts out of today's core](0035-lina-is-built-on-psyche.md), and from there they can move to their engine step by step. Checks of permission and completion stay in the core.

Larnax does not yet test everything it hands out: a skill that an agent writes is [active at once](https://github.com/lina-system/lina/issues/2606). Official methods still change only [through a reviewed release](0020-library-layers-and-skill-ownership.md), whatever an agent learns.

Affection, friendship and tastes are still in the world code. [Issue 3069](https://github.com/lina-system/lina/issues/3069) moves them before `0.1.0`.

A later change must keep a model out of the foundation engines, and must keep the commit of every record in the core.
