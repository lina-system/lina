# 할 일 detail

An opened item (a goal, a task or a to-do) shows its detail in the one detail frame: why it is, then what happened in time order.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- In the full app the parent in an item's title opens the goal identified by `parent`.
- A to-do opens in the one detail frame (lina-app#142), wherever it is chosen (the home, a goal, 마감일, 수신함): the right-hand pane beside the list at desktop width, a sheet rising from the bottom over the list at phone width, opened where the owner is looking. The tab, the header and the list stay as they were (a to-do chosen on the home never turns the list into 수신함). Back closes the frame; the list is at the scroll it had and the chosen row stays highlighted. At desktop width the pane's head has `닫기`; it and Esc close the pane and focus goes back to the row (lina-app#161, card-detail.md).
- An item's head title is `<goal> › <item>` when it has a goal; a goal's head reads its own name. While its `결정 필요` row is listed the line under the title is the row's sentence (lina-app#157).
- The head shows `state · time`. A to-do or goal with a due date shows `마감일 · <n월 n일>` under it, red once it has passed and orange on the day (lina-app#161).
- Right under the head, in this order (lina-app#96):
  - `왜`: a goal's direction, a to-do's reason, a task's done condition. No box when it is empty.
  - `이어서` box, the earlier item's title as a link: only on a task that waits for a closed task of its goal, the latest of them by its place in the plan.
  - `할 일` box, the to-do's title as a link, then `<agent> · <prepared line>` under it: only on a done item that raised an open to-do of the person; one line at most.
  - `기록`, oldest first, one line each, `<time> · <what> · <worker> · <machine>`: each run of a task (its state word, cause, result names and pull request), each linked to-do's question while open (its title) or once answered (title and answer), and the close (`완료`, or `완료 안 됨` for a dropped item). No line reads `등록`. The box is absent when nothing happened. A goal's page has no lines for its tasks' runs.
- Time, worker and machine of a run show in `기록` only. The record holds no model, and one time per run, not its start and end.
- A closed item has no control that reopens it.
- Under the story, a to-do with an open decision shows the agent's name and the place to answer: its choices (the recommended one tagged `추천`), or a `답 달기` field and `보내기`. An answered one shows one box headed `질문 · 답` with the answer, then agent, `답함` and age. The question is not said again: the head and `왜` hold it.
- A goal's page then has `내 말` (closed) and `작업` (goals.md). The page ends with `대화` (talk.md), except in 대화 on a wide window, where the agent's own window stands beside it (lina-app#153).
- Times read `방금` under a minute, `n분 전` under an hour, `n시간 전` from 60 minutes and `n일 전` from a day; a `기록` time reads `14:05`, `어제 14:05` or a date with its time.

## Sub-features

- `item-head` shows the title, state and time
- `item-why` says why the item is
- `item-follows` links the earlier item
- `item-check` links the to-do to check
- `item-history` lists what happened, oldest first
- `item-answer` answers an open to-do

## How to get to it (user POV)

- Tap the title of an item's card in 대화.
- Address `/app/#/items/<id>`.

## Driving it with verify.mjs

Preconditions:

- A running instance of this run (`state.json`) and the page `/app/?source=synthetic`.
- The driver opens each item by its address, at 1280 and 390 wide.

- **Running task.** `#/items/k-101`: `왜` reads `병합된 변경이 빠짐없이 목록에 있음`; `기록` reads three timed runs, each ending with its worker and machine, and no `등록`. The first run reads `검증 통과`, the second `검증 실패` and its cause, the last `진행 중`.
- **Status reading.** `#/items/k-107` (its only run queued) reads `대기열`; its goal `#/items/G10` reads `대기`; `#/items/k-108` (its run checking) reads `검증 중`; `#/items/G3` (waiting on the person's to-do) reads `결정 필요`. None reads `진행 중`.
- **Goal conversation.** `#/items/G1`: the goal's own line under its state, then its conversation's messages; after a reload the same messages.
- **Unchecked run.** `#/items/k-104`: the one run reads `검증 중` and never `완료`. The same run on `#/cards/k-104` reads `검증 중` in `기록` and never `완료`.
- **Stopped task.** `#/items/k-103`: head `중단됨 · 52분 전`; the last `기록` line holds `중단됨 · 응답 없음`.
- **Closed task.** `#/items/k-105`: the `할 일` box reads `복구 연습에 쓸 두 시간 확인 필요` (a link), then `<agent> · 이번 주 후보 시간 두 개를 골라 둠`; its link opens `#/items/G3-ask`; the last `기록` line is `<time> · 완료 · 지난 한 달 백업이 모두 끝까지 돌았음`; no control reopens it.
- **Follow-up.** `#/items/k-106`: the `이어서` box reads `백업: 지난 기록 살펴보기`; the link opens `#/items/k-105`; no `기록` box is drawn.
- **Answer.** `#/items/T2`: `왜` reads `금요일 오후가 사용량이 가장 적어요.`; choose `금요일 오후`. A box `질문 · 답` holds the answer, and after the next refresh `기록` holds the question with the answer.

## Gotchas

- A drive writes to the synthetic copy only; reloading the page starts the scene again.

## Not goals

- No reopening a closed item.
- Talking with the agent is its own box, `대화` (talk.md).
