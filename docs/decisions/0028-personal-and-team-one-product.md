# 0028. Personal and team use are one product with different rules

**Accepted** · [Decision index](README.md) · [Personal and group records](../ARCHITECTURE.md#cognition-engine-moirai)

## The choice

Five people at a design studio use LINA. On Sunday one of them tells their own agent at home that they may leave in spring. On Monday the studio plans its spring projects. Does the studio's agent know? Does a colleague without a personal agent miss anything?

The answer to both is no. Personal and team use share one app and one engine. Either works without the other.

| | Personal | Team |
| --- | --- | --- |
| Who works together | One person with [one or more agents](0012-lead-agent-and-team-size.md) | Confirmed members with one agent per workspace |
| World | On or off | None. The agent writes articles about team decisions. |
| Who sees what | [Agents share the person's day](0002-shared-day-private-interpretation.md) | Members see every team decision and its reason. Direct messages stay private. |

A company can have several workspaces. A personal agent may read team information that its person can see. It never joins the team chat, and nothing its person told it reaches the team's agent.

## Alternatives

**Build two products.** Each could stay simpler. Every fix to memory or approvals would then be needed twice.

**Bring personal agents into the team chat.** Nobody would explain team news to their own agent. But one careless reply could reveal its person's private life.

**Use one agent for the whole company.** It would see every connection. It would also mix groups that work separately.

**Allow guests.** An outside photographer could join for one project. Every search and summary would then need a second level of access.

## Consequences

Every feature has to define its behaviour in both modes. A later change must keep private conversations out of team search, summaries and notifications. Agents of different workspaces do not work together until the owner has checked those boundaries and decided again.

Team use comes after 0.2.0, and most of it is not built. The store can already mark a memory as [a person's or a group's](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#scopes-rls-and-trust-grades). Goals and decisions still open only for the owner. We found no workspaces, member accounts or member chat in the core.

[World has one switch](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#world-switch) for the whole install, so two spaces on one server cannot differ. The architecture lets personal and group records cross only through explicit sharing, and does not say whether joining a team counts.

[Issue 2142](https://github.com/lina-system/lina/issues/2142) tracks this separation, but speaks of several agents per team. A [store test](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/core/tests/store_rules/holder_isolation.rs) covers separate memories. Nobody has tested two people on one server. [Record 0029](0029-team-authority.md) covers who decides.
