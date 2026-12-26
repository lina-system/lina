# 0012. A lead agent fronts a team of any size up to nine

**Accepted** · [Decision index](README.md) · [The person's assignments](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#the-persons-assignments)

## The choice

You work with three agents. This afternoon one has to check invoices and another has to finish a grant application. You ask, "What comes first?" Who answers, and does that agent now own both jobs?

The lead answers. It looks at your schedule and at how much each job matters, then sets the order. The other two still own their results. The lead asks you only when the order would break a clear instruction or a deadline already promised.

A personal team has one to nine agents, and one of them is the lead. If you choose one agent, it leads. If you choose several, the first one leads until you pick another. Nine is a working estimate of how many colleagues a person can keep in mind. It is no technical limit and no target.

## Alternatives

**Offer only one agent.** You never wonder whom to ask. This option was considered seriously. It would take away the choice to have separate colleagues who each build up experience in their own field. One agent for everything remains a valid team.

**Let the agents agree on the order and ask the person when they cannot.** Each agent knows its own work best. But the person becomes the referee whenever two jobs collide.

**Set no upper number.** People could build any team they like. They would also have to remember who does what.

## Consequences

Changing the lead moves no goals and no memories. The role gives no extra access and no right to approve. A later change must keep both rules, and a team of one must work fully. The cost is an extra step, which could slow answers or blur who is responsible. Nobody has measured that, or which team size works best.

Today the core saves the lead and sends it messages that name no agent, unless they [match another agent's area](../core/goals.md#unified-intake). A [test](../../core/tests/goals_suite/lead.rs) checks that a new lead cannot act on other agents' goals.

Setting the order is not built. The [agent roles guide](../AGENT-ROLES.md#how-lina-agents-work-together) also says that a lead cannot direct another agent's work. That guide must explain how the order reaches each agent before anyone builds it.

Setup differs too. On a new server, the [installer](../../deploy/server/install.sh) creates LINA and makes it the lead. It offers no choice of a first agent. We found no limit on the number of agents in the core, which fits this decision.

[Record 0011](0011-acceptance-moves-responsibility.md) explains how a goal changes hands.
