# Owner actions

The owner writes a to-do for themself in the 할 일 view, through the core's client API (`POST /api/lina/goals/items`). The write shows its effect at once and falls back to the record's state when the core refuses. Ticking a to-do and answering a card's question are the item card's (item-card.md).

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- The 할 일 view (`#/todos`) opens with one form at its head: the field `할 일`, an optional `마감일` date and `저장`, disabled while the field is empty. The field takes at most 25 characters (the core's `1-25 characters after trimming`).
- `저장` sends `{text, due}` (`due` null with no date). The field clears at once, so the next to-do can be typed while this one is saved. The add shows no toast.
- The new row is drawn when the core's answer and the record's read that follows bring it: a row with its round check box `<title> 완료로 표시`, kept by the agent the text names or the first agent. In the record it is an owner's to-do with no goal.
- A refusal puts the text and the date back in the field, unless a newer draft stands there, and shows one red line under the form, mapped from the core's `detail` in `client/src/words.ts`: `글 없음`, `글은 <n>자까지`, `쓰기가 너무 많음` (429); a text the writing guide refuses reads `글쓰기 규칙 · <rules> 없는 제목만 저장됨` when the core names the rules it hit and otherwise `글쓰기 규칙에 맞지 않는 제목 · 번호, 명령·옵션, 경로, 내부 이름, 괄호, 앞의 '이름: ' 꼬리표는 뺌`; any other refusal reads `저장하지 못함 · 다시 시도`, never the core's own words (lina-app#154). The line goes when the text changes or the owner leaves the view.

## Sub-features

- `action-add` writes an owner's to-do from the 할 일 view
- `action-refused` shows the refusal and gives the text back (by hand: the drive reaches none)

## How to get to it (user POV)

- The 할 일 view (`#/todos`): the form at its head.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`, the synthetic scene. Drivers read the page's copy of the record through `window.__linaScene`.

- **Add.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive actions`. On `#/todos`, `저장` is disabled; type `영수증 정리` into `할 일`; `저장` is enabled; choose it. The field is empty, no toast shows, the list holds the row `영수증 정리 완료로 표시`, and `window.__linaScene.rows` holds a to-do `영수증 정리` waiting.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/actions/actions-1280.{png,aria.yml,json}` and `actions-390.{png,aria.yml,json}`.

## Gotchas

- Never press these controls on a live core (README, Never press).
- An add cannot be taken back: the core has no route that removes an owner's to-do.
- The synthetic scene refuses only empty or over-long text, which the screen does not send, so no drive reaches a refusal.

## Not goals

- No editing an answer once sent; a new comment does that.
- No add from anywhere but the 할 일 view.
