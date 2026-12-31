# 0024. A promised report arrives even with notifications off

**Accepted, amended 2026-12-30 and 2027-01-01** · [Decision index](README.md) · [Outgoing notifications and pacing](../core/goals.md#outgoing-notifications-and-pacing)

> **Amended 2026-12-30.** The owner dropped the idea of turning notifications off inside LINA, whether for everything, by kind or by agent. LINA always delivers replies, approval requests and reports, and silence is left to the settings of the messenger or the device. A promised report still arrives in the conversation at the agreed time. Where the text below describes a notification setting or finer switches, read it as the earlier design, which existing code still follows until it is removed. The [design map](../../.design-map/decisions.json) records the decision as `remove-notification-mute-concept`, and its `services/telegram-report` card holds the current criteria. The original reasoning is kept below.

> **Amended 2027-01-01.** A promise that an agent makes in conversation counts too. When it names a clear time, such as "I'll tell you at nine tomorrow", Psyche's [shared scheduler](0038-multi-server-psyche-and-shared-backend.md) books it by itself. The conversation shows that it is booked and lets the person cancel it. Without a clear time nothing is booked. No engine judges whether a direct schedule or a promised report may go out, and none holds one back. That judgment is only for greetings and check-ins that nobody was promised. This is not built. The design map records the decision as `spoken-promise-auto-schedule`.

## The choice

An agent has agreed to report at ten each morning on the flood level near a campsite. The person turns notifications off for a driving lesson. At ten the level has not changed. What should happen?

The report appears in the conversation at ten, and the phone stays silent. The person reads it after the lesson. An unchanged level is still the answer they were promised.

Writing a report and ringing a phone are separate acts. The notification setting controls only the ringing. LINA has no do-not-disturb mode, and an agent cannot ring through the setting because it thinks something is urgent.

The agent may change how often it checks the level. It may not move the agreed time of the report.

## Alternatives

**Hold reports while notifications are off.** The conversation stays quiet too. The person would open it after the lesson and find nothing, with no way to tell a delay from a broken promise.

**Add quiet hours with an urgent exception.** A real emergency could get through. The person would have to trust each agent's idea of urgent, and "off" would no longer mean off.

**Report only when something changed.** There is less to read. Silence could then mean no change or a failed check.

## Consequences

Every promised report needs a stored time and a place in the conversation, whatever the notification setting says. The cost is that an important alert can wait unseen while notifications are off.

The core already keeps the two apart. A [repository test](../../core/tests/goal_suite/tick.rs) turns notifications off, reopens the store and finds one report at the agreed time, with no alert then or later. It uses a built-in check without a model.

Two things differ from this choice today:

- A routine protects one promised time. Later runs of a daily report are ordinary runs, and the agent can [finish them without a message](../core/routines.md#routine-results).
- The person should also be able to turn off one kind of notification or one agent. Today there is a single switch for everything. [Issue 177](https://github.com/lina-system/lina/issues/177) tracks the rest.

Nobody has yet checked what a phone shows when the person opens an old notification for something already settled on a computer. It should show the outcome and ask nothing again.

A later change may add finer switches. Each one may silence an alert. None may cancel, delay or hide a promised report.
