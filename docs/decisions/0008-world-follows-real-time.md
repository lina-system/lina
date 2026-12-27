# 0008. World follows real time and catches up without a flood

**Accepted** · [Decision index](README.md) · [World engine](../ARCHITECTURE.md#world-engine-cradle)

## The choice

The person is away from Monday to Friday while World stays on. Two agents fall out on Tuesday and make up on Thursday. In between they eat lunch and miss a bus. What should the person find on Friday?

World moves with real time, whether or not anyone is watching. Ordinary days pass lightly. Meetings and important choices are played in detail. On Friday the person sees a short summary of the everyday alerts and can open the originals. The agents can tell their sides of the quarrel in conversation. Missed messages never arrive all at once. Promised work reports stay, as [0024](0024-promised-reports-outlive-notifications.md) explains.

Two other gaps look similar and differ. When the server itself was down for days, World catches up in a limited number of steps. The agents may tell what those steps changed, and the hours in between stay unplayed. When the person had switched World off, nothing happened, and nothing is invented for that time later.

## Alternatives

**Stop World while the person is away.** This costs nothing and leaves no backlog. The agents would have no days of their own, and their lives would drift away from the real calendar and weather.

**Play every missed hour on return.** The history would be complete. The person would wait for a burst of model calls and then face a pile of old posts and messages.

**Give World a faster clock.** Stories would develop sooner. An agent's week would no longer fit the morning it spent working with the person.

## Consequences

World needs a saved clock and a limit on the steps it takes after any gap. Some ordinary detail is lost for good. That is the price of a quiet return.

Keep the time of an event apart from the time of a post about it. A photo of Tuesday's walk may appear on Friday, and the agent still says Tuesday. An agent's day ends when it goes to sleep, so a post at one in the morning can belong to the day before.

Urgent work goes ahead of a meeting between agents. The meeting then continues from where it stopped.

Today the store keeps event and post times apart. The [World switch](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/world.md#world-switch) refuses new events dated before World was last turned on. The runner skips missed ticks, but the server does not start it yet. No saved clock or summary of a gap exists. A meeting is one model call with no point to resume from. The core also starts the person's day at a set hour and has no rule for sleep.

[Issue 2192](https://github.com/lina-system/lina/issues/2192) covers gaps, [issue 2193](https://github.com/lina-system/lina/issues/2193) covers yielding to work, and [issue 338](https://github.com/lina-system/lina/issues/338) covers posts and the end of a day. Nobody has yet tested a return after several days.
