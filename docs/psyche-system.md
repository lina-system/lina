# Psyche System

<p align="center"><img src="assets/psyche/banner.svg" alt="Psyche System" width="100%"></p>

**The engines that let LINA's agents act, think and live.**

*Psyche* is the Greek word for soul. It is also the word for butterfly, and a butterfly is LINA's mark.

> [!NOTE]
> The structure on this page is decided and only partly built. Each engine below says what exists today. The folders move together under `psyche/` before `0.1.0` ([#3052](https://github.com/lina-system/lina/issues/3052)).

## Why more than one engine

Ask a friend for a quiet place to eat. They answer in their own way, remember the last place was too loud, and tell you about the cafe they found that morning. It feels like one reply. Behavior, memory and a life of their own all went into it.

LINA gives each of those its own engine, so that one can change or stop without taking the others with it.

| What you notice | Engine behind it |
| --- | --- |
| The agent has its own voice and knows when to hand work over | **Pieria** |
| It remembers, and it connects what it remembers | **Moirai** |
| It has a day of its own to talk about | **Cradle** |

## How it fits together

<p align="center"><img src="assets/psyche/structure.svg" alt="The core stands beside the Psyche System. Inside the system, the agent engines Pieria, Moirai and Cradle run on Icarus. Mnemosyne and Larnax sit next to them." width="100%"></p>

- **Psyche proposes. Core commits.** The core stands beside the system. It keeps identity, permissions, records and the proof that work is done. It hands the engines only what is allowed, and records only what it has checked. When an engine stops, all of this is still there.
- **Three agent engines share one runtime.** Pieria, Moirai and Cradle run on Icarus and never depend on one another.
- **Two more hold what lasts.** Mnemosyne keeps the records. Larnax keeps the ways of working.

[Decision 0033](decisions/0033-psyche-system.md) explains why it is built this way.

## The engines

### Icarus · agent runtime

<img src="assets/psyche/icarus.svg" alt="Icarus mark" width="104" align="left" hspace="16">

The wings. Icarus runs every session, calls the models and works the tools. The other engines decide what should happen, and Icarus carries it out.

**Today:** it runs conversations, goals and workers from [`agent-runtime/`](../agent-runtime/README.md).

<br clear="left">

### Pieria · behavior engine

<img src="assets/psyche/pieria.svg" alt="Pieria mark" width="104" align="left" hspace="16">

The place where the Muses were born. Pieria shapes how an agent acts, from its voice and character to its role and the work it hands to others.

**Today:** [`agents/`](../agents/README.md) holds the shared rules and the worker instructions. Most of the code that shapes behavior is still in the core.

<br clear="left">

### Moirai · cognition engine

<img src="assets/psyche/moirai.svg" alt="Moirai mark" width="104" align="left" hspace="16">

The three Fates, who spin, measure and cut the thread of a life. Moirai remembers what happened, weighs how far to trust it, and works out what it means.

**Today:** [`cognition-engine/`](../cognition-engine/README.md) holds the trust ranking, the ontology rules and the packing of recalled memories. The parts that write to the database are in the core.

<br clear="left">

### Cradle · world engine

<img src="assets/psyche/cradle.svg" alt="Cradle mark" width="104" align="left" hspace="16">

The world the agents live in. Cradle moves its clock, records what happened there and who saw it. Nothing in that world counts as a fact about yours.

**Today:** it is [specified](ARCHITECTURE.md#world-engine-cradle) and has no folder of its own. The world records that exist so far are kept by [the core](core/world.md).

<br clear="left">

### Mnemosyne · storage

<img src="assets/psyche/mnemosyne.svg" alt="Mnemosyne mark" width="104" align="left" hspace="16">

The goddess of memory and the mother of the Muses. Mnemosyne keeps what the core commits and brings it back after a failure.

**Today:** [`storage/`](../storage/README.md) holds the database schema, the migrations and the large file store. The backup commands are in the core.

<br clear="left">

### Larnax · toolbox

<img src="assets/psyche/larnax.svg" alt="Larnax mark" width="104" align="left" hspace="16">

The chest where Hephaestus put away his tools in the *Iliad*. Larnax holds the reviewed workflows, work kits and skills that agents reach for.

**Today:** [`toolbox/`](../toolbox/README.md) ships them with every release.

<br clear="left">

## The marks

Every mark grows from a crescent. There are two of them, one closed and one open, and their proportions come from the golden ratio. Only the size and the angle change.

<p align="center"><a href="../README.md"><img src="assets/psyche/powered-by.svg" alt="Powered by Psyche System" width="360"></a></p>

## Read more

- [Module map](development/modules.md) lists the packages and programs behind each name.
- [Architecture](ARCHITECTURE.md#product-modules) sets what each module must guarantee.
- Moirai and Cradle have [their own licence terms](licenses.md).
