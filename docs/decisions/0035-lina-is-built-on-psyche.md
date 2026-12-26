# 0035. Psyche sets the rules of a core and brings one, and LINA is a product built on them

**Accepted, not built** · [Decision index](README.md) · Extends [0034](0034-psyche-proposes-core-commits.md)

## The choice

A developer wants an agent for a repair shop. It should remember customers, follow the shop's own steps and ask before it orders a part. It needs none of LINA's nine agents, their setting or their apps. How much of LINA can they start from?

Everything that does the work. **Psyche holds all that an agent service needs in order to run. LINA is a product made with it.**

| | Psyche | LINA |
| --- | --- | --- |
| Holds | The rules of a core. The shared parts a core is built from: conversations, goals, permissions, records, messengers. Psyche Core, the default core built from them. The six engines. All storage with its tables. The program that runs work, kept apart from everything else, on the computer Psyche is on, and the rules for running work elsewhere. The library of methods and the shared contracts. How these parts start, stop, upgrade and are backed up | LINA Core, built from the shared parts: how the nine agents behave, the domain of each, and what needs permission. The setting of their World. The system of several computers: how a computer joins, which one takes a piece of work, and how work moves between them. The apps and the whole experience of using them. How LINA is installed and run. Its name and brand |
| Decides | How an agent remembers, acts, asks and stops | Who the agents are and how a person meets them |

When a person gives LINA a goal, Psyche keeps the goal, does the work, asks for permission and remembers the result. LINA is the voice that answers and the screen it appears on.

**The core is a place with published rules, and each agent service attaches the core that suits it.** Psyche brings one, Psyche Core. Used alone, Psyche runs with Psyche Core and default settings. A product can take Psyche Core and set it up in its own way, build a core of its own from the same parts, or attach any other core that keeps the rules. **Changing the core is how a developer makes Psyche their own:** they name another core, and the engines run on it without a change.

**LINA has a core of its own, LINA Core.** It joins Psyche's shared parts and adds the nine agents, their domains, what needs permission and the setting of World. The parts themselves stay in Psyche, so a repair to one reaches both cores. LINA says in a contract how it uses Psyche: which agents and domains it adds, which World, which features are on, and which version it was made for.

**LINA is not a special case.** Everything about agents belongs to Psyche and works in the same way for every product, and LINA uses it as any product does. When LINA needs something Psyche lacks, the shared part changes for every product, or the contract gains a setting that every product can use.

The rules give every core five duties:

1. **Define** which agents exist and whose word counts.
2. **Provide** the models, tools and material an agent may use.
3. **Permit** or refuse an act that needs a decision.
4. **Commit** a result as a record after checking it.
5. **Stop** any run at once.

A product can choose and add. It cannot leave out one of these duties.

**Psyche also runs by itself, in a terminal.** The terminal uses Psyche Core with its default settings, and only its screen is made for it. It starts with an agent that has a life and feelings of its own, in a small world that Psyche ships and that is not LINA's. A person can turn either off, and work goes on [as before](0007-world-and-work-independent.md).

## Alternatives

**Give Psyche only the engines and let every product write its core.** Every developer would then write goals, permissions and records again before the first agent could work. Today's core also has nothing in it that belongs to LINA alone: its code names none of the nine agents.

**Fix one core inside Psyche.** There would be nothing to choose. An agent service with other needs, such as another way to give permission, could then not use the engines at all.

**Divide the records between Psyche and LINA.** Memories would be Psyche's, goals and approvals LINA's. But a goal and an approval are part of any agent service, and keeping records is the work of Mnemosyne.

**Give Psyche the system of several computers too.** Every product would get it for free. Psyche would then also have to look after machines it does not run on, and most products need only one.

**Keep Psyche as the inside of LINA.** Nothing has to be separated. Every other use would then have to remove LINA first.

**Run LINA on Psyche Core.** There would be one core to keep. LINA could then decide only what that core lets a product set.

**Keep today's core as LINA's and write a new one for Psyche.** Less code would move. Goals, permissions and records would then exist twice, and each repair would be made twice.

## Consequences

Psyche gets a repository of its own in the owner's personal account, and is finished there ahead of LINA `0.1.0`. The code moves with its history, and the repository becomes public at that time. Until then the work stays in this repository, which remains LINA's afterwards. Its name, its releases and the address an installed LINA upgrades from do not change.

Psyche must not depend on LINA. Nothing in it uses LINA's apps, agents or installation, and where a shared part says "LINA" to a person or to a model today, it takes the name from the product. LINA takes one fixed version of Psyche and is tested with it.

Today one program, the node, both runs work and joins computers. It has to be divided: running work goes to Psyche, joining computers stays with LINA. Psyche alone does its work on one computer and never waits for another. A product that wants more computers builds that on Psyche's rules, as LINA does.

Mnemosyne will run either on a PostgreSQL that Psyche ships or on one that already runs elsewhere. Every product can choose either. The terminal takes the first, so a person installs no database.

The licence of Moirai and Cradle has to [allow their use as part of Psyche](https://github.com/lina-system/lina/issues/3088) before the repository becomes public.

The rules stay unstable until a second core has been tried with them.

A later change must not put a feature that any agent service could use into LINA, apart from the system of several computers, and must not put LINA's agents, setting or screens into Psyche.
