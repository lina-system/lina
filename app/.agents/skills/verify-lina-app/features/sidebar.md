# Sidebar

Whatever a person opens from an agent's chat (a card, a goal, a report, the agent's page, what the agent is doing, a file a run uploaded) opens in that agent's sidebar: beside the conversation on a wide window, in a sheet over its lower part on a phone. The conversation stays where it is. Each agent keeps its own stack of what is open, the agent's page at the bottom. There is no tab bar inside the sidebar and no model switch in the conversation.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- The stack: its bottom is the agent's page (the agent's face, name and goals, then the rows `반복 작업`, `실험 노트` and `에이전트 설정`). The chat head's panel button, and the head's mark and name, open it. An item opened from the chat (a card's title, a report card, the status line, a file strip, a search result for a goal) opens on top of the agent's page. Moving inside an open sidebar (a goal in the activity, a link in an item) stacks the next item on top. The browser's address holds only the top: `#/talk/<agent>/me`, `/activity`, `/items/<id>`, `/automations`, `/automations/<id>`, `/reports/<id>` or `/runs/<run>/<file>` after the agent.
- Back: the head's back control removes one step and shows only when the stack is deeper than the agent's page. `닫기` closes the sidebar and clears its stack: the panel button always opens it on the agent's page again, never on the item that was open. Escape closes it too, unless it is meant for a field, the profile menu, the search or a large image.
- History: opening the sidebar from the plain conversation adds one history entry; moving inside an open sidebar replaces it. So the browser's back, from any depth, returns to the plain conversation in one step.
- Each agent has its own stack. On a wide window the name in the goal group opens the chat with that agent's last sidebar item still open. On a phone the name opens a plain chat.
- Both menus put Desk after To-dos and Settings before Nodes in the footer. Only the phone menu lists conversations after Desk. The wide rail stays compact and its fold button alone shows or hides the goal list.
- The head says what the top is by one word: `목표` for a goal, `할 일` for a to-do, `작업` for a work card, the report's title for a report, `활동` for the activity, `반복 작업` for the routines and for one of them, the file's name for a file, and nothing for the agent's page. A report or a file does not say its title again below. No sentence is added. Screens inside draw no close or back of their own.
- The activity: the status line above the field (a button in a chat) opens it. It holds the step of the turn that goes, when one does, and the agent's open goals, each opening that goal on top. Each row is one goal the agent keeps; a task of that goal and its worker runs are inside the goal's detail, never a row of their own (lina#68).
- The agent page lists running goals first, then other open goals and recent completions. A goal opens its item. The `반복 작업` row shows how many routines are on and when the next one runs, and opens their list. Each routine there shows its schedule, state and last run. Open one to see its next run, pause or resume it, run it once, and check recent runs. Changes on another device refresh the list and history.
- A report opens in the same place, above the agent's page (reports.md).
- The chat never moves: opening, switching or closing the sidebar leaves the message at the chat's top edge at the same place under that edge, and the scroll as it was after the sidebar closes. A chat at its end stays at its end, its last message above the status line, with the sidebar open too and, on a phone, with the half sheet over it. Tapping the status line never scrolls the chat.
- The sidebar is the one detail frame of the chat (lina#68, item-detail.md): it carries `data-frame` `panel` beside the conversation and `sheet` as a sheet, the same attribute and the same treatment as the frame outside a chat, so no text in it is cut.
- Wide form: the sidebar stands beside the conversation (`data-form` `aside`) while the window holds the chat's 360 px and the sidebar's 320 px; its left edge drags to resize it (reports.md). A narrower window shows the same stack as the sheet (`data-form` `sheet`) over the conversation's lower part.
- Phone sheet: it opens at half the screen (`data-height` `half`, between 40 % and 70 % of the height), the chat's head and thread above it. Its grab bar drags up to the whole screen (`full`), down to half, and down again to close; a short drag snaps back. The head's `전체 높이로` button does the same step up, and reads `절반 높이로` at the whole screen. The chat's back control returns to the list.
- On a phone the system's back and the edge swipe close an open sidebar first.

## Sub-features

- `side-stack` the agent's page at the bottom, items on top, back and close
- `side-history` one browser step back to the plain conversation from any depth
- `side-agents` each agent's own stack
- `side-activity` the activity: the turn's step and the agent's open goals
- `side-still` the chat keeps its place while the sidebar opens, switches and closes
- `side-forms` beside the chat on a wide window, a sheet on a phone or a narrow window
- `side-sheet` half height, full height, drag to close

## How to get to it (user POV)

- In a chat, the panel button at the head's right, or the head's mark and name.
- A card's title in the chat, a report card, a file strip.
- The status line above the field.
- A goal in the chat list's search.
- The `데스크` row and the footer links `설정` and `노드`.
- Address `/app/#/talk/<agent>/me`, `/app/#/talk/<agent>/activity`, `/app/#/talk/<agent>/items/<id>`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic&chats=demo&cards=demo&reports=demo`: two agents have a last message (`&chats=demo`), the first agent's chat holds the goal cards `G6` to `G9` and a report card.

- **Stack.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive sidebar`. On `#/talk/ag-1` the panel button opens the agent's page (`side-agent`, no `side-back`, one `side-close`, the address `#/talk/ag-1/me`); closed, the title of `G7`'s card opens `#/talk/ag-1/items/G7` with the title `목표`, `side-back` and `side-close`; back shows the agent's page; the card again, `side-close`, and the panel button open the agent's page, not the item.
- **Agent page.** Check that G1 precedes G4. Open G4 and go back. Open `반복 작업`, then the morning routine, pause it, run it once, and check that the history gains one entry. Resume it and go back to its list. Open Inventory and check that its skipped run appears between the failure and the quiet result.
- **Agent settings.** Open the agent's page and choose `에이전트 설정`. Check the read-only tastes and relationship, correct a refused empty name, save all six fields and reopen. `대화로 바꾸기` closes the panel and focuses the existing draft. A second agent has the relationship line alone.
- **Activity.** The status line opens `활동` with the agent's goals; a goal row stacks `목표` on top and back returns to `활동`.
- **History.** From the agent's page, from `G7`'s item and from a goal in the activity, one browser back returns to `#/talk/ag-1` with no `side-panel`.
- **Agents.** Open an item in Pesk's sidebar, choose Quenna and return to Pesk using the group names. On a wide window Quenna opens without a sidebar and Pesk keeps the item open. On a phone each list row opens its chat plain.
- **Still.** In the first agent's chat scrolled up 700 px from its end, open the panel, switch to the activity and a goal, go back and close: the message at the top edge is the same at every step and less than a pixel from where it was (the offset is read unrounded), and after the close its offset and the scroll are exactly as they were. At its end the last message's bottom is above the status line, closed and open.
- **Forms.** At 1280 the sidebar is `data-form` `aside`; at 900 wide it is `sheet`. At 390 it is a sheet, `data-height` `half`, its height between 40 % and 70 % of the screen; dragging the grab bar up reads `full`, down `half`, down again closes it.
- **The list's order and dot.** On `#/talk` the wide goal groups and phone menu rows read Pesk, Quenna, Mirel, newest message first. A fresh phone shows unseen dots on Pesk and Quenna. A wide window already shows Pesk's chat, so only Quenna has a dot. Open Quenna and reload. Her dot stays clear.
- **Footer.** Check that only the phone menu has agents after `nav-desk` and both menus put `nav-settings` before `nav-nodes`. Opening `nav-nodes` shows `#/nodes` and marks it current on a wide window.
- **Spec.** `npx playwright test tests/chat-sidebar.spec.ts` (after `npm run build`) drives all of it at 1280 light and dark and 390, with the search, the footer, the first screens and the words each surface shows.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/sidebar/sidebar-1280.{png,aria.yml,json}` and `sidebar-390.{png,aria.yml,json}`.

## Gotchas

- The keys Escape and Control+K are heard once the surface has been drawn and its listener attached; a press in the same frame as the opening is lost. Press until the surface goes.
- A real browser click on the status line focuses it; a focus is what once scrolled the chat on a phone. Drive it with a pointer click, not a script call.
- `&chats=demo` seeds the last-message times at the start of the day, so a chat shown here keeps its dot cleared across a reload within the day.
- The sidebar's width is kept in the browser's storage (`lina.report.width`); a fresh context starts at 380 px.

## Not goals

- No tab bar inside the sidebar.
- No model switch in the conversation.
- Evaluating monitor conditions is outside this check.
