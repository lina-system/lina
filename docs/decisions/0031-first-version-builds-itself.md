# 0031. 0.1.0 is complete when LINA can be used to develop LINA

**Accepted** · [Decision index](README.md) · [Version numbers](../development/versioning.md#version-numbers)

## The choice

The owner notices that a finished goal still shows an open question. They describe the bug to LINA. A worker fixes the code, and every core test passes. But the approval card never appears in the web app, so the owner merges the fix and upgrades the server from a terminal. Is 0.1.0 complete?

It is not. The owner had to leave LINA to finish the work. Version 0.1.0 is complete when the owner can do all their agent work in LINA, including fixing and developing LINA itself. Bugs may remain if LINA can be used to fix them.

## Alternatives

**Ship the core alone and leave the apps for later.** This was the earlier definition. It is smaller and can be tested through the API. It could pass while nobody can use the product for a day.

**Call it complete when its planned issues are closed.** Progress is easy to count. A closed list does not show that the parts work together.

**Wait for everything LINA is meant to become.** The first version would feel whole. Daily use would start much later, and so would the lessons from it.

## Consequences

The web app, installation, backup, restore and upgrade belong to 0.1.0, beside conversation, goals, approvals and memory. So do [coding tools a person names](0018-external-tools-only-when-named.md). World, reading mail and building apps move to 0.2.0.

Three questions get separate answers. Does LINA work on its own? Does it work as one experience across the person's devices? Can it be trusted over a long time? Passing one proves nothing about the others. Checks start with small parts that can be repeated, without waiting for the whole.

Public plans still describe the earlier scope:

- The versioning guide ends the alpha when the declared milestones close. The [declared list](../../.github/release-milestones.json) still includes World.
- The [roadmap](https://github.com/lina-system/lina/issues/1) keeps client apps separate, and the [acceptance test](https://github.com/lina-system/lina/issues/2219) runs through the API without them.
- Support for [more named coding tools](https://github.com/lina-system/lina/issues/2077) has no target version.

None of the three questions has been answered. LINA can already take a code task in its own Git storage to a [checked and merged pull request](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/storage.md#current-storage-layout). This record found no evidence of a change to LINA itself that went from conversation to an upgraded server entirely in LINA. Whether 0.1.0 needs containers for work is undecided, and so is what happens if a promise is missed.

A later change may move a feature between versions. It must keep this test of use.
