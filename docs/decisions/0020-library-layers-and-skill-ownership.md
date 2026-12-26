# 0020. Official methods stay fixed at run time and each agent owns its skills

**Accepted** · [Decision index](README.md) · [Library](../ARCHITECTURE.md#library)

## The choice

One agent files supplier invoices. It learns that a supplier sends corrections under the same number, so it writes a skill that keeps the latest file. Another agent compares contract drafts, where the earlier file matters just as much. Should "keep the latest" reach the second agent too?

It should not. Official playbooks, work kits and skills change only through a reviewed release. An agent writes and improves skills in its own list. When a person changes who is responsible for an area, the previous agent copies the skills that work needs. Each agent then edits its own copy. Helping a colleague once copies nothing.

## Alternatives

**Share one list among all of a person's agents.** A fix would reach everyone at once. An exception from one field would also appear in every other field, and the right method would be harder to find.

**Let agents edit the official files.** There would be one text per method. An upgrade would then have to overwrite the agent's change or keep an unreviewed one.

**Allow only reviewed methods.** Every method would be tested before use. Small lessons would wait for a release, or the person would have to maintain them.

## Consequences

Two agents may learn the same lesson twice, and copies drift apart. Later changes must keep official files out of an agent's reach. A skill must never add permissions.

A person's own skill should win over an official one with the same name. Worker runs do not consider personal skills yet, and [storage for them](https://github.com/lina-system/lina/issues/655) is still open. An agent's skill ranks below an official one today.

The core already stores versioned agent skills, records which version a run used, and copies selected skills on a handover. Its check covers format and secrets only, and a new skill is active at once. The design requires a [test that includes earlier failures](https://github.com/lina-system/lina/issues/2606) before reuse. An agent can restore an earlier version, but nothing does so automatically when a change makes results worse.

Skills and tools on a node should change together during maintenance. Today a run that waited at a usage limit [stops as unverified](../core/goals.md#runs-at-a-usage-limit) if the skills folder changed meanwhile. Finishing on the earlier version is untested.

Two documents lag behind. The [permission rules](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md) say that an agent never writes a skill, which holds only for skill folders on disk. The [Larnax overview](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/README.md#certified-workflows) says that workers load only files merged into the repository. Agent skills live in the database and reach workers too.
