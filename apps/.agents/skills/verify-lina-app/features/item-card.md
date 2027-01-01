# Item card

Every item of the goals record shows as a raised card in the chat where it was born. A goal or a to-do has a mark, a title and one small status line. A question or an approval has its buttons under the text. The card is drawn from the item as the store holds it, so a change of the item redraws the card in place. A report in the chat is a card of its own (reports.md).

## Platforms

- `web`: shipped: the card in an agent's window under `대화` (lina-app#293).
- `mac`: planned.
- `iphone`: planned.

## Intended behavior

- A history message with a reference to an item (`ref {kind: "item", id}`, empty content) is one card of its own between the bubble groups, never inside a bubble. A reference to a report (`ref {kind: "report"}`) is the report's card, with the message's content (the agent's line on what the person must do) on its small line.
- Transcript cards span the chat column with 14 px corners, a shadow and no border; a monitor's card has a 1 px border. The person's own to-do right under its agent's words, with nothing prepared, belongs to those words: 14 px corners, a 1 px outline, no background and no shadow. The same to-do anywhere else, or with something prepared, stands on the raised card. A goal or a to-do has a row at least 48 px tall with 8 px vertical and 16 px horizontal padding. The title starts 12 px after the mark's slot with one metadata line under it and no face. On a wide window the person's own to-do has a row at least 60 px tall (54 px when outlined) and no line under its title: its goal's title, when it has one, follows its own title on a small tint, and its due day and the 24 px face of the agent assigned to it, else its keeper, stand at the row's end. The day reads `오늘`, `내일`, `2일 남음` within a week, `3일 지남` once passed and else the date; a finished to-do reads its date. A tap on the title opens the item's detail in the agent's sidebar, at `#/talk/<agent>/items/<id>` (sidebar.md). Only a monitor's card has a chevron.
- Marks: the person's to-do with no options has a 20 px square checkbox with 6 px corners, the only mark that is a control. An open question or approval has no mark. A goal has a 20 px ring in the agent's colour; on a wide window its row is at least 68 px tall and its mark stands in a 32 px slot. A done goal or to-do and an answered question have the green check of the checkbox's size; a done card's title is struck through.
- Ring: its filled part is the goal's `tasks_verified` out of `tasks_planned`, and assistive tech reads it as that share in percent (`0%` for a counted zero, a solid empty circle). While the two are null (no count: before a plan, and for a goal that has not started) there is no ring: on a wide window the goal's icon on a 32 px tile, on a phone a short horizontal dash, both read as `진행률 미상`. A stopped goal keeps its verified share and says `중단됨` in the chat and My to-dos, even if the last sentence still describes work in progress. Its card no longer offers a quote. A stuck goal keeps its ring where it stands and its status line reads `문제 생김 · <how it is being handled>`; no badge. No number stands beside the ring.
- Checkbox: a tap shows the tick at once (the title struck). 2.5 s later the answer `{text: ""}` goes to `POST /goals/items/<id>/answer` and the to-do is done; nothing reopens it. A second tap within the 2.5 s takes the tick back and nothing is sent. A refusal takes the tick back and shows the core's one-line error on the card.
- Question: the question's sentence is the title, on up to two lines, under a small line `질문 · <agent> · <goal>` (no goal's title when it belongs to none). The options are round buttons under the text, 8 px apart, wrapping as they need (lina#668), 36 px tall and 44 px on a phone, the same in a chat, a goal's detail and the to-do list; when every option is a picture (`![label](address)`) they stand two in a row, 12 px apart, each the picture at 4:3 over the same button. The recommended option is first and filled and marked `추천`; with no recommendation the order is the item's and none is filled. The question's reason (`todo.reason`) stands under the options as secondary text that wraps in full; a question without one has no such line (lina#1670). A tap on an option sends `{option}` with the option as the item holds it.
- In a wide thread a question with no options starts with one row: a question icon and its title, which opens its detail, with the kind line under it and its reason under that.
- An approval's to-do (`todo.approval`) never shows its own title or its codes (lina#278): the title is the rule's label, else the target; with a label the line under it is the secret's title or else the command, whole. The status line is the agent's name, then a secret's vault and, for a share, the addresses, `<time> 유효` and `한 번만 열림`. Its tiles are `거절` then `승인`, none filled, and a tap sends `reject` or `approve`.
- `나머지는 추천대로` appears when at least two open questions on the same goal can take their recommendations. It sends `{rest: "as_recommended"}`. Open questions that went ahead still count. Approvals, judgements and questions without recommendations stay open and do not count.
- A question with no options has a field of its own, `답 달기`, with `답하기` beside it (lina#2926): in the chat, in the opened row of `내 할 일` and on its detail. `답하기` is off while the field is blank. A sent answer folds the card; one that was not taken leaves the words in the field with the error under it. A question with options and an approval have no field. On a device that may not answer, the field takes no words and tells a screen reader why. A line typed in the chat is posted on the talk path as always; the core takes it as the open question's answer, and the turn ends with no reply bubble and no error: the question's card folds.
- An answered question folds in place behind the green check: the question at the list title size, its reason when it has one, then its answer on the last line (a picture answer by its label), or the agent's answered line alone. After a reload it reads the same.
- A question its agent ended on the person's earlier word or on evidence (`answer_source` `earlier` or `evidence`) folds to the question and its reason with the agent's line under them and the agent's face in place of the check (lina-app#477); one ended with the person's words of that turn folds with the check and their words.
- A done card with a result file shows a 44 px tall file card under its row with a folder mark, the file's name and a chevron on the same raised surface. A tap on it opens the file in the agent's sidebar (`#/talk/<agent>/runs/<run>/<name>`), never the card's detail.
- A goal that has an approved budget (`goal.spend`) shows one metadata line under the row, over a 1 px divider: `예산 <budget> · 사용 <used> · 남음 <left>`, then a link to each of its results (`goal.spend.results`) in the accent colour, opening in a new tab. Amounts are the core's decimal strings; `left` is after the reservation and `reserved` is not shown. A result that is not an https address without credentials is not shown. A goal with no budget has no line.
- An open to-do another agent prepares (lina#60) shows, under a 1 px divider, `<agent> 맡음` when that agent is not the keeper, the record's line, `남은 일 · <needs>` and the file's name as a link to the same address as in its detail (item-detail.md). A folded card and a to-do with neither field show none.
- The person's to-do's status line reads its due day (`오늘`, `12월 5일`) and the keeper agent. No card shows an elapsed time, a worker or a count on its face.

## Sub-features

- `card-row` the row's frame, title, status line and the tap that opens the detail
- `card-marks` checkbox, the ring and the green check, and none on an open question
- `card-tick` the checkbox's 2.5 s pause, its take-back and the answer it sends
- `card-question` the kind line, the reason, the options, pictures, the recommended option, the rest control and the typed answer
- `card-folded` an answered question with its reason and its answer under it
- `card-file` a done card's file card and the results in its detail
- `card-spend` a goal's budget line and its result links
- `card-prepared` what a to-do's assigned agent prepared

## How to get to it (user POV)

- 대화 → an agent → its window: the cards the agent posted among its messages.
- Address `/app/#/talk/<agent>`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic&cards=demo#/talk/ag-1`. The first agent's window holds, among its messages, a card for each of: `G6` (not started, no plan), `G7` (running, 1 of 3 tasks verified), `G8` (stuck, 1 of 3), `G9` (done, 3 of 3, its task's run left `이사 체크리스트.pdf`), the person's to-do `c-todo` `세탁소 옷 찾기` (no options), `c-ask-1` (text options, recommends `가족만`, under `G7`), `c-ask-2` (picture options `바다` and `산`, recommends `바다`, under `G7`), `c-ask-3` (no goal, no recommendation), and a report card for `rep_5e1f0a7c2b90` with the line `읽어만 보시면 돼요.`.

- **Surface.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive item-card`. The item and file cards align with both edges of the column with no border, 14 px corners and a shadow; the monitor's card has the same frame with a 1 px border. The light surface is `#ffffff` and the dark surface is `#232530` with an inset highlight. `c-todo` follows the agent's cards under its words, so it is outlined with 14 px corners and no background. Its row is at least 54 px tall on desktop and 48 px on phones, with `8px 16px` padding and a 12 px gap. The title is `14px 400` on desktop and `15px 400` on phones. On desktop the due day and the keeper's face stand at the end of the row at 12 px. On phones the single status line is below the title at 13 px, with no face.
- **Marks.** The square checkbox is 20×20 with a solid border and 6 px corners and a 44×44 touch target on phones. No open question has a mark. `G6` (no count) shows no ring: the goal's icon on a 32×32 tile on desktop, a 20×20 mark with a short dash on phones, named `진행률 미상`. `G7`'s ring is named `33%`. `G7`'s and `G8`'s are one third filled, 2.6 px, in the agent's face colour. `G8`'s status line starts `문제 생김 · `. `G9` has the check (19 px), a struck title and the raised file card `이사 체크리스트.pdf`, 44 px tall. No goal's card shows a digit and no card a time; only the monitor's card has a chevron.
- **Questions.** `c-ask-1`'s options are round buttons in a row, 8 px apart, 36 px tall at 1280 and 44 px at 390: `가족만` (filled, marked `추천`), `친구까지`, `링크 받은 사람 모두` (docs/design/chat.md, Parts, lina#668), with `아이 사진이 많아요. 가족만 열어 두면 나중에 넓히기 쉬워요.` under them; `c-ask-2`'s `바다` (filled, marked `추천`) and `산` stand in one row 12 px apart, each picture 4:3 above its button; `c-ask-3`'s `화요일 오전`, `목요일 오후`, none filled, with `두 날 모두 비어 있어요.` under them. `나머지는 추천대로` is under `c-ask-1` and `c-ask-2` only. The line above the title reads `질문 · <agent> · 가족 사진첩 정리` on `c-ask-1` and `질문 · <agent>` on `c-ask-3`; `c-todo`'s status line `<due day> · <keeper>`. The reasons are 13 px on desktop and 14 px on phones, whole and inside the card. Each question uses the same raised surface. No card holds a text field.
- **Tick, take back.** Tap `세탁소 옷 찾기 완료로 표시`: pressed and the title struck at once. Tap it again 0.8 s later; 3.5 s on, `window.__linaScene` still has `c-todo` waiting with no answer.
- **Tick, leave.** Tap it again: at 1.8 s the record is still waiting; then it is done with the answer `""` from the person, the mark is the check (no button), the title struck, the same card node; a second later it is still done.
- **Tile.** Tap `친구까지`: the record's answer is `친구까지` and the card folds in place to `가족 앨범을 누구까지 볼 수 있게 할까요?` with its reason and then `친구까지` under it at the metadata size, with the check; `c-ask-2` loses `나머지는 추천대로`.
- **Typed answer.** Type `화요일 오전이 좋아요` in `메시지` and press Enter: `c-ask-3` is answered with that text and folds; no `write-error`, no `답을 받지 못함`.
- **Picture tile.** Tap `산`: the answer is the `![산](…)` option and the card folds with its reason and `산` under its question.
- **Taps.** A tap on `G7`'s title opens `#/talk/ag-1/items/G7` in the sidebar, and the browser's back closes it; the file card `이사 체크리스트.pdf` opens the file `#/talk/ag-1/runs/<run>/이사 체크리스트.pdf`; the report card (an `a`, a document mark, the title `차트, 흐름도, 확인 기록까지`, a 19 px face and `읽어만 보시면 돼요.`) opens `#/talk/ag-1/reports/rep_5e1f0a7c2b90`.
- **Results.** Open the PDF from the file card and check that its first page renders. Open the same goal by its title and choose `결과물`. Check that the pull request row reads `PR lina/k-204` with no link and no `/forge/pulls` path, that the missing image reads `찾을 수 없음`, and the thumbnail size. Open an image and swipe left at 390 or press the next button at 1280. One step back returns to the results. Read the Markdown table and open a temporary address that returns 410. The preview shows an error. The screenshots use the prefixes `pdf`, `results`, `image`, `markdown`, and `expired`.
- **Rest.** On a fresh load tap `나머지는 추천대로` under `c-ask-1`: `c-ask-1` is answered `가족만`, `c-ask-2` the `![바다](…)` option, both fold. `c-ask-3` has no recommendation and keeps both options enabled. No bulk button remains.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/item-card/item-card-1280.{png,aria.yml,json}` and `item-card-390.{png,aria.yml,json}`.

## Gotchas

- Without `&cards=demo` the scene has no card rows and the first agent's window shows only bubbles.
- The tick's answer waits 2.5 s of real time; a drive that reads the record sooner sees it still waiting.
- Answered cards stay answered only until the page reloads: a load starts the scene again.
- The chat scrolls inside its own box, so a full-page screenshot shows only the window's end; scroll a card into view before clicking at a point on it.

## Not goals

- An item shown as a row in a list with the same mark; the mark is ready for it, the lists are other issues'.
- A task as a card in the chat: a task is a step inside its goal.
- Showing the person's typed answer as a kept message after a reload.
