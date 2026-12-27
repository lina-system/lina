# 보고서

An agent's long report reaches the owner as one report card in the conversation. The card opens the report as the document alone, in the agent's sidebar (sidebar.md): beside the conversation on a wide window, on a full-screen page on a phone. The viewer reads like a document (a reading width, three text sizes, real headings, tables, the report's own images) and draws charts, diagrams, callouts and folds from the body. The open report follows its agent's edits, and its earlier versions are one tap away.

## Platforms

- `web` ships the chat card and a desktop inspector or full-screen phone page.
- `mac`: planned (the GPUI app draws a sidebar beside the conversation; nothing is built in `native/` yet).
- `iphone`: planned (the GPUI app's full-height sheet; nothing is built in `native/` yet).

## Intended behavior

- A message line `[[report:<id>|<page>|<summary>]]` (lina#263's reference) shows as one card, the same row as an item's card (item-card.md, lina-app#293): a document mark, the report's conclusion (its summary, else its title) as the title, and a status line with the agent's face and name. A history message that refers to a report (`ref {kind: "report"}`) is that row standing on its own between the bubble groups, with the message's words (the agent's line on what the person must do) in place of the name. No time on its face; the whole row opens the report. The chat never shows the report's body or the raw line. An agent row's last line reads the summary.
- In a long conversation, opening, reloading and reconnecting with a resync read only the reports in view. Scrolling a card into view fills in its title and agent. An edit updates a visible card. A card opens even before its details arrive (lina#2463).
- A report page address in a message's words (`…/reports/<id>/page`) opens the viewer on a plain click (also one that lands on the link's text); a modified or middle click, and any other address (the old dashboard's `/r/…`), stays the browser's.
- Wide window that holds the chat's 360 px, its line and the sidebar's 320 px (lina-app#274, #514; the goal list folds to its 68 px strip up to 1042 px, so any window from 900 px holds them): the card opens the report in the agent's sidebar beside the conversation, which stays visible and usable, above the agent's page on its stack (sidebar.md). Its left edge drags (or takes the arrow keys) to widen or narrow it, keeping at least 360 px for the chat inside its own separator line (the line, 1 px, and any fraction of the window come out of the sidebar, lina-app#274), and the width is kept; the edge reads `aria-valuenow` (the width drawn), `aria-valuemin` 320 and `aria-valuemax` (the widest that leaves the chat its 360), and an arrow key moves it 32 px. A second card replaces its content without a new history entry. `닫기` or Escape closes the sidebar and leaves the conversation, its scroll and its draft as they were; its back control returns to the agent's page.
- At 900 px or less, the report opens on a full-screen page with Back before the title. On a narrow desktop where the person unfolds the goal list and the inspector no longer fits, the report page fills the conversation pane. The desktop navigation stays visible. Both pages have no resize or height controls.
- The viewer shows the report's title in the shared header or its own bar on a report page. Under it the text sizes `작게`, `보통`, `크게` (kept on the device) at the left and one button per version at the right, oldest first, the newest reading `vN 현재` and the one shown pressed. Then `목표 · <goal>` when the report has one, the report's summary as the first line, and the agent, `업데이트 <time>`, the version and `읽는 시간 N분`, counted from the text shown at 500 characters a minute; no dashboard rows. The body's `#` is a heading under the title, `##` under that. A number column aligns right in even figures; a long table scrolls in its own box under a header row that stays; a narrow viewer folds each row of a table of up to four columns into a card with every cell after its column's name, and a wider table keeps its columns and scrolls sideways inside its own box. The page itself never moves sideways.
- Each image belongs to the displayed version. In a disposable core with `web/tests/report.mock.json`, run `core-report.spec.ts` with one worker and the `wide` and `phone` projects. The chart survives removal of the original file. A new version shows a wider chart, and opening the first version shows the original again.
- Images: only the report's own (`images/<n>` or `/reports/<id>/images/<n>`, lina#263's image route); any other address shows a grey note and is never fetched. An image inside a fold, a callout or a table cell is read, drawn and opened large like any other, in document order. One image in a paragraph is wide, several stand side by side, each with its caption (its title, else its alt) under it. A tap opens it large over the whole window (above the app's bars, at every width) with `이전 그림`, `다음 그림` among the document's images, `n / m`, a thumbnail of each, `닫기`, Escape, a sideways swipe and the arrow keys; its Escape closes only it, and its arrow keys step through the images as they are now, like its buttons. It stays on the image it was opened on while other images of the document finish loading or are read again; an open image that is refused or leaves the body closes it. An image the core does not give reads `[그림: <caption>] 그림을 불러오지 못함`.
- Blocks in fenced code: ````lina:chart [bar|line|share|stacked] [title]```` then a table (first column the labels, up to four series; `share` is a donut of one series or stacked bars, and a donut or stacked chart with a negative value is refused (bar and line draw negative values); one row is a stat row; one series of a bar chart with no negative value is drawn as rows, each the name, a track filled to its share of the largest value, and the number; `type:` and `title:` lines say the same), ````mermaid```` (theme colours light and dark, `−`, `맞춤`, `+` and a sideways drag in its own box; `맞춤` shows the whole diagram inside its box, and once pressed it follows the box's width by itself, with no second press, when the sidebar is resized or a fold around it opens, until `−` or `+` picks a zoom (which then stays), the steps run from the smaller of 50 % and the fit up to 300 %, and `−` or `+` is disabled at either end; it opens at no less than 75 %, so a wide one is read by dragging), ````lina:callout [note|decision|warning] [title]```` (a quiet box), and `````lina:fold <title>````` (closed; it may hold blocks in shorter fences; one holding a decision or warning box shows `안에 결정 필요` or `안에 주의` on its closed line, the box staying in place inside).
- A block that does not parse (a non-number cell, no table, more than four series, an unknown chart or callout kind, an unknown `lina:` name, an empty diagram, a fold without a title, a diagram Mermaid refuses) shows its source and one line `<kind> 블록을 그리지 못함: <why>`. Nothing is dropped.
- When the agent edits the open report (the core's `reports` change event), the viewer shows the new version in place with a small `업데이트됨`; a tap on it clears it. The block being read stays where it is, whatever the new version adds above it; when the new version drops that block, the one in its order takes the place. A `reports` event that replaces only the report's image files (a Desk sync: same version, time and body) redraws its images in place; each image stays on screen until its new copy is in. The version buttons list every version (a button's title holds its time and line); an earlier one opens with `이전 버전 vN을 보는 중` and `최신 보기`, and its head reads that version's own time. An earlier version on screen when a new one comes in stays with its own body and `이전 버전` line, while the buttons gain the new one as `vN 현재` and `업데이트` reads it, so every listed version opens itself and only the newest opens the plain address (lina-app#274).

- A picture a run left opens on the same dark stage (`#/runs/<run>/<picture>`, item-card.md): whose result it is and how many pictures the run has, the file's name, size and kind, `파일 받기`, `n / m`, the steps and the run's own pictures as thumbnails. The arrow keys, the thumbnails and a sideways swipe step; Escape closes and the focus returns to the row that opened it. A picture whose file is gone reads `그림을 찾을 수 없음` with its name, `다시 시도` and `이전 그림 보기` (`다음 그림 보기` for the first one). A failed read, a lost connection and a refusal (`권한 없음`, with no retry) stand in the same place.

## Sub-features

- `report-card` one card per reference line or report message in the chat
- `report-inspector` the report in the sidebar beside the chat: resizable, closeable, replaced by the next card
- `report-page` opens a report across the phone viewport or the conversation pane on a narrow desktop
- `report-reading` header, text sizes, headings, tables with sticky headers, number columns and row cards
- `report-images` own images only, wide, side by side, captions, lightbox with previous and next
- `report-blocks` charts, diagram, callouts, folds, and broken blocks with their source
- `report-updates` in-place update with its mark, version history, and images redrawn when only they change

## How to get to it (user POV)

- The chat list → an agent → a report card in its messages, or a report page link in a message.
- Address `/app/#/reports/<id>` (`?v=<n>` for one earlier version).

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic&reports=demo`: six synthetic reports (`rep_5e1f0a7c2b90` long, three versions, on `k-101` and `G1`, with a wide table, three generated images and one outside image, line, bar, share and stat charts, a diagram, callouts and a fold holding a decision; `rep_0b5d3c6e8a14` plain markdown with no blocks; `rep_9c2e7f41d6a3` six broken blocks; `rep_3a7c0e5f9b21`, reachable by address only, with images only inside a fold, a callout and a table cell and one image the core does not give; `rep_6c1e8d3f5a27`, by address, whose first image the synthetic core answers 2.5 s late; `rep_7d4b2e9a1c06`, by address, with share and stacked charts holding a negative value and bar and line charts with negative values), and the first agent's window holds the lines that sent the first two and a sentence linking the third and an old `/r/` address. `window.__linaReportElsewhere.edit(<id>)` edits a report as its agent would, and `window.__linaReportElsewhere.images(<id>)` replaces only its images (same version and body), each with the `reports` event after it.

- **Cards.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive reports`. On `#/talk/ag-1` two cards read the titles `차트, 흐름도, 확인 기록까지` and `백업 세 곳의 상태` (the reports' summaries), each with the agent's face and `Pesk` and no time; the window holds neither `묶음별 변경` nor `[[report:`. The report row of a history message is driven in item-card.md.
- **Open.** Choose the first card and verify the title. At 1280 the chat beside the inspector keeps at least 360 px. At 390 the page fills the viewport from y=0 and has no height controls.
- **Resize.** At 1280 drag `side-resize` 160 px left. Its `aria-valuenow` grows by more than 100. Drag past its widest and check that `aria-valuenow` equals `aria-valuemax`, the sidebar is that wide and `agent-talk` is still at least 360 px. At 1100 the inspector gives way to `aria-valuemax` and the chat keeps 360 px. At 1000 the goal list folds and the inspector stays; unfold the list and the report fills the conversation pane (`side-panel`, `data-form` `page`, no resize or height controls, desktop layout, no sideways scroll). `닫기` returns to `#/talk/ag-1` with the kept width unchanged, and the card opens the inspector again. At 1010 with the list folded the sidebar stands beside the chat, at 320 px or more, with the chat at 360 px or more. At 1280 again it has its width back. At 390 check the absence of `side-grab` and `side-expand`.
- **Images.** Choose the first image: `1 / 3`; `다음 그림` twice reads `3 / 3` with `다음 그림` disabled; `이전 그림` reads `2 / 3`; one `report-image-outside` note.
- **Update and history.** `__linaReportElsewhere.edit("rep_5e1f0a7c2b90")`: `업데이트됨` shows and the report's `data-version` is `4`; the version buttons read `v1 v2 v3 v4 현재`; `v1` shows `이전 버전 v1을 보는 중`, `최신 보기` takes it away.
- **Images inside blocks.** `#/reports/rep_3a7c0e5f9b21`: three images drawn (inside the fold, in the callout, in a table cell), none left loading, and one line `[그림: 불러오지 못하는 그림] 그림을 불러오지 못함`. `__linaReportElsewhere.images("rep_3a7c0e5f9b21")` redraws all three.
- **Late image.** `#/reports/rep_6c1e8d3f5a27`: while the first image still loads, open `셋째 그림`: `셋째 그림`, `2 / 2`; when the first comes in (about 2.5 s), still `셋째 그림`, now `3 / 3`.
- **Negative values.** `#/reports/rep_7d4b2e9a1c06`: two refused blocks reading `차트 블록을 그리지 못함: 비율 차트에 음수 값 "-10"` and `… "−2"` with their source, then a bar and a line chart drawn with their negative values.
- **Sideways.** Playwright `report-page.spec.ts` in the `phone` project: the long report at 390 in light and dark is no wider than the page, and its eight-column table scrolls in its own box.
- **Large image.** Open any image: the layer is at x 0, y 0 and the window's full size, and the point 20 px below the top is the layer, at 1280 and 390. Escape closes it and leaves the viewer; a second Escape closes the viewer.
- **Diagram fit.** Press `맞춤`: the diagram's right edge is inside its box and `−` is disabled. At 1280, narrow the sidebar (its edge, or the arrow keys on it) and press `맞춤` again: a smaller zoom, still inside the box.
- **Earlier version time.** Open `v1` from the version buttons: the head's time (its title) is the time in that button's title.
- **Images alone.** `__linaReportElsewhere.images("rep_5e1f0a7c2b90")`: the first image's address changes and its picture reads `교체 1`, the report's `data-version` stays the same.
- **Broken blocks.** `#/reports/rep_9c2e7f41d6a3`: six `report-block-broken` blocks, each with its error line and its source.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/reports/reports-1280.{png,aria.yml,json}` and `reports-390.{png,aria.yml,json}`.

## Gotchas

- Without `&reports=demo` the scene has no reports: the chat shows no card and `#/reports/<id>` reads `보고서를 찾을 수 없음`.
- Mermaid loads only when a report holds a diagram; its first drawing takes a moment (`그리는 중`).
- The sidebar's width and the text size are kept in browser storage across reloads. A fresh context starts at 340 px (380 px from 1440 px up) and `보통`.
- A Desk report's body keeps its own image addresses (`../img/a.png`); the core's API does not say which of its image places each one is, so those images show as notes (see the run's report.md).

## Not goals

- Importing old reports or serving the old dashboard's `/r/…` addresses (lina#788); those links open in the browser as before.
- Editing a report, or writing one from the app.
- Opening images from outside the report, local files or other reports.
- The Mac and iPhone GPUI layouts (`native/`).
