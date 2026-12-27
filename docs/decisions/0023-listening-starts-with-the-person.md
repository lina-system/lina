# 0023. The glasses listen only while the person has the app open

**Accepted** · [Decision index](README.md) · [Before anything is collected](../core/capture.md#before-anything-is-collected)

## The choice

A person wears the glasses to a school meeting with the LINA app closed. Halfway through they say, "Lina, note that date." Should the glasses catch it?

The glasses hear nothing, including the agent's name. They work only while the person has the app open. Putting them on starts nothing, and closing the app ends all listening.

The person opens the app and the meeting goes on. A teacher remarks that Lina seems to keep the family calendar. The agent stays silent, because nobody asked it for anything. Then the person says, "Lina, when is the school trip?" That is a request, so the agent answers. The remark stays in the meeting record.

## Alternatives

**Always wait for the name.** The person could ask for help without touching anything. To catch a name, the microphone has to hear everything before it, including people who never agreed to that.

**Start when the glasses are put on.** There is nothing to remember. Someone who wears them all day to see would also be recording all day.

**Answer whenever the name is heard.** This rarely misses a request. It also interrupts a meeting each time someone mentions the agent.

## Consequences

The person must open the app before they need it, and a request made too early is lost. In return, a closed app has one simple meaning for everyone in the room.

The app has to show whether it is listening and stop at once when it closes. Telling a request from a mention needs a judgment, which will sometimes be wrong. Tests need both kinds of sentence. Speech that was heard remains [outside evidence](../core/capture.md#grade-and-provenance), so a request by voice alone approves nothing.

Listening is not built. The [glasses client](../../apps/README.md#glasses-client) shows a conversation and takes answers by press. Its manifest asks for network access only.

This record settles the outer limit. The [capture guide](../core/capture.md#before-anything-is-collected) also requires a listening session that the person opened, and that rule applies inside the open app. Within those limits, the person decides when listening and meeting recording are on. LINA sets no further product rule in advance, including for the time while the display is off. A meeting transcript follows the existing [30-day retention](../core/capture.md#retention), and the summaries and memories refined from it stay.

[Issue 1970](https://github.com/lina-system/lina/issues/1970) covers the session rules and people nearby. [Issue 48](https://github.com/lina-system/lina/issues/48) covers the visible state.

A later change may make the app quicker to open. It must never let the glasses listen before the person has opened it.
