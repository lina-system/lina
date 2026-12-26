# Psyche System

<p align="center"><img src="assets/psyche/banner.svg" alt="Psyche System" width="100%"></p>

**Everything an agent service needs in order to run. LINA is one product made with it.**

*Psyche* is the Greek word for soul. It is also the word for butterfly, and a butterfly is LINA's mark.

> [!NOTE]
> The structure on this page is decided and only partly built. Psyche does not run without LINA yet, and much of the code of the engines is still inside the core. Each engine below says what exists today. For now all of it is in this repository. The code will move to a repository of its own, which is not open yet, and the engine folders and packages take their new names right after that ([#3052](https://github.com/lina-system/lina/issues/3052)).

## Why more than one engine

Ask a friend for a quiet place to eat. They answer in their own way, remember the last place was too loud, and tell you about the cafe they found that morning. It feels like one reply. Behavior, memory and a life of their own all went into it.

Psyche gives each of those its own engine, so that one can change or stop without taking the others with it.

| What you notice | Engine behind it |
| --- | --- |
| The agent has its own voice and knows when to hand work over | **Pieria** |
| It remembers, and it connects what it remembers | **Moirai** |
| It has a day of its own to talk about | **Cradle** |

## How it fits together

<p align="center"><img src="assets/psyche/structure.svg" alt="A dashed box beside the Psyche System is the slot for a core. The Psyche Core is there by default, and you can swap in your own. Inside the system, the agent engines Pieria, Moirai and Cradle run on Icarus. Below them are the foundation engines Mnemosyne and Larnax." width="100%"></p>

- **Psyche proposes. Core commits.** The core stands beside the engines. It decides what they may use and which results become records. It also keeps identity, permissions, records and the proof that work is done, so all of this is still there when an engine stops. Its box is dashed because it is a slot: the Psyche Core is there by default, and you can swap in your own.
- **Three agent engines share one runtime.** Pieria, Moirai and Cradle run on Icarus and never depend on one another.
- **Two foundation engines carry what all agents stand on.** The agent engines hold what differs from one agent to the next. Mnemosyne holds the records and Larnax the methods, and both decide by fixed rules, without a model.

[Decision 0033](decisions/0033-psyche-system.md) explains why it is built this way.

## What a core must do

The core is a part you can swap. Psyche sets the rules for it, holds the parts a core is made of, such as goals, permissions and records, and comes with the Psyche Core. A service can keep that core, or build its own from the same parts, as LINA does with LINA Core. LINA Core adds the nine agents, their domains, what needs permission and the setting of their World. The parts themselves stay in Psyche, so a repair to one reaches both cores.

This is the design. Today the two cores are not separate yet: both are the one server in [`core/`](../core/README.md), and swapping is not ready to use.

No core may skip one of these duties.

| Duty | What the core does |
| --- | --- |
| **Define** | Says which agents exist and whose word counts |
| **Provide** | Hands over the models, tools and material an agent may use |
| **Permit** | Allows or refuses an act that needs a decision |
| **Commit** | Checks a result, then makes it a record |
| **Stop** | Ends any run at once |

Used alone, Psyche will run in a terminal with the Psyche Core and its default settings. This is not built yet. Only the screen will be made for the terminal. Its agent will work as agents do in any product. By default it will have a life and feelings of its own, and you will be able to turn either off.

## What is Psyche, and what is LINA

How an agent remembers, acts, asks and stops belongs to Psyche, and works in the same way in every product. A product decides who the agents are and how you meet them.

Give an agent a goal, and Psyche keeps it, does the work, asks for permission and remembers the result. In LINA, the voice that answers and the screen it appears on are LINA's.

| Psyche | LINA |
| --- | --- |
| The rules for a core, the shared parts, and the Psyche Core made from them | LINA Core, made from the same parts |
| The six engines | Its nine agents, their domains, what needs permission and the setting of its World |
| All storage, and the programs that work on each device | The apps and the experience of using them |
| The library of methods, the shared contracts, and how all these parts start, stop, upgrade and are backed up | How it is installed and run, its name and its brand |

A product says in a contract how it uses Psyche: which agents and which World it adds, which features are on, and which version it was made for. LINA will have one like any other product.

**LINA is not a special case.** When it needs something Psyche lacks, the shared part changes for every product, or the contract gains a setting that every product can use.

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

The three Fates, who spin, measure and cut the thread of a life. Moirai remembers what happened, weighs how far to trust it, and works out what it means. Feelings and relationships belong here too, because they are what events mean to an agent.

**Today:** [`cognition-engine/`](../cognition-engine/README.md) holds the trust ranking, the ontology rules and the packing of recalled memories. The parts that write to the database are in the core. Affection, friendships and tastes are still in the world code and [will move here](https://github.com/lina-system/lina/issues/3069).

<br clear="left">

### Cradle · world engine

<img src="assets/psyche/cradle.svg" alt="Cradle mark" width="104" align="left" hspace="16">

The world the agents live in. Cradle moves its clock, records what happened there and who saw it. Nothing in that world counts as a fact about yours.

**Today:** it is [specified](ARCHITECTURE.md#world-engine-cradle) and has no folder of its own. The world records that exist so far are kept by [the core](core/world.md).

<br clear="left">

### Mnemosyne · storage engine

<img src="assets/psyche/mnemosyne.svg" alt="Mnemosyne mark" width="104" align="left" hspace="16">

The goddess of memory and the mother of the Muses. Mnemosyne keeps what the core commits and brings it back after a failure.

**Today:** [`storage/`](../storage/README.md) holds the database schema, the migrations and the large file store. The backup commands are in the core.

<br clear="left">

### Larnax · method engine

<img src="assets/psyche/larnax.svg" alt="Larnax mark" width="104" align="left" hspace="16">

The chest where Hephaestus put away his tools in the *Iliad*. Larnax finds the method that fits a job, puts its parts together and pins their versions for the run. Workflows, work kits and skills are its material.

**Today:** [`toolbox/`](../toolbox/README.md) ships the reviewed material with every release. The code that selects and reads methods is still in the core.

<br clear="left">

## The marks

Every mark grows from a crescent. There are two of them, one closed and one open, and their proportions come from the golden ratio. Only the size and the angle change.

<p align="center"><a href="../README.md"><img src="assets/psyche/powered-by.svg" alt="Powered by Psyche System" width="360"></a></p>

## Read more

- [Module map](development/modules.md) lists the packages and programs behind each name.
- [Architecture](ARCHITECTURE.md#product-modules) sets what each module must guarantee.
- Moirai and Cradle have [their own licence terms](licenses.md), which today allow their use only as part of LINA.
