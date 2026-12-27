# Sidebar

Whatever a person opens from an agent's chat (a card, a goal, a report, the agent's page, what the agent is doing, a file a run uploaded) opens in that agent's sidebar: beside the conversation on a wide window, on a full-screen phone page. The conversation stays where it is. Each agent keeps its own stack of what is open, the agent's page at the bottom. There is no tab bar inside the sidebar and no model switch in the conversation.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- The stack: its bottom is the agent's page (the agent's face, name, state and goals, then the rows `활동`, `반복 작업`, `실험 노트` and `에이전트 설정`). The chat head's panel button, and the head's mark and name, open it. An item opened from the chat (a card's title, a report card, the status line, a file strip, a search result for a goal) opens on top of the agent's page. Moving inside an open sidebar (a goal in the activity, a link in an item) stacks the next item on top. The browser's address holds only the top: `#/talk/<agent>/me`, `/activity`, `/items/<id>`, `/automations`, `/automations/<id>`, `/reports/<id>` or `/runs/<run>/<file>` after the agent.
- Back removes one step above the agent's page. On the agent's page itself the phone's `뒤로` and desktop's `닫기` return to the chat. Closing the sidebar clears its stack so the panel button opens the agent's page again. Escape closes it too, unless it is meant for a field, the profile menu, the search or a large image.
- History: opening the sidebar from the plain conversation adds one history entry; moving inside an open sidebar replaces it. So the browser's back, from any depth, returns to the plain conversation in one step.
- Each agent has its own stack. On a wide window the name in the goal group opens the chat with that agent's last sidebar item still open. On a phone the name opens a plain chat.
- The head says what the top is by one word: `목표` for a goal, `할 일` for a to-do, `작업` for a work card, the report's title for a report, `활동` for the activity, `반복 작업` for the routines and for one of them, the file's name for a file, and nothing for the agent's page. A report or a file does not say its title again below. No sentence is added. Screens inside draw no close or back of their own.
- The activity: the status line above the field (a button in a chat) opens it. It holds the step of the turn that goes, when one does, the agent's open goals, and dated records of the goals it finished and the questions it asked, newest first, for this week (from Monday) or for all time. Each goal and record opens its item on top. `더 보기` reads older records and keeps keyboard focus while it reads. After the last page, focus goes to the first record that is new since the press, or to the chosen period when there is none. Each row is one goal the agent keeps; a task of that goal and its worker runs are inside the goal's detail, never a row of their own (lina#68).
- The agent page starts with the agent's state (agent-panel.md). It lists running goals first, then other open goals and recent completions. A goal opens its item. The `반복 작업` row shows how many routines are on and when the next one runs, and opens their list. Each routine there shows its schedule, state, next run and last run, and a switch that pauses it. Open one to see its next run, pause or resume it, run it once, and check recent runs. Changes on another device refresh the list and history.
- A report opens in the same place, above the agent's page (reports.md).
- A monitor's card in the chat shows the monitor's name and the core's line with the observed value. It is one button and opens that monitor. Back shows the agent's recurring work, then the agent's page. A monitor that no longer exists reads `찾을 수 없음`.
- The chat never moves: opening, switching or closing the sidebar leaves the message at the chat's top edge at the same place under that edge, and the scroll as it was after the sidebar closes. A chat at its end stays at its end, its last message above the status line, with the sidebar open too and, on a phone, with the full-screen sidebar open. Tapping the status line never scrolls the chat.
- The sidebar shares the `data-frame` attribute with other details. It uses `panel` on a wide desktop and `page` below 900 px or when the person unfolds the goal list and the chat has no room left beside it.
- Wide form: the sidebar stands beside the conversation (`data-form` `aside`) while the window holds the chat's 360 px and the sidebar's 320 px; its left edge drags to resize it (reports.md). With less room the same stack covers the conversation as a page (`data-form` `page`).
- On a phone the full-screen page enters from the right and keeps the chat mounted and inert. The internal Back control returns to the previous sidebar item. Close returns to the chat.
- On a phone the system's back and the edge swipe close an open sidebar first.
- Resizing: crossing 900 px in either direction keeps the open item, the browser's visits, the block being read in a report, the selected words and the keyboard focus. A sidebar that comes to cover the chat takes the focus from it, on its head's first button.
- Focus: closing the sidebar returns the focus to what opened it, or to the chat head's panel button when the sidebar was opened by its address. A step inside the sidebar keeps the focus inside it. When the goal list and its strip replace each other, the focus moves to the same agent or to-do link in the other.
- Escape closes one layer at a time: the search, then the recent screens, then the sidebar. Escape in the recent screens returns focus to the button that opened them. Tab can reach the list through the rail. Leaving the list in either direction or leaving the rail without entering the list closes it and keeps focus on the next control.
- A rail or folded goal list icon with keyboard focus shows its name below open lists, menus and dialogs. Neither name nor pointer appears beside open search or level with the recent screens. Icons above and below the recent screens keep their names.

## Sub-features

- `side-stack` the agent's page at the bottom, items on top, back and close
- `side-history` one browser step back to the plain conversation from any depth
- `side-agents` each agent's own stack
- `side-activity` the activity: the turn's step, the agent's open goals and its dated records
- `side-monitor` a monitor's card opens the monitor above the agent's recurring work
- `side-still` the chat keeps its place while the sidebar opens, switches and closes
- `side-forms` checks desktop inspector, narrow desktop sheet and phone page
- `side-page` checks full viewport coverage and a one-step return to chat
- `side-focus` checks the focus, reading place, selection and visits across widths, layers and the list's strip
- `side-names` keeps names clear of search and recent screens

## How to get to it (user POV)

- In a chat, the panel button at the head's right, or the head's mark and name.
- A card's title in the chat, a report card, a monitor's card, a file strip.
- The status line above the field.
- A goal in the chat list's search.
- The `데스크` row and the footer links `설정` and `노드`.
- Address `/app/#/talk/<agent>/me`, `/app/#/talk/<agent>/activity`, `/app/#/talk/<agent>/items/<id>`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic&chats=demo&cards=demo&reports=demo`: two agents have a last message (`&chats=demo`), the first agent's chat holds the goal cards `G6` to `G9`, a report card and the card of the crossed monitor Paper stock.

- **Stack.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive sidebar`. On `#/talk/ag-1` the panel button opens the agent's page at `#/talk/ag-1/me` with one `side-close` (`뒤로` on a phone, `닫기` on desktop). Return to chat and open `G7`'s card title. Check `#/talk/ag-1/items/G7` shows `목표`, `side-back` and `side-close`. Back shows the agent's page. Return to chat on a phone. Open the card again, close it, and check the panel button opens the agent's page.
- **Agent page.** Check that G1 precedes G4. Open G4 and go back. Open `반복 작업`, then the morning routine, pause it, run it once, and check that the history gains one entry. Resume it and go back to its list. Open Inventory and check that its skipped run appears between the failure and the quiet result.
- **Monitor card.** In the chat press the button `Paper stock Restock the shelf: Paper is 8 units (below 10 units)`. Check the address `#/talk/ag-1/automations/<id>`, the head `반복 작업` and the detail of Paper stock, which reads `조건 도달` and offers no action. Back shows the list of recurring work and Back again the agent's page.
- **Agent settings.** Type `Draft`, open the agent's page and choose `에이전트 설정`. Check the read-only relationship line and that no tastes line is there, correct a refused empty name and save all five fields. Check `Elm` in settings and in the adjacent desktop chat header. On a phone settings covers the chat. Close settings and check the chat header shows `Elm` at both widths. Reopen settings and verify all five saved values. `대화로 바꾸기` closes the panel and focuses the existing `Draft`. A second agent has its own relationship line.
- **Activity.** The status line opens `활동` with the agent's goals; a goal row stacks `목표` on top and back returns to `활동`.
- **History.** From the agent's page, from `G7`'s item and from a goal in the activity, one browser back returns to `#/talk/ag-1` with no `side-panel`.
- **Agents.** Open an item in Pesk's sidebar, choose Quenna and return to Pesk using the group names. On a wide window Quenna opens without a sidebar and Pesk keeps the item open. On a phone each list row opens its chat plain.
- **Still.** In the first agent's chat scrolled up 700 px from its end, open the panel, switch to the activity and a goal, go back and close: the message at the top edge is the same at every step and less than a pixel from where it was (the offset is read unrounded), and after the close its offset and the scroll are exactly as they were. At its end the last message's bottom is above the status line, closed and open.
- **Forms.** At 1280 the sidebar has `data-form="aside"`. At 900 the goal list folds to its strip and the sidebar stays `aside`; unfold the list and it uses `page`. At 390 it uses `page`, covers the viewport and has no grabber. One browser Back returns to chat.
- **The list's order and dot.** On `#/talk` the wide goal groups and phone Home groups read Pesk, Quenna, Mirel, newest message first. A fresh phone shows unseen dots on Pesk and Quenna. A wide window already shows Pesk's chat, so only Quenna has a dot. Open Quenna and reload. Her dot stays clear.
- **Spec.** `npx playwright test -c web/playwright.config.ts web/tests/chat-sidebar.spec.ts` (after `npm run build`) drives all of it at 1280 light and dark and 390, with the search, the footer, the first screens and the words each surface shows.
- **Icon names.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive phone-nav` on the same healthy instance with `/app/?source=synthetic`. At 1280 Shift+Tab from open search to the last rail icon shows neither name nor pointer. With Home's recent screens open, Tab to that icon shows its name. Tab reaches the first recent screen. Continuing to the folded to-dos closes the list and shows the to-do link’s name.
- **Focus and resizing.** `npx playwright test -c web/playwright.config.ts web/tests/workspace-focus.spec.ts --project=wide` (after `npm run build`) opens a goal's report and resizes through 1024, 900, 899 and 390 and back. It also checks Tab order, Escape, 200% zoom, no agents and sixty agents, and an approval card with doubled text.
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
