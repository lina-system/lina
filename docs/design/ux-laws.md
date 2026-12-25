# UX laws

> Architecture: [Apps](../ARCHITECTURE.md#apps)

[Design notes](README.md) · [DESIGN.md](../../DESIGN.md) · [Feature map](../../apps/.agents/skills/verify-lina-app/features/README.md)

Twelve rules that hold on every screen. The feature map says what each screen does. These say what no screen may break. Look and values are in [DESIGN.md](../../DESIGN.md).

Each law gives the rule, why it exists, a check that can fail, and what holds it today. `Decided` means the owner chose it. `Proposed` means it follows from the sources and waits for the owner. When two laws collide, protect the person's words and anything that leaves LINA first.

## 1. Come back to where you were

Opening something, acting on it and going back returns the person to the same item, reading position, search words and draft. `Decided`

- **Why.** Work with several agents is a chain of short detours. Apple asks apps to restore the [last position and layout](https://developer.apple.com/design/human-interface-guidelines/launching). In an interruption study, a [clear cue](https://gregtrafton.com/papers/trafton.hfes05_0.pdf) at the last action helped people resume and a subtle one did not.
- **Check.** Type half a sentence, scroll, open a search result, answer something, press Back. Fail if the query, the chosen row, the scroll position or the sentence differs.
- **Held by.** [chrome.test.tsx](../../apps/web/src/chrome.test.tsx), [kept-drafts.test.tsx](../../apps/web/src/kept-drafts.test.tsx), [web app invariant](web-app.md#invariant). In the prototype, a search result that opens in a conversation does not return to the search.

## 2. Nothing moves by itself

A pane, list or order changes only because the person acted or a named state changed. Opening a detail never removes the list it came from. New content waits while someone reads or types. `Decided` for panes, `Proposed` for new content.

- **Why.** An earlier conversation could dismiss the goal list ([#1561](https://github.com/lina-system/lina/issues/1561)). WCAG requires [repeated navigation in the same order](https://www.w3.org/WAI/WCAG22/Understanding/consistent-navigation.html).
- **Check.** Walk the path one press at a time and write down the panes before and after. Fail if one leaves without a cause you can name. Let a new version arrive while typing. Fail if the focus, text or place moves.
- **Held by.** [Fold rule](web-app.md#goal-conversations), [desk-edit-recovery.test.tsx](../../apps/web/src/desk-edit-recovery.test.tsx). No test covers a new report version arriving during reading.

## 3. Claim only what is proven

Pressed, accepted, running, unknown and done are five different things. A goal is done when nothing is left, including checks and delivery. A value that was not read is unknown, never zero. `Decided` for remaining work, `Proposed` for the rest.

- **Why.** HTTP defines "accepted" as [noncommittal](https://www.rfc-editor.org/rfc/rfc9110.txt). After a lost connection the client [cannot know](https://stripe.com/blog/idempotency) whether the action happened.
- **Check.** Cut the connection right after Send. Fail if the screen says sent or failed, or offers to send again before it has looked. Finish a file but not its delivery. Fail if the list says done. Disconnect a machine. Fail if its gauges read 0%.
- **Held by.** [State follows evidence](web-app.md#state-follows-evidence), [settings-spending.test.tsx](../../apps/web/src/settings-spending.test.tsx), [goal-talk.test.tsx](../../apps/web/src/goal-talk.test.tsx) for a second send. The cut after Send has no end-to-end test.

## 4. One fact, one value, one word

The same goal shows the same progress in the list, card, detail and search. The same action has the same label and the same button order everywhere. A second measure names its unit. `Proposed`

- **Why.** People compare screens without meaning to. Two numbers for one goal make both useless.
- **Check.** Pick one goal and one approval. Write down every number, state word and button label for them on every screen. Fail on any difference that has no named reason.
- **Held by.** [Screen state words](../../apps/.agents/skills/verify-lina-app/features/README.md#screen-state-words). Nothing compares numbers across screens.

## 5. Show exactly what will leave

Before anything goes out in the person's name, the approval shows the recipient, the full text and the attachments. The approval covers that version only. If any of them changes, ask again. `Decided` for the final draft, `Proposed` for asking again.

- **Why.** OpenAI's agent guide says to show [the recipient and the content](https://developers.openai.com/api/docs/guides/agents/guardrails-approvals) and to bind approval to those exact arguments. GitHub [dismisses stale approvals](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/about-protected-branches) the same way.
- **Check.** Cover everything except the approval. Fail if you cannot say who receives what. Change the recipient from another device. Fail if the old approval still works. Fail if a message in the person's name offers "do not ask again".
- **Held by.** [Approval in words](cards.md#questions-and-approvals), [approval-words.test.tsx](../../apps/web/src/approval-words.test.tsx). The full text and the changed version have no app test.

## 6. Undo first, confirm last

If an action can be undone, do it and offer undo. Ask first only when it cannot be undone or it leaves LINA. A confirmation lists what will change, and its button names the action. `Proposed`

- **Why.** Apple says to avoid alerts for [common, undoable actions](https://developer.apple.com/design/human-interface-guidelines/alerts), even destructive ones. People asked to approve too often [may stop paying attention](https://www.anthropic.com/engineering/claude-code-sandboxing). Carbon prefers a dialog for destructive actions; we follow it only where undo is impossible.
- **Check.** List every confirmation. Fail if its action has an undo. List every action without a confirmation. Fail if it cannot be taken back.
- **Held by.** [desk-versions.test.tsx](../../apps/web/src/desk-versions.test.tsx) for file versions.

## 7. Answer the hand at once, then be honest about the wait

A press changes the screen within 0.1 s. Show no spinner before 1 s, except a chat reply, which shows that it is under way at once. Past 10 s, name the current step and when it last moved. Show a percentage only when it is counted. `Proposed`

- **Why.** The [0.1, 1 and 10 second limits](https://www.nngroup.com/articles/response-times-3-important-limits/) are old and approximate, but Fluent's [wait guidance](https://fluent2.microsoft.design/wait-ux) points the same way. An agent's total work is often unknown, so a guessed percentage breaks law 3.
- **Check.** Slow the network. Press once. Fail if nothing changes at once, or if the press can be repeated and counted twice. Leave a goal running. Fail if a stalled goal looks the same as a moving one.
- **Held by.** The [ring rule](cards.md#card-layout) for counted progress. No test measures the 0.1 s.

## 8. Interrupt once and land on the spot

One notice per matter. Opening it lands on the exact card or file. When notices are off they are off, with no agent exception and no separate quiet mode, and a promised report still arrives in the conversation on time. `Decided`

- **Why.** Apple says not to send [several notifications for the same thing](https://developer.apple.com/design/human-interface-guidelines/notifications). Notices at a [natural break](https://interruptions.net/literature/Iqbal-CHI08.pdf) frustrate less than immediate ones.
- **Check.** Leave a question unanswered for a day. Fail if it notifies twice. Open a notice. Fail if the person still has to look for the item. Turn notices off and let a report fall due. Fail if a sound plays or the report is missing.
- **Held by.** [notice-open.test.tsx](../../apps/web/src/notice-open.test.tsx), [push-sw.test.tsx](../../apps/web/src/push-sw.test.tsx).

## 9. Show who acts and where words go

Before the person types, the composer says who or what receives the message. Looking at another item does not change the recipient. Agents and people look different everywhere. `Proposed`

- **Why.** Atlassian asks products to make clear [who is working, who each agent acts for and who made each change](https://atlassian.design/rovo-ui/ai-interaction-guidelines). A message sent to the wrong place cannot be unread.
- **Check.** Hide everything but the composer. Fail if you cannot name the recipient. Open another goal beside the chat. Fail if the recipient changed without a press.
- **Held by.** [Composer rules](chat.md#composer), [goal-talk.test.tsx](../../apps/web/src/goal-talk.test.tsx).

## 10. Result first, log on request

A goal opens on what changed, what is still uncertain and what the person must decide, beside the result itself. Steps, tools and raw output open when asked. `Decided`

- **Why.** Anthropic's agent framework warns that too little detail hides whether an agent is [on track](https://www.anthropic.com/news/our-framework-for-developing-safe-and-trustworthy-agents) and too much buries it. LINA answers with order, not with more text.
- **Check.** Open a goal after a day away and look for ten seconds. Fail if you cannot say what changed and what is needed from you. Fail if a command, code or internal name shows before you ask.
- **Held by.** The ten second reading in [browser QA](../../apps/.agents/skills/verify-lina-app/SKILL.md#browser-qa-on-a-pull-request-labelled-ui).

## 11. One next step

A region has one filled button, and it is the likely next step. A recommendation comes first and gives its reason. Approvals, judgements, identity checks and uncertain sends recommend nothing and fill no button. `Decided` for recommendations, `Proposed` for the single filled button.

- **Why.** Atlassian allows [one primary button per area](https://atlassian.design/components/button/usage). A filled Approve answers the question for the person.
- **Check.** Blur the screen. Fail if two filled buttons compete in one region. Fail if an approval has a filled button.
- **Held by.** The [options rule](cards.md#questions-and-approvals). Its four exceptions are not all enforced.

## 12. Every state has its own face

Loading, empty, no match, failed, denied and offline look different and use different words. A failure says what happened in the person's words, once, and offers a way forward that works. No screen explains itself with helper text. `Decided`

- **Why.** Fluent asks an AI error to [name what failed, explain why and offer ways forward](https://fluent2.microsoft.design/responsible-AI). A failed read shown as an empty list tells the person that their work is gone.
- **Check.** Force each state. Fail if two look the same, if a raw error or code is the message, if the same failure appears twice, or if two offers contradict each other.
- **Held by.** [desk.test.tsx](../../apps/web/src/desk.test.tsx), [agent-activity.test.tsx](../../apps/web/src/agent-activity.test.tsx), [no-match.tsx](../../apps/web/src/ui/no-match.tsx).

## What we do not use as a law

- **"Seven plus or minus two."** It is about memory, not menus. Laws of UX itself warns against [using it to justify design limits](https://lawsofux.com/millers-law/).
- **Fewer choices are always better.** Remove a choice only when nobody needs it there.
- **Slower feels more trustworthy.** Never add a delay.

## Invariant

A change to a screen breaks none of the laws it touches, or its pull request names the law and the owner's reason.

### Forcing failure

The rules above were spread over the feature map, [cards.md](cards.md), [chat.md](chat.md) and the end of [web-app.md](web-app.md). A design review in December 2026 judged 28 screens that had passed every layout and token check. It found one goal with different progress on four screens and one approval with two sets of button labels. In the prototype, Back from a search result that opened in a conversation lost the search.

### Proof

The tests under each `Held by` run with `npm test` in `apps/`. What has no test is judged in [browser QA](../../apps/.agents/skills/verify-lina-app/SKILL.md) with the [screen design skill](../../apps/.agents/skills/design-lina-ui/SKILL.md). When a law gains a check that can fail, name it under `Held by`.
