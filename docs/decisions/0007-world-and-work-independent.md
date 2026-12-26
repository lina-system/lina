# 0007. World can be off and work is unchanged

**Accepted** · [Decision index](README.md) · [World switch](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#world-switch)

## The choice

Two agents quarrel in World on Thursday night. One of them owes the person a release checklist on Friday morning. Should the quarrel make the checklist late or careless? If the person turns World off that night, does the checklist still arrive?

It arrives on time, with the same facts and checks, in every case. World has one switch for the whole install, on or off. Off stops the simulation and everything it would send. Accepted work and registered routines keep their deadline, evidence, quality and approvals either way. While World is on, tone and favours nobody asked for may differ.

World owns the original record of what happened there. The core checks who may read it and passes it on.

## Alternatives

**Keep World always on.** Every agent would have a life to draw on, and there would be one state to test. A person who only wants the work done could not decline the simulation.

**Copy World events into the core's work records.** One store is easier to query. Resetting World would then touch work records, and fiction would sit beside facts that work relies on.

**Let mood affect work.** A sulking agent that delivers late may seem more lifelike. The person could no longer rely on a promise.

## Consequences

Work can never depend on World. A goal may recall a World event as a labelled clue, and it still needs a real source for every fact. A private invitation is a different matter. An agent may put off watching a film together. It may not put off accepted work or an earlier promise.

Every part that adds World behaviour must first pass the [World matrix](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#world-switch), which compares the same work with World off, calm and upset. Each new feature pays that cost.

Off and broken are different states. A World that is on and stays broken stops the product, as [0016](0016-required-module-failure-stops-product.md) explains. The code does not do this yet. The server does not start the World runner, and the runner's own loop logs a failed cycle and continues. The [architecture](../ARCHITECTURE.md#world-engine-cradle) says only that work goes on when World is stopped.

The switch exists in the API, and a new install starts with World off. World records still live in the core's `world` code because the separate module is not built. [Issue 2191](https://github.com/lina-system/lina/issues/2191) tracks its independent state and failure rule.

The matrix uses a scripted engine and plays no goal session. The deadlines of tasks and monitors, and the wording of a real model after a quarrel, remain unverified. [Issue 181](https://github.com/lina-system/lina/issues/181) covers work under a mood.
