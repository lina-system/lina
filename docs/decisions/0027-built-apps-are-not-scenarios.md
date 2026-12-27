# 0027. Apps that LINA builds are separate from scenarios

**Accepted** · [Decision index](README.md) · [What a scenario promises](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/LIBRARY-GUIDE.md#a-scenario-promises-one-familiar-result)

## The choice

A choir lends printed scores to its singers. Its librarian asks LINA for an app that tracks each loan and works out how many copies to reprint before a concert. Next season they want a different formula and all the old loans. Can a scenario do this?

A scenario combines actions that LINA already allows, and it accepts no code. The reprint formula is new code, and the loans are data that must outlive each version. So LINA builds an app. It writes the code and the screen, tests them and registers the app in LINA. The librarian keeps using it and asks for changes in conversation.

An agent may also build a tool for its own repeated work without being asked. The same rules apply to it.

## Alternatives

**Let scenarios contain code.** There would be one thing to learn and one catalog. Every scenario would then need the review, isolation and rollback that code needs, and opening a familiar card would no longer be harmless.

**Stretch the fixed toolkit.** A [view](../core/views.md) already keeps a list on the Desk and refuses anything that would run. It suits the loan list. Adding formulas one by one would slowly turn it into a programming language.

**Treat every app as an outside software project.** The person gets ordinary code they can take anywhere. They would also have to host and repair it themselves.

## Consequences

Building an app grants no new access. Sending, paying and publishing still need [approval of the exact act](0013-approve-the-exact-act.md). Assignments, handoffs and history stay in LINA itself, so an app holds only what its own job needs.

Apps run on the person's own LINA server, which has to run generated code safely. How it isolates and shares apps is undecided.

None of this is built. It is planned for 0.2.0. Today a worker can show a web page it made through a [preview](../core/preview.md), which closes when the run ends. The core serves scenario definitions, and [no conversation starts one yet](https://github.com/lina-system/lina/issues/853). The architecture does not yet say which module owns a built app, and its "Apps" module means LINA's own clients.

These points need proof before an app can be relied on:

- its data survives a change
- a changed calculation is compared with past results before it is registered
- an earlier version can return without losing data
- each team member reaches only what they are allowed

A later change may let a scenario open an app. It must keep code out of the scenario and give the app no access of its own.
