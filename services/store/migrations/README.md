# Store migrations

A migration takes its final number in the last push before the queue. That number is above every migration number on the base of that push. For a queue entry, the base is `main` with the entries ahead of it. Two files do not share a number.

Run the check against freshly fetched `main` before that push and again before enqueueing: [Before the last push and before enqueueing](../../../.agents/skills/store-migration/SKILL.md#before-the-last-push-and-before-enqueueing).
