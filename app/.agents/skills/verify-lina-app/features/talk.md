# 대화

A goal's detail has no talk box. Its head names the keeper and gives one way to the agent's chat, where the owner talks with that agent (talk-tab.md).

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- The goal list opens `#/threads/<agent>/<goal>` in the main pane. The conversation uses the goal's item history and keeps a separate draft per agent, goal and conversation. On phones `#/threads` is its own screen. Back returns to the list. A goal detail remains a separate record.

- A goal row is one line: the title and, at its right, the state. A title too long for the line is cut with an ellipsis, the row keeps its height, and the row's tooltip holds the whole title. The related-work button (`관련 작업 보기`) shows on the chosen goal, under the pointer or with the keyboard on its row, and a phone always shows it. It opens the related work in a sheet beside the list on a wide window and in the list on a phone, and marks the linked goals by their ink alone.
- Holding a goal row or pressing Space on its link shows the same sheet until release. The list stays in place and the sheet opened with the button comes back. Every row remains readable.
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

- **Open a conversation.** From `#/talk/ag-1`, open 목표 on a phone, filter to Pesk and hold Space on 릴리스 노트 정리. Release Space and check that the preview closes without navigating. Open that goal and type a draft. Check the item history and return to Pesk 일반 대화 with an empty field. The list stays beside the thread only on desktop.
- **Open it.** On `#/items/G2`, run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive talk`. The goal shows `<agent> 챙김` and `<agent>와 대화 ›`; no `talk`, no `item-talk-history`, no text field, no `대화` box.
- **Way.** Choose `<agent>와 대화 ›`: the agent's chat opens.

## Gotchas

- A goal's open decision has its own `답 달기` and `보내기`; that is not a talk field.

## Not goals

- No talking from a work card or a run.
- No approval prompts and no tool progress on a goal's detail.
