# 0035. LINA is built on Psyche's common core, and everything that runs an agent service is Psyche's

**Accepted, not built** · [Decision index](README.md) · Extends [0034](0034-psyche-proposes-core-commits.md)

## The choice

A developer wants an agent for a repair shop. It should remember customers, follow the shop's own steps and ask before it orders a part. It needs none of LINA's nine agents, their setting or their apps. How much of LINA can they start from?

Everything that does the work. **Psyche holds all that an agent service needs in order to run, the core included. LINA is a product made with it.**

| | Psyche | LINA |
| --- | --- | --- |
| Holds | The common core: conversations, goals, permissions, records, messengers, devices. The six engines. All storage with its tables. The programs that work on each device. The library of methods and the shared contracts | How the nine agents behave, and the domain of each. The setting of their World. The apps and the whole experience of using them. How LINA is installed and run. Its name and brand |
| Decides | How an agent remembers, acts, asks and stops | Who the agents are and how a person meets them |

When a person gives LINA a goal, Psyche keeps the goal, does the work, asks for permission and remembers the result. LINA is the voice that answers and the screen it appears on.

**There is one core.** A product does not write its own. It builds on the rules the common core publishes, and it says in a contract how it uses Psyche: which agents and domains it adds, which World, which features are on, and which version it was made for. LINA has such a contract like any other product.

The core keeps five duties, whatever product runs on it:

1. **Define** which agents exist and whose word counts.
2. **Provide** the models, tools and material an agent may use.
3. **Permit** or refuse an act that needs a decision.
4. **Commit** a result as a record after checking it.
5. **Stop** any run at once.

A contract can choose and add. It cannot switch off one of these duties.

**Psyche also runs by itself, in a terminal.** The terminal is one more way to use the same core. It starts with an agent that has a life and feelings of its own, in a small world that Psyche ships and that is not LINA's. A person can turn either off, and work goes on [as before](0007-world-and-work-independent.md).

## Alternatives

**Let each product bring its own core.** An earlier draft of this record said so. Psyche would then hold only the engines, and every developer would write goals, permissions and records again before the first agent could work. The core also has nothing in it that belongs to LINA alone: its code names none of the nine agents.

**Divide the records between Psyche and LINA.** Memories would be Psyche's, goals and approvals LINA's. But a goal, an approval and a connected device are part of any agent service, and keeping records is the work of Mnemosyne.

**Keep Psyche as the inside of LINA.** Nothing has to be separated. Every other use would then have to remove LINA first.

**Write a second, smaller core for the terminal.** It would be light. Two cores would then have to agree on every permission and every record, and each repair would be made twice.

## Consequences

Psyche gets a repository of its own in the owner's personal account, and is finished there ahead of LINA `0.1.0`. The code moves with its history, and the repository becomes public at that time. Until then the work stays in this repository.

Psyche must not depend on LINA. Nothing in it uses LINA's apps, agents or installation, and where the core says "LINA" to a person or to a model today, it takes the name from the product. LINA takes one fixed version of Psyche and is tested with it.

What the terminal needs in order to use the common core without a separate database installation is still open.

The licence of Moirai and Cradle has to [allow their use as part of Psyche](https://github.com/lina-system/lina/issues/3088) before the repository becomes public.

A later change must not put a feature that any agent service could use into LINA, and must not put LINA's agents, setting or screens into Psyche.
