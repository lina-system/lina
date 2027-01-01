# LINA app verification map

This directory is the maintained source for verifying what people see and do in the LINA app. Read this index before driving the app, then use the matching feature file as the recipe. Feature ids are shared across platforms: the Mac and iPhone apps reuse them, and each file's `Platforms` section is the parity list between the web client and SwiftUI.

## Baseline preconditions

- Dependencies are installed with `npm ci` and Chromium is available to Playwright (`npx playwright install chromium`).
- Run the commands from `apps/`. Set `export VERIFY_RUN_ID=<short-id>` for each run. Its directory is `apps/verify-runs/$VERIFY_RUN_ID/`.
- Launch a disposable instance with `node .agents/skills/verify-lina-app/scripts/verify.mjs launch`. It builds the client into the run directory and serves it on a free port on `127.0.0.1`.
- The instance serves the app under `/app/`, like the core does. Drives load `/app/?source=synthetic`, which draws the synthetic scene (`web/src/fixtures/synthetic.ts`) instead of reading a core: 3 agents with invented names and `할 일 6`. `&cards=demo` adds the first agent's card rows and their card messages in its window (see item-card.md). `&chats=demo` gives the first and the third agent a last message, so the chat list has an order and a dot for a chat this device has not shown (see sidebar.md). `&reports=demo` adds the first agent's report cards (see reports.md). `&attached=demo` adds one earlier message of the owner with a picture and a reference to the first agent's window (see talk-tab.md). `&talk=lost` drops the first send of the page on the way, and `&talk=arrived` takes it in full and gives the page no answer, so the retry can be driven (see talk-tab.md). `&core=<version>` names the version the scene's core reports (see settings.md).
- Run `verify.mjs doctor` and require `"healthy": true` before the first drive.
- Never drive an instance this run did not start, and never point the app at the owner's live core.

## Driving conventions

- Start every recipe from a fresh page load unless its preconditions say otherwise.
- Prefer ARIA roles and accessible names, then `data-testid`, over CSS selectors or DOM position.
- Treat every command and quoted string as literal.
- Every feature is driven at 1280 and 390 wide, the widths CI captures.
- Writes on the synthetic instance change only the page's own copy of the scene; a page load starts the scene again, so a drive restores the fixture by reloading. Drivers read that copy through `window.__linaScene` to check what a write did to the record.

## Proof and skip reporting

- Capture the user action and the resulting state, not only the final screen.
- `verify.mjs drive` writes, per feature and width, a screenshot (`.png`), an ARIA snapshot (`.aria.yml`) and a step log with each action and the state it produced (`.json`) under `verify-runs/$VERIFY_RUN_ID/evidence/<feature-id>/`.
- Record the feature id and entry point used with every artifact.
- Report an unreachable path with the attempted command and the unmet precondition.
- Do not report a skipped entry point as verified through a different path.

## Never press

- On a disposable instance (`?source=synthetic`) every control may be pressed: writes go to the page's copy of the scene and a reload undoes them.
- On a live core (a read-only pass after a deploy), never press `완료 표시` (a check box), `되돌리기`, `보내기` (in `댓글` or `대화`), `다시 시도`, `모두 읽음`, the `알림 받기` switch, the `모든 기기 알림` switch on `나` and in the profile menu or the rollback's `되돌리기` (설정's `기록` page), and never choose a notice in the profile menu's `알림` list or an answer button. They write to the owner's record (the rollback to the owner's work settings), and a read-only pass must leave it as it found it.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior. It then uses exactly these H2 sections in this order. `verify.mjs map` checks the order and the index.

1. `Platforms` lists `web`, `mac` and `iphone`, each with its state: `shipped`, `planned` or `not planned`.
2. `Intended behavior` states what a person must see or get. A QA run that finds otherwise reports a defect.
3. `Sub-features` lists short ids with one line for each behavior.
4. `How to get to it (user POV)` lists every user entry point.
5. `Driving it with verify.mjs` starts with `Preconditions:` and uses labeled bullets that pair each user action with an exact command and observable result.
6. `Gotchas` lists traps that can waste or invalidate a verification run.
7. `Not goals` lists what the feature deliberately does not do. A QA run reports these as suggestions, never as defects.

Keep implementation details out of the map. Name only user paths, stable handles, required state, commands and observable proof.

## Keeping the map current

- A pull request that adds or changes a screen adds or updates that screen's feature file and its [driver](../scripts/verify.mjs) together.
- Use [Psyche's `/maintain-verification-skill`](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/toolbox/skills/maintain-verification-skill/SKILL.md) to audit this map against the app periodically.

## Screen state words

One word per state on every screen (lina-app#179). `client/src/words.ts` defines the shared labels in `STATE_WORD`. The 할 일 view's rows, the record's head and its line in its goal's `작업` read the same word and the same time.

| State | Word | Time beside it |
| --- | --- | --- |
| planned | `예정` | none: it has not started; `결정 대기` for a goal that open judgements keep from starting |
| in_progress | `진행 중` | since it started |
| waiting | `대기`, or its wait's one word: `결정 필요` (what the person has to do), `다른 일 대기` | since its state moved |
| waiting on an open decision | `결정 필요` (the record's own wait word when it gives one) | since the question was asked |
| stopped | `중단됨` (with its wait's word after it) | since it stopped |
| done | `완료` | since it ended |
| answered decision | `답함` | since the answer |

A card's run history is `기록`, whether the card runs or stopped. A card with nothing of its own yet says `아직 기록 없음`.

## Features

- [할 일 detail](./item-detail.md) covers an opened item: why it is, then its history.
- [Agent notebook](./notebook.md) covers ideas, verdicts, evidence and requests in chat.
- [대화 tab](./talk-tab.md) covers the chat list and talking with one agent in its own app window.
- [검색](./search.md) covers the search palette: opening it, work hits in one list that names each kind, a Korean substring, and a hit opening its item.
- [Sidebar](./sidebar.md) covers what opens from a chat: the agent's stack of pages and items beside the chat, or on a full-screen phone page, and the chat that never moves.
- [Agent panel](./agent-panel.md) covers what the agent's page says: its card with the goal it works on, its tastes, and its routines and watches with pause and resume.
- [대화](./talk.md) covers a goal's one way to the agent's chat; it has no talk box.
- [Item card](./item-card.md) covers an item's card in the chat: its row, marks, ring, checkbox pause, question tiles, rest control, typed answer, folded line and file strip.
- [보고서](./reports.md) covers a report's card in the chat, the report in the agent's sidebar and its phone page, reading layout, images, blocks, updates and versions.
- [Owner actions](./actions.md) covers done, undo, done with open to-dos, answers and retry.
- [Feed](./feed.md) covers the timeline, the article list, the reader with its memos, and writing a post.
- [Lost connection](./connection.md) covers the banner over the to-dos while the live connection is lost, its time and its leaving.
- [Desk](./desk.md) covers the inbox, nested file links and preview errors.
- [Settings](./settings.md) covers the index and its pages: search, the `나` tab with its profile menu, notification switch and scheme, token usage, connections and the model gateway's status.
- [Language](./language.md) covers the choice of Korean or English, the browser's language before a choice, and the draft a change keeps.
- [Nodes](./nodes.md) covers the nodes screen: the work nodes with their connection and failing tools, and the one button that joins a new node.
- [Pair a new device by QR](./pair-device.md) covers the QR on the devices page, the paired device and the three checks on the new one.
- [Scenarios](./scenarios.md) covers the scenario catalog and one scenario's page, both without a service yet.
- [Navigation](./phone-nav.md) covers the phone navigation stack, the wide split view and back.
- [Install on the Home Screen](./install.md) covers the web app manifest, the icons and the service worker.
- [Notifications open where they point](./notifications-push.md) covers a notice opening the chat at its card, an item the app has not loaded, the first row of what waits and the notice list.
