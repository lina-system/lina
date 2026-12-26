# Psyche System

<p align="center"><img src="assets/psyche/banner.svg" alt="Psyche System" width="100%"></p>

**Everything an agent needs to run. How it works is up to you.**

Psyche is a base for building products with agents of any kind. LINA is one product built on it.

*Psyche* is the Greek word for soul. It is also the word for butterfly, and a butterfly is LINA's mark.

> [!NOTE]
> The structure on this page is decided and only partly built. Psyche does not run without LINA yet, and much of the code of the engines is still inside the core. Each engine below says what exists today. For now all of it is in this repository. The code will move to a repository of its own, which is not open yet, and the engine folders and packages take their new names right after that ([#3052](https://github.com/lina-system/lina/issues/3052)).

## Why more than one engine

Ask a friend for a quiet place to eat. They answer in their own way, remember the last place was too loud, and tell you about the cafe they found that morning. It feels like one reply. Behavior, memory and a life of their own all went into it.

Psyche gives each of those its own engine, so that one can change or stop without taking the others with it.

| What you notice | Engine behind it |
| --- | --- |
| The agent has its own voice and manner | **Pieria** |
| It remembers, and it connects what it remembers | **Moirai** |
| It has a day of its own to talk about | **Cradle** |

## How it fits together

<p align="center"><img src="assets/psyche/structure.svg" alt="A dashed box beside the Psyche System is the slot for a core. The Psyche Core is there by default, and you can swap in your own. Inside the system, the agent engines Pieria, Moirai and Cradle run on Icarus. Below them are the foundation engines Mnemosyne and Larnax." width="100%"></p>

- **Psyche proposes. Core commits.** The core stands beside the engines. It decides what they may use and which results become records. It also keeps identity, permissions and records, so all of this is still there when an engine stops. Its box is dashed because it is a slot: the Psyche Core will be there by default, and you will be able to swap in your own.
- **Three agent engines share one runtime.** Pieria, Moirai and Cradle run on Icarus and never depend on one another.
- **Two foundation engines carry what all agents stand on.** The agent engines hold what differs from one agent to the next. Mnemosyne holds the records and Larnax the methods, and both decide by fixed rules, without a model.

Three decisions explain why it is built this way: [the engines](decisions/0033-psyche-system.md), [what the core commits](decisions/0034-psyche-proposes-core-commits.md) and [where LINA begins](decisions/0035-lina-is-built-on-psyche.md).

## What a core must do

We are making the core a part you can swap. Psyche will set the rules for it and hold the parts that most cores need, such as permissions, records, model connections and backup. It will come with the Psyche Core, a small one that shows what Psyche can do. A product will be able to use that core or build its own, as LINA will with LINA Core.

Today there is only the one server in [`core/`](../core/README.md), and it holds LINA's own rules as well.

No core may skip one of these duties.

| Duty | What the core does |
| --- | --- |
| **Define** | Says which agents exist and whose word counts |
| **Provide** | Hands over the models, tools and material an agent may use |
| **Permit** | Allows or refuses an act that needs a decision |
| **Commit** | Checks a result, then makes it a record |
| **Stop** | Cuts off the runs attached to it, and records nothing that arrives late |

Used alone, Psyche will run in a terminal with the Psyche Core and its default settings. This is not built yet. By default its agent will have a life and feelings of its own, and you will be able to turn either off.

## Outlets and plugs

An **outlet** is a place to plug in at one moment of an agent's work, such as before it starts or when it calls a tool. A **plug** is what a product puts there to make the agent work in its own way.

The runtime already has outlets for its own work. We are building the rest: outlets for an agent that has a life, such as the start of its day, a long silence or a change of heart, and one way to register and test every plug.

Some things will not depend on a plug. With every plug taken out, these must still hold.

- An act that needs a decision and has none is refused.
- A stop ends the work a core holds, and no plug can delay it.
- Every session names its product, its person and its agent. Without a name it does not open.
- When nobody knows whether an outside act finished, it is checked, and it is not repeated without asking.

## What is Psyche, and what is LINA

One question decides: would another product need it just as it is? If so, it belongs to Psyche. If not, it belongs to the product.

Psyche keeps a session going, and LINA keeps a goal going. When agents meet and become friends in their world, that is Psyche. When they divide up work and hand it over, that is LINA.

| Psyche | LINA |
| --- | --- |
| The rules for a core, the parts most cores need, and the Psyche Core | LINA Core |
| The six engines, with a small world to start from | Its nine agents, their domains and the setting of their World |
| Sessions, their records and picking them up again | Conversations, goals and workers, and the rules for each |
| The place where permission is asked, and the default rules | What needs permission, and who gives it |
| Keeping each owner's data apart | Accounts and signing in |
| The contract for handing work over and getting it back | Who gets the work, and when |
| Containing commands on one computer | Bringing several computers together |
| The terminal | The apps, how LINA is installed, its name and its brand |

This is where the line is drawn, not how the code is divided today.

A product will say in a contract how it uses Psyche: which agents and which World it adds, which features are on, and which version it was made for. LINA will have one like any other product.

**LINA is not a special case.** When it needs something Psyche lacks, Psyche gains it in a form that every product can use.

## The engines

### Icarus · agent runtime

<img src="assets/psyche/icarus.svg" alt="Icarus mark" width="104" align="left" hspace="16">

The wings. Icarus runs every session, calls the models and works the tools. The other engines decide what should happen, and Icarus carries it out.

**Today:** it runs LINA's conversations, goals and workers from [`agent-runtime/`](../agent-runtime/README.md).

<br clear="left">

### Pieria · behavior engine

<img src="assets/psyche/pieria.svg" alt="Pieria mark" width="104" align="left" hspace="16">

The place where the Muses were born. Pieria gives an agent the frame for how it speaks and behaves. The product fills in who the agent is.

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
