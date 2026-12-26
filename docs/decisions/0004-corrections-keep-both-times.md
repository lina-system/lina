# 0004. A correction keeps the old value and rechecks only what used it

**Accepted** · [Decision index](README.md) · [Carry a correction into work](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/ontology.md#carry-a-correction-into-work)

## The choice

In April an agent prepares three statements for March. Two use a 12 percent fee. The third is a flat amount. In May the person learns that the fee dropped to 10 percent on March 1. Which fee applied in March, and why does the April report say 12?

Both questions need an answer. The fee for March is 10 percent. The report says 12 because that was the value LINA knew in April. LINA keeps both values and records two times, when the fee changed and when LINA learned of it. It rechecks the two statements that used the fee and leaves the third closed.

## Alternatives

**Overwrite the old value.** There is only one number to read. Nobody can then explain the April report, or tell a mistake from a value that was right when it was used.

**Keep one time for each value.** A simple history is enough when news arrives at once. Here it would suggest either that the fee changed in May or that LINA already knew in March.

**Recheck everything in the project.** This is thorough and needs no record of use. It reopens finished work the fee never touched and buries the two statements that matter.

## Consequences

Work has to record which value it used at the time it used it. The original statement stays as delivered. LINA makes a corrected copy, shows what changed and why, and tells the person. Changing a ledger, paying or sending again needs [its own approval](0013-approve-the-exact-act.md).

If two equally credible values conflict and their order is unknown, LINA leaves the question open. Arrival order settles nothing. When the order is known, the later one applies. One correction fixes its own case. A repeated one can become a [habit](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#habits-from-repeated-corrections-memoryhabits).

Only part of this exists. A correction to a finished goal [opens a linked follow-up](../core/goals.md#held-judgements-and-linked-goals) and leaves the goal done. A replaced memory line [keeps its text, date and sources](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/pages.md#contested-facts). A project milestone keeps its earlier due dates and [when each was recorded](../store.md#roles-and-row-level-security). It has no field for when a change took effect. The store can find the tasks and reminders that used a corrected date, but nothing in the running product submits such a correction. [Moving the task and reminder](https://github.com/lina-system/lina/issues/1544) and [holding the old reminder](https://github.com/lina-system/lina/issues/1752) are open. Statements and other files are outside that lookup. Nobody has verified that LINA finds every result that used a wrong value.

A later change must keep both answers available, the value that applies and the value LINA knew then.
