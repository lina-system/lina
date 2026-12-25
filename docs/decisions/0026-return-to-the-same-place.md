# 0026. Leaving and coming back keeps the draft and the place

**Accepted** · [Decision index](README.md) · [Resize and return](../design/web-app.md#resize-and-return)

## The choice

You are halfway through a note on page six of a survey report. A question arrives about another goal. You answer it and return. Meanwhile an agent has saved a new version of the report. What do you see?

You see page six of the version you were reading, with your unfinished note. The app tells you that a newer version exists. You decide when to open it.

The same rule covers a search, a file or a closed app. Going back restores the search words, the results and the row you chose. If an unfinished draft differs from the saved version, the draft opens first and the saved version stays available. LINA checks access again each time, so a restored screen never shows something you may no longer see.

## Alternatives

**Always open the latest version.** Nobody works from old material by accident. But the paragraph under your note could change or disappear while you were answering someone else.

**Save every draft as a new version.** Nothing is lost, and every device has it. Half-written sentences would then sit in the history beside finished versions, and an agent could take one for a decision.

**Ask before leaving a page with unsaved text.** This is easy to build. It interrupts every short detour and still loses the reading position.

## Consequences

A draft needs to remember where it belongs, which version it was written against and who wrote it. When the original changed in the meantime, LINA shows the difference before saving. Only calculations that used the changed data need another check. The cost is more state to keep and to clear when another person signs in.

Part of this works. [Web app tests](../../apps/web/src/kept-drafts.test.tsx) cover chat and goal drafts that survive a reload and never reach the next person who signs in. Another [test](../../apps/web/src/chrome.test.tsx) returns to the same scroll position in the goal list.

The rest is open. An unsaved Desk edit [holds back the reload](../../apps/web/src/desk-edit-recovery.test.tsx) because the app cannot restore it afterwards. We have not tested closing the app and opening an old address, or searching on one device and returning on another.

A later change must never replace what someone is reading or writing without their action. A message that may already have been sent follows [record 0015](0015-check-before-retry.md).
