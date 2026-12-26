# 0035. LINA is a product built on the Psyche System, and a product brings its own core

**Accepted, not built** · [Decision index](README.md) · Extends [0034](0034-psyche-proposes-core-commits.md)

## The choice

A developer wants an agent for a repair shop. It should remember customers, follow the shop's own steps and ask before it orders a part. It needs none of LINA's nine agents, their setting or their apps. Can they start from what LINA is made of?

They can when the engines know nothing about LINA. **The Psyche System is complete by itself and runs in a terminal without LINA. LINA is one product built on it.**

| | Psyche System | LINA |
| --- | --- | --- |
| Gives | The ability to act, remember, live and work | Who the agents are and how a person meets them |
| Pieria | How an agent gets a voice and a role | The agents of LINA and their voices |
| Moirai | How memory and relationships form | What the agents remember of this person |
| Cradle | How any world moves | The setting of LINA's World |
| Mnemosyne | How records are kept and restored | LINA's records and their schema |
| Larnax | How a method is found and assembled | The methods LINA uses |

Take LINA's content away, and Psyche still works. Put other content in, and the result is a different product.

**The core is a place that a product fills.** Psyche says what a core must do, and each product brings one that does it:

1. **Define** which agents exist and whose word counts.
2. **Provide** the models, tools and material an agent may use.
3. **Permit** or refuse an act that needs a decision.
4. **Commit** a result as a record after checking it.
5. **Stop** any run at once.

LINA Core is LINA's implementation, with many devices, approval cards and teams. Psyche ships a small core of its own for the terminal. Psyche starts with an agent that has a life and feelings of its own, in a small world that Psyche ships and that is not LINA's. A product or a person can turn either off, and work goes on [as before](0007-world-and-work-independent.md).

## Alternatives

**Keep Psyche as the inside of LINA.** Nothing has to be separated. But LINA's names and rules then stay in the engines, and every other use has to remove them first.

**Leave the core out of Psyche's design.** Psyche would look simpler. Nobody would then say who permits and who commits, and each product would find out by accident.

**Start with World and feelings off.** The first run would be lighter and look like any other coding agent. It would also hide what sets Psyche apart, and few people would find the switch.

**Split the repository now.** Both sides would be clean from the first day. But in the 30 days before this decision, 81 of the 93 merges that changed an engine also changed the rest of LINA. Each of those would have become two pull requests with matching versions.

**Write the full core specification first.** Developers could start early. A specification drawn from one core would describe LINA Core and nothing else.

## Consequences

Before `0.1.0`, the engines move out of the core with their code, LINA's content leaves the engines, and Psyche must install and run entirely without LINA. All six engines work there: a person talks in a terminal, gives a job, closes the program, and finds the memory, the records and the unfinished job again. The repository stays one. It is split later, with its history, once most changes to Psyche no longer touch LINA.

The five duties are fixed now. Their details follow from the protocol between Icarus and the core today, and become a stable specification only after LINA Core and the terminal core both pass the same tests.

Dependencies point one way: LINA may use Psyche, and nothing in `psyche/` may use the core, the apps or the services.

The licence of Moirai and Cradle allows their use only [as part of LINA](../licenses.md). It has to change before Psyche is published on its own. The owner decides those terms.

A later change must keep LINA's names, agents and setting out of the engines, and must keep a core from skipping any of the five duties.
