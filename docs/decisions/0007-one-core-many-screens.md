# LINA 0007. One core serves every screen, and the result comes first

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · [Web app](../design/web-app.md)

## The choice

An agent has prepared the second draft of a leaflet. You open the goal on your computer, write half a note under page six, and leave to answer something else. A new draft arrives. At ten the agent owes you a report, and your phone is on silent. What do you see when you come back, and on which device?

**Clients are thin.** The core keeps the records, checks permissions and commits results. Apps and LINA OS show them through the [client protocol](../../contracts/README.md). A client never keeps its own version of a fact or a permission, and the core never depends on which client is asking. The apps stay in this repository and LINA OS in its own.

**The result fills the goal screen.** Conditions and evidence stay beside it, and you type under it. A comment is an instruction and never an approval. The frame is the same for every goal, and only the middle changes with the work.

**You come back to the same place.** You see page six of the version you were reading, with your unfinished note. The app says that a newer version exists, and you decide when to open it. Access is checked again each time, and the next person who signs in never sees your draft.

**A promised report arrives.** It appears in the conversation at the agreed time, also when nothing changed. LINA has no setting that turns notifications off: replies, approval requests and reports are always delivered, and silence belongs to the messenger or the device. **A spoken promise counts.** When an agent names a clear time, such as "I'll tell you at nine tomorrow", it is scheduled by itself, shown as scheduled and easy to cancel. Without a clear time nothing is scheduled.

**You can say whether an answer was good.** LINA's apps offer good or bad on every answer and result, with a short reason you can pick or skip. Psyche leaves this rating optional. LINA requires it. LINA declares it as `explicit` in the `feedback` block of its product contract, and Psyche collects it in `psyche_corpus` ([Psyche 0013](https://github.com/thisisjun786/psyche/blob/9a9537acedf8cb73c9b0be42298fa302fb427395/docs/decisions/0013-twelve-modules-three-axes-four-layers.md#in-kept-used)). LINA also passes on four signals:

- a goal that was accepted or sent back
- a draft changed during approval, with its text before and after
- a card in the feed that was shown
- what the person did with that card

A rating never interrupts, and no answer waits for one.

**Older clients keep working.** Before an installed app or LINA OS ships, clients get releases of their own, and the core accepts older ones for a stated period.

## Alternatives

**Make the goal a chat.** Everyone knows how a chat works. The leaflet would scroll away with each reply.

**Always open the latest version.** Nobody works from old material by accident. The paragraph under your note could vanish while you were away.

**Hold reports while notifications are off.** The conversation stays quiet. You could not tell a delay from a broken promise.

**Learn only from behaviour.** Nobody has to press anything. Silence can mean satisfied, busy or annoyed.

**Move the apps to their own repository.** They lived in one until December 2026. A feature that touched both sides needed two pull requests in the right order.

## Consequences

A draft remembers where it belongs, which version it was written against and who wrote it. A promised report needs a stored time and a place in the conversation.

Kept drafts work in the web app. The result-first screen, scheduling a spoken promise, the rating and support for older clients are not built. Today the web app opens a goal on its progress tab and still has a notification switch.

Look at the repository split again if another team takes over the apps or a change rarely touches both sides.

A later change must not replace what someone is reading without their action, must not cancel, delay or hide a promised report, must not treat a comment or a rating as an approval, and must not ship an app without the rating.
