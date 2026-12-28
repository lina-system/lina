# 대화

A goal's detail has no talk box. Its head names the keeper and gives one way to the agent's chat, where the owner talks with that agent (talk-tab.md).

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- Home groups goals by agent. The group name opens the agent's ordinary chat and a goal opens `#/threads/<agent>/<goal>`. The conversation uses the goal's item history and keeps a separate draft per agent, goal and conversation. On phones Back from a conversation opened from Home returns to the list. A goal detail remains a separate record.
- Both widths place the face filters just above the fixed `내 할 일` row. `전체 에이전트` starts selected. Choose a face to see one group, then choose it again or press the people icon to see everyone. Every group keeps its name link, status, latest message when available, fold button and goal count, including a count of zero.
- The thread's header holds the goal's title over its state and its start (`2일 전 시작`), with its agent's face before them; a phone shows the state and the start alone. On desktop a pencil (`목표 이름 바꾸기`) and a menu (`목표 메뉴`) follow. The menu leads to the goal's detail (`진행 상황과 결과물`) and the ordinary chat (`<agent> 일반 대화`); following a link, tabbing out and Escape close it. A phone keeps both as icons in the header. The pencil or a press on the title (`<title> 이름 바꾸기`) turns the header into the name field `목표 이름` with a check (`저장`) and a cross (`취소`): Enter or `저장` saves, Escape or `취소` cancels, and leaving the field saves a changed name. Closed from the keyboard, the field gives the focus to the pencil, on a phone to the title.
- A stopped goal stays readable. Its progress row says `중단됨` with any recorded count and omits the previous next step.
- A goal opens on its page (lina#3214): its rows, its steps, its latest output, its finish conditions with `자동 검증 n/m` and its sources. A part with nothing in it is absent. The newest report and files stand first with their review state, the last draft that passed stays beside a newer one, and the rest fold under `이전 결과물 n개`.
- The goal's conversation is folded into one line above the field (`대화`, with its newest line). Pressing it opens `#/threads/<agent>/<goal>/talk`: beside the page on a wide window, in its place on a phone or a narrow pane. `대화 접기`, or Back on a phone, folds it again. Sending from the page opens it.
- The page starts with one card of rows ruled apart (lina#1668), each with a mark, a title, a small line and a chevron. The first opens the goal's detail: its ring and `진행 n/m`, counting only the tasks the core verified, with the first unfinished step and how that step stands under it. A goal with no plan shows its state and its agent's line there, with no count. The to-dos that wait on the owner follow: an approval in the core's words with `승인 필요`, a question with `답을 기다리는 질문`.
- The follow-ups on the goal, its steps and its to-dos come next: one still waiting gives its reason and `다음 실행` with the time while the goal is open, and one that ended out of reach gives `달성 불가`, the evidence and the alternatives, also once the goal has ended. When that list could not be read the row `후속 확인` reads `읽기 실패` with `다시 시도`; while it is being read no row stands for it. Another goal's follow-up is never shown.
- The linked goals close the card (`상위 목표`, `이전 목표`, `하위 목표`, `후속 목표`) and each opens its page; Back returns to the same page and reading position. The core names a goal's children only once that goal is done, so an open goal shows neither its parent nor its children. A goal the core does not give leaves no row, count or gap. The rows follow the event stream without a reload. The composer's top row reads `보낼 곳` and the goal's title, and its empty field `<title>에 메시지`.

- A goal row is one line: the title and, at its right, the state. A title too long for the line wraps whole, and its row grows with it. The related-work button (`관련 작업 보기`) appears on hover on desktop, after a long press on a phone or when focused with the keyboard. On a wide window it opens the related work in a popover beside the row and marks the linked goals by their ink alone. The popover stays inside the window and shows the way to the goal's progress and results, its open questions (`답 대기`) and each plan step with its state. On a phone it opens `연결 보기`, a page with its own address: Back returns to the list with the same filter and reading position, a reload keeps the page, and its rows open the goal or file they name. Crossing 900 px keeps the goal and an unsent draft.
- On a wide window, a right-click on a goal row, a finger held on it, or Shift+F10 or the Menu key on its link opens a menu (`goal-menu`) with `관련 작업 보기`, `대화에 인용` and `이름 바꾸기`. The arrow keys move through it, and Escape closes it and returns the focus to the row. `대화에 인용` opens the agent's chat with the goal as the next message's destination. `이름 바꾸기` turns the row into the name field `목표 이름`: Enter saves, Escape cancels, and leaving the field saves a changed name.
- Holding Space on a goal's link, or holding a goal row on a phone, shows the related work until release. The list stays in place and the related work opened with the button comes back. Every row remains readable.
- A goal's detail (`#/goals/<id>`, or `#/items/<id>` of a goal) shows `<agent> 챙김` and `<agent>와 대화 ›` (`item-chat`). It has no `대화` box, no `메시지` field and no row per message of the goal's session (lina-app#430).
- The way opens the agent's chat at the goal's card. It is not drawn when the detail is in that agent's sidebar, where the chat stays beside it or under it (lina-app#514).
- The 할 일 panel head of a goal has no `대화` button (`panel-chat`); it keeps the agent's name and `panel-wide`.
- A goal's decision box and answer choices stay; the owner answers them from 수신함 (inbox.md). The recommended choice is first and filled, with no word on it.
- Sending, steering, stopping, refusals and the typing dots are the agent's chat (talk-tab.md).

## Sub-features

- `goal-thread` the list, goal history and return to ordinary chat
- `talk-way` the keeper and the one way from a goal's detail to the agent's chat

## How to get to it (user POV)

- Open a goal at `/app/#/goals/<id>` or `/app/#/items/<id>` and choose `<agent>와 대화 ›`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`.

- **Open a conversation.** From `#/talk/ag-1`, press `뒤로` on a phone to reach Home. On desktop the Home list is beside the chat. Check Pesk's preview and `진행 중`, choose `Pesk 목표만 보기`, restore three groups with `전체 에이전트`, then filter to Pesk again. Hold Space on 릴리스 노트 정리. Release Space and check that the preview closes without navigating. Open that goal and read its title, state, steps and latest output. Open `대화`, read it and fold it again. Press the title, read `목표 이름` with `저장` and `취소`, and cancel with Escape. Follow `진행 상황과 결과물` (in `목표 메뉴` on desktop) to the goal's detail and come back. Type a draft. Check the item history and return to Pesk 일반 대화 with an empty field. The list stays beside the thread only on desktop.
- **Goal rows (spec).** `npx playwright test -c web/playwright.config.ts web/tests/goal-threads.spec.ts` (after `npm run build`) checks the page, the folded conversation, the ring, the count, the next step, linked goals, a goal the core does not give, follow-ups and updates from the event stream. Open progress, go back, scroll farther and immediately open a linked goal. Back restores the position you just left each time.
- **Related work.** Reach Home the same way. The related-work button for `결제 화면 개편` starts hidden. Hover over the row on desktop. On a phone hold the row until the preview appears, then release and check the preview disappears. The button is now visible. On desktop open it, check its name changes to `결제 화면 개편 · 관련 작업 닫기`, then press Escape to close it. Right-click the row there and check the menu opens, then press Escape and check the focus is back on the row. On a phone open it, check the address is `#/talk?goal=G2&page=related`, reload, then press `뒤로` to return to the list.
- **Open it.** On `#/items/G2`, run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive talk`. The goal shows `<agent> 챙김` and `<agent>와 대화 ›`; no `talk`, no `item-talk-history`, no text field, no `대화` box.
- **Way.** Choose `<agent>와 대화 ›`: the agent's chat opens.

## Gotchas

- A goal's open decision has its own `답 달기` and `보내기`; that is not a talk field.

## Not goals

- No talking from a work card or a run.
- No approval prompts and no tool progress on a goal's detail.
