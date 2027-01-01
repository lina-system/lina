# 할 일 detail

A goal opens with its current work, decisions and plan. The same detail frame shows the item's background and history.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- In the full app the parent in an item's title opens the goal identified by `parent`.
- A to-do opens in the one detail frame (lina-app#142), wherever it is chosen (the 할 일 view, a goal): the right-hand pane beside the list at desktop width, a full-screen page with Back and a title on a phone. Back closes the frame; the list is at the scroll it had and the chosen row stays highlighted. At desktop width the pane's head has `닫기`; it and Esc close the pane and focus goes back to the row (lina-app#161). Opened from an agent's chat (its card, the activity, the search), the detail is that agent's sidebar instead, with the head's back and `닫기` (sidebar.md). Every kind of detail (goal, task, work card, run result, report, device, to-do) opens in that one place, whichever item is tapped: the frame and the chat's sidebar both carry `data-frame`, `panel` at the right edge at desktop width and `page` at phone width (lina#68).
- A goal's detail has `목표 열기`, which opens the goal's page (lina#3214). It is absent when that page is already under the detail.
- An item's head title is `<goal> › <item>` when it has a goal; a goal's head reads its own name.
- A goal's head title is changed in place (lina-app#412): tap it, Enter saves, Esc leaves it. A refusal shows the core's text under the head.
- The head shows `state · time`. A to-do or goal with a due date shows `마감일 · <n월 n일>` under it, red once it has passed and orange on the day (lina-app#161).
- Under its head a goal's detail has five tabs, one shown at a time: `진행` (the plan, the due date, the keeper, `왜`, `기대 결과`, `실제 결과`, `기록`), `근거` (`자동 검증` and `에이전트 판단`, else the finished tasks that left files), `워커` (each task's latest run: the agent's face, the task, the agent's name and the time, the run's state word), `질문·승인` (the open cards, then `결정`) and `결과물` (reports, files and views). It opens on `진행`; the arrow keys move along the tabs; a file or a task opened from a tab comes back to that tab. A tab with nothing in it reads `없음`.
- The boxes of an item, in this order (lina-app#96), a goal's in the tabs named above:
  - `왜`: a goal's purpose and a task's purpose as the person wrote them, a to-do's reason. Never a goal's direction or a task's done condition. No box when it is empty (a goal or a task opened before purpose has none).
  - `기대 결과`, right under `왜`: a goal's expected line. No box when the goal has none.
  - A done goal's report (lina#125): `실제 결과`, the line the goal ended with, only beside an expected line, because the head reads that line too; `자동 검증`, the tasks the core proved; `에이전트 판단`, the tasks the goal's agent accepted. Each task is a link, its title over its done condition. A part with nothing in it draws no box, and an open goal has none of them. Its decisions are the `결정` box below. In the chat the goal keeps its card's one status line.
  - `이어서` box, the earlier item's title as a link: only on a task that waits for a closed task of its goal, the latest of them by its place in the plan.
  - `할 일` box, the to-do's title as a link, then `<agent> · <prepared line>` under it: only on a done item that raised an open to-do of the person; one line at most.
  - `기록`, oldest first, one line each, `<time> · <what>` with one sentence after the time: a run's line, an answer and the close's line keep their first line only (lina#68): each run of a task (its state word, and its line when it has one; no tool, machine or cause), each linked to-do's question while open (its title) or once answered (title and answer), and the close (`완료`, or `완료 안 됨` for a dropped item). No line reads `등록`. The box is absent when nothing happened. A goal's page has no lines for its tasks' runs.
- A code task's latest run draws a `브랜치` box among its run's actions, after the boxes on why and before the worker's activity (lina#600); a task with no repository draws none, and no empty box. It reads the branch's name, then on a line each its repository when the core shows one, `마지막 커밋 <7 hex>` (or `올린 커밋 없음`) and who holds it, and one command to copy, which opens that commit in a new folder beside the person's clone and never pushes. `내가 넘겨받기` stops the task's run and gives the person a branch of their own (`<name>-<n>`), `내가 맡는 중 · 실행 없음` and a start command in place of the open command. No word of a command splits across lines; only a word wider than the line, such as a 64 digit id at phone width, breaks. While the person holds it, `돌려주기` is enabled only for a commit id (40 or 64 lowercase hex) in the field `올린 커밋 ID`, which wraps so a pasted id is in view whole, and no note is drawn beside the button; handed back, the box reads `실행이 origin에서 그 커밋을 찾는 중 · 찾을 때까지 내 브랜치` with no button until a run found that commit, and then the runs hold the branch again.
- A task whose latest run is running and offered by a node draws a `미리보기` box among its run's actions, after `브랜치` (lina#601). It holds one button, `미리보기 열기`, which opens the run's address `/preview/<run>/` in a new tab that cannot reach back to the app. A queued, checking or stopped run, or one no node offers, draws none, and no empty box. When the run ends, the box goes without a reload.
- A task's latest run draws its activity last (lina#164): its state word and the core's one line, `중단` while it runs, the step it is on in the chat's step words (`명령 실행 중`, never `bash`), then what it changed, its commands, sources, agents and tokens. The steps stay folded under `단계 기록`. `응답 없음` shows as soon as the core marks the run stalled, and silence alone never shows it.
- Opening or restoring a goal keeps unshown questions out of history, the to-do list, counts and notifications. An already shown question stays in history even if work went ahead on its recommendation. Select `결정 보기` or `질문 보기` to read the current answer and correct it on the original card. Related corrections and reversals appear with the decision. Other decisions stay visible.
- Work labels are the same for every agent: every label, state word and hint is written in one neutral work style with noun endings (`새 버전 있음`, `이 기기에서는 보기만 가능`), and none is phrased as an agent speaking. A worker is `워커` in Korean text (`워커에게 전달`, `워커가 인용`). Only the owner's own words and the first line of a message an agent really sent show as written (lina#68). The person's answer keeps its punctuation. Chat previews keep the first line of the message.
- A to-do another agent prepares (lina#60) draws a `준비` box after the head: `<agent> 맡음` when that agent is not the keeper, the record's one line, `남은 일 · <needs>`, the file's name as a link (a Desk file opens `#/desk/<repo>/<path>`, a run's file `#/runs/<run>/<name>`; the work-only build has no Desk, so there a Desk file is its name alone), and the record's time, after the writer's name once that is no longer the assigned agent. In the 할 일 view the row carries the assigned agent's face before the keeper's, and the open row shows the same lines without the time. A to-do with neither field draws nothing more.
- A run's time shows in `기록` only. The record holds no model, and one time per run, not its start and end.
- A closed item has no control that reopens it.
- A to-do's detail has no answer buttons and no `대화` box (lina-app#386). Only an open question with no options has an answer field, `답 달기` (lina#2926). Its head reads the agent that keeps it, `<agent> 챙김`, and one button `<agent>와 대화 ›` (`과` after a final consonant), which opens that agent's chat at the to-do's card (`#/talk/<agent>?card=<id>`; in the 할 일 view its panel, `#/todos?chat=<agent>&card=<id>`). Beside that agent's chat at desktop width the button is not drawn. The chat's `메시지` is the one text box for talking.
- A goal that the open judgements keep from starting reads `결정 대기` in the goal list, on its page and in its detail. Its page adds the row `답을 기다리는 판단 N개`, which opens `#/todos`, where each of them reads `판단` (lina#2926). Any other goal not started reads `예정`.
- A to-do with choices is answered on its card's tiles (item-card.md); one with a question and no choices by the next message in the keeper's chat. A to-do with no choices that waits on a decision, the person's own included, draws no state line, never `결정 필요`. Once answered, `기록` holds the question with the answer.
- The work-only build has no chat: there a to-do's detail keeps its answer place (choices or `답 달기` and `보내기`) and its `질문 · 답` box.
- A goal's open decisions stand as cards under `질문·승인` (goals.md). `진행` starts with the plan, then the due date, the keeper `<agent> 챙김` and one way to the agent's chat `<agent>와 대화 ›` (`item-chat`), no talk box, field or history of its own; the way is not drawn in an agent's sidebar, where the agent's own window stays beside it or under it (lina-app#430, #514, talk.md).
- A goal's `결정` box lists its decisions in order: the person's as written, an agent's after that agent's mark, a default's after `기본값 · ` (lina-app#505). A refused rename of a goal reads one line by the core's code (`목표 이름이 비어 있음`, `찾을 수 없는 목표`, else `이름을 바꾸지 못함 · 다시 시도`), never the core's message; an empty title sends nothing.
- `계획` lists registered tasks in order, indented under their prerequisites. Folding the list keeps current work visible. A task marked done reads `완료`. A cancelled run or a task dropped after it ran reads `중단됨`. A task dropped before it ran is omitted. An empty plan reads `계획 없음`.
- Open a task, its files under `근거` or a linked report by title in the same panel. The conversation stays selected.
- Times read `방금` under a minute, `n분 전` under an hour, `n시간 전` from 60 minutes and `n일 전` from a day; a `기록` time reads `14:05`, `어제 14:05` or a date with its time.

## Sub-features

- `item-head` shows the title, state and time
- `item-results` lists the files produced by a task's runs, by a goal's tasks, or by the task linked to a to-do. A task's detail shows it above `실행` and the run's activity. Each link identifies the run and full file path. An image row shows a thumbnail once it scrolls into view, and a file the run no longer has reads `찾을 수 없음` with no link. When several runs have files, their headings show the task title and verification state. Add the run number only when the same title, state and file path appear more than once.
- `item-results` also shows each run's `pull_request`. A web address without credentials shows its site name as a link that opens in a new tab. The core's own `/forge/pulls/<id>` path shows a `PR` row with the run's branch, never the path and never a link, as the run's activity does. Any other address and an absent one leave no row.
- `goal-tabs` the five tabs of a goal's detail
- `item-why` says why the item is
- `item-expected` shows a goal's expected line under it
- `item-finish` shows a done goal's result beside that line and its tasks by who checked them
- `item-follows` links the earlier item
- `item-check` links the to-do to check
- `item-history` lists what happened, oldest first
- `run-line` checks that fixed activity summaries read in Korean in both the latest run and its history. Worker notes keep their own words.
- `item-prepared` shows what a to-do's assigned agent prepared and where its file opens
- `item-keeper` names the to-do's keeper and opens that agent's chat at the card
- `item-branch` opens a code task's branch on the person's Mac, takes it over and hands it back
- `run-preview` opens a running run's web result in a new tab

## How to get to it (user POV)

- Tap the title of an item's card in 대화.
- In the 할 일 view, `/app/#/todos?detail=<id>`.
- Address `/app/#/items/<id>`.

## Driving it with verify.mjs

- **Run line.** Open `#/items/k-104`. Both `실행` and `기록` show `검증 안 됨 · 테스트 4개 통과, 2개 실패`. See `item-detail/run-line-<width>.png`.

Preconditions:

- A running instance of this run (`state.json`) and the page `/app/?source=synthetic`.
- The driver opens each item by its address, at 1280 and 390 wide.

- **Files and pull requests.** Drive `item-card` on the cards scene to open a goal's results. Check the image, document, pull request, and missing file steps in [item-card](item-card.md).
- **Detail frame.** Open a goal, task, card, run result, report, device and to-do. Check that one frame contains each detail, aligned to the right at 1280 px and across the viewport below the navbar at 390 px. Check the list's goal and to-do links too. A history row must fit one line at both widths. A card tapped in a chat (`&cards=demo#/talk/ag-1`, the title of `G7`'s card) opens in the sidebar with the same `data-frame`.
- **Closed goal's record.** `&cards=demo#/goals/G9`: `기록` reads three lines, oldest first, each `<time> · <one sentence>`: `이사 날짜 결정 필요 · 다음 달 첫 주`, `병합 승인 · 검사 통과 후 병합`, `완료 · 새 집 체크리스트를 공유 폴더에 올림`.
- **Spec.** `npx playwright test -c web/playwright.config.ts web/tests/screen-rules.spec.ts` (after `npm run build`) opens every kind of detail at 1280 and 390 and checks the one frame, the closed goal's record, a real message's first line and the in-progress line.
- **Goal tabs.** `&cards=demo#/items/G9`: the tabs read `진행`, `근거`, `워커`, `질문·승인`, `결과물`, open on `진행`. Focus it and press the right arrow twice: `워커` is open and has the focus, with one row per task, each with `Pesk`, a time and `검증 통과`. `#/items/G1`: `결과물` reads `없음`.
- **Finish report.** `&cards=demo#/talk/ag-1`: focus the title of `G9`'s card and press Enter. `진행` reads, under `왜`, `기대 결과` `이사 전날까지 할 일 14개가 날짜순으로 한 장에 있음`, `실제 결과` with the card's status line, and `기록`; `근거` reads `자동 검증` with `업체 연락처 모으기` and `공유 폴더 열어 보기`, and `에이전트 판단` with `체크리스트 쓰기` and its files; `질문·승인` reads `결정`. Enter on a task under `근거` opens it in the same panel, Back returns to the same report on the same tab, and Escape returns to the chat at the card. `#/items/G1`, a running goal, reads `기대 결과` under `왜` and no report. Evidence: `item-detail/goal-finish-<width>.png`.
- **Running task.** `#/items/k-101`: `왜` reads its purpose `릴리스 노트에 바뀐 점을 빠짐없이 실으려고`, not its done condition; `기록` reads three timed runs, each its state word and its line with no worker or machine, and no `등록`. The first run reads `검증 통과`, the second `검증 실패` and its line, the last `진행 중`. The running task has one stop button in `실행`. Click it. The state changes to `중단됨` and the button disappears.
- **Enlarged history.** Enlarge `기록` to 48 px. Each entry stays on a single line. Scroll the second entry horizontally to reach the end of `변경마다 한 줄 요약이 빠짐`.
- **Status reading.** `#/items/k-107` (its only run queued) reads `대기열`; its goal `#/items/G10` reads `대기열`; `#/items/k-108` (its run checking) reads `검증 중`; `#/items/G3` (waiting on the person's to-do) reads `결정 필요`. None reads `진행 중`.
- **Goal steps.** `#/items/G2` shows `진행 중`, `중단됨` and `대기` in plan order. Fold `계획` to see the running task, expand it and open the stopped task.
- **Goal line.** `#/items/G1`: the goal's own line under its state, its keeper and `<agent>와 대화 ›`, and no talk box, message or field; after a reload the same.
- **Unchecked run.** `#/items/k-104`: the one run, delivered with nothing checked, reads `검증 안 됨`, never `검증 중` (a run being checked, as `k-108`) and never `완료`.
- **Stopped task.** `#/items/k-103`: head `중단됨 · 52분 전`; the last `기록` line reads its time and `중단됨` alone.
- **Closed task.** `#/items/k-105`: the `할 일` box reads `복구 연습에 쓸 두 시간 확인 필요` (a link), then `<agent> · 이번 주 후보 시간 두 개를 골라 둠`; its link opens `#/items/G3-ask`; the last `기록` line is `<time> · 완료 · 지난 한 달 백업이 모두 끝까지 돌았음`; no control reopens it.
- **Follow-up.** `#/items/k-106`: the `이어서` box reads `백업: 지난 기록 살펴보기`; the link opens `#/items/k-105`; no `기록` box is drawn.
- **Branch.** `#/items/k-102`: `브랜치` reads `lina/k-102`, `마지막 커밋 <7 hex>` and an open command with no `push` and no address. `내가 넘겨받기`: the run reads cancelled in the scene, the box `lina/k-102-2`, `내가 맡는 중 · 실행 없음` and a start command. No word of either command splits across lines. `돌려주기` stays disabled for an empty field, `main`, a short id, a 41 digit id, 40 letters that are not hex and an id in capitals; a pasted 64 and 40 digit id are in view whole in `올린 커밋 ID`; with the 40-hex id it reads `실행이 origin에서 그 커밋을 찾는 중 · 찾을 때까지 내 브랜치` with no button and the branch still the person's, then the box returns to the runs with the new run on `lina/k-102-2` at that commit. `#/items/k-103` draws no `브랜치` box and no empty box.
- **Preview.** `#/items/k-102`: `기록`, `브랜치`, then `미리보기` with one button `미리보기 열기`, inside the card at 1280 and 390; the button opens a tab at `/preview/<k-102's run>/` whose `window.opener` is `null`. `#/items/k-101` draws `미리보기` and no `브랜치`. `#/items/k-107` (queued) and `#/items/k-103` (stopped) draw no `미리보기` and no empty box. Evidence: `item-detail/run-preview-<width>.png`.
- **Prepared.** `&todos=prepared#/todos`: the row `T16` carries `<agent> 맡음` as its second face, and opening it shows `남은 일 · 계약금 결제` and `quote.pdf` linked to `#/desk/inbox/quote.pdf`; `T3` draws neither. `#/items/T17`: `contract.pdf` opens `#/runs/<run>/contract.pdf`. `#/items/T3` has no `준비` box.
- **Keeper.** `#/items/T2` (choices), `#/items/T12` (a question with none), `#/items/T3` (the person's own): each reads `<agent> 챙김` and `<agent>와 대화 ›`, holds no `대화` box and no answer buttons. Only `T12` holds a text field, `답 달기`; `T3` shows its due day and no `결정 필요`; `T2`'s `왜` reads `금요일 오후가 사용량이 가장 적어요.`.
- **To the chat.** `<agent>와 대화 ›` on `#/items/T2` opens `#/talk/ag-1?card=T2`, whose one text box is `메시지`; on `#/todos?detail=T3` it opens `#/todos?chat=ag-1&card=T3`.
- **Answer from the chat.** `&cards=demo#/talk/ag-1`: tap the title `가족 앨범을 누구까지 볼 수 있게 할까요?`. The detail has no link to the chat and no answer field. At 1280 the chat stays beside it. At 390 the detail hides the chat until `닫기`. In the chat the only text box is `메시지`. Tap `친구까지` and reopen the card to see the question with `친구까지` in `기록`.

- **Choose a result.** Open `G3` (its `결과물` tab) and `G3-ask` in the main view and conversation panel at both widths. Choose the second file of the verified run and the same path on two rejected runs with the same timestamp. Only the rejected runs need numbers. Check that the list shows no times or internal IDs and that the task history retains its times. Each selection reads only the chosen file once and displays its own text.

## Gotchas

- A drive writes to the synthetic copy only; reloading the page starts the scene again.
- The synthetic scene finds a handed-back commit by itself after a moment; a live core waits for a node's run, so the `찾는 중` line can stay for minutes there.

## Not goals

- No reopening a closed item.
- No push from the app or its commands: the person pushes their branch themselves.
- No talking on a to-do's detail: that is the keeper's chat (talk-tab.md). A goal's detail has the same one way (talk.md).
