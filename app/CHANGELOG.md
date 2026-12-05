# Changelog

All notable changes to this project are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow the
[lina-system alpha rule](https://github.com/lina-system/.github/blob/main/POLICY.md) `0.0.1-alpha.YYYYMMDD.N`.

## [Unreleased]

- The app is one navigation (lina-app#514): a messenger-style chat list and, beside the chat, a sidebar. The list holds the 할 일 row with its open count, then the agents by newest message, each with its face, name, last message in one line, a mark while one of its goals runs, and a dot when its chat has a message newer than the last this device showed (kept per agent on the device, `lina-app:seen`; the chat on screen has none); it has a search over the agents, their open goals and the open to-dos, and a footer with the person's face, the desk and settings. On a phone the app opens on the list; on a wide window it opens on the chat of the agent set as `lina_agent`. Each agent's sidebar is a stack whose bottom is the agent's page, with a goal, to-do, work card, report or the activity opened above it; its back control removes one step, closing it clears the stack so the panel button reopens it on the agent's page, and on a phone it is a sheet over the chat. The status line above the write field opens the activity, and a report opens in the same place. The phone's menu drawer and the report inspector beside the chat are gone. Corners are less round: one set of radius tokens (3, 5, 7 and 9 px, and round for faces and dots) and one light shadow for every floating layer.
- The full app opens on conversations. Each agent's card lists its assigned ledger to-dos, including work under another agent's goal. Open a row to read its completion condition, parent goal and linked work records.
- A work-only install (`VITE_LINA_MODE=work`, `npm run build:work`) is the owner's goals / to-do app: 대화, 상태 and agent-ops (running cards, worker runs, retry, work-card inbox, reports) are gone from the UI and are not called; the default build is unchanged. Switching dist does not restore the other product's on-device snapshot.
- A report reads as a document (lina-app#114): its title, agent, time and goal over the body at a reading width in three text sizes, headings under the title, tables whose number columns align right under a header row that stays and whose rows fold into cards when narrow, and only the report's own images (also inside folds, callouts and table cells), read with the page's credentials (the session token header on a loopback core, the sign-in cookie behind the gate) and drawn from object addresses that are read again when the report changes (also when only its images do) and released once replaced or when the viewer changes, wide, side by side, captioned and large on a tap over the whole window with previous and next.
- A report's body draws charts (`lina:chart` bar, line, share, stacked, and a stat row; a share chart refuses a negative value), Mermaid diagrams in the app's colours with zoom (a fit that shows the whole diagram in its box as it is now, steps that stop at either end) and a sideways drag, quiet callouts and folds that mark a decision or warning inside them; a block that does not parse shows its source and one error line (lina-app#83). Adds the `mermaid` dependency, loaded only when a report holds a diagram.
- A chat message's report reference shows one report card, also in its work card's detail; it opens the report in the agent's sidebar beside the conversation, and in a sheet on a phone, which follows the agent's edits with an `업데이트됨` mark, lists every version with its own time (an earlier version on screen keeps its body while its list takes in a newer one, and each listed version opens itself), and closes with Escape (lina-app#50). `&reports=demo` adds synthetic reports to the synthetic scene.
- A hub card (`hermes:<id>`) stopped on a decision or feedback with no `waitingOn` reads `다른 일 대기` unless its question is in the work inbox (G138).
- A card's `기록` reads one line per step the core serves (`plain.history`), `time · what it did`; a round's verdict is a small mark beside its step, and a card with no steps keeps its old record in one closed `이전 기록` fold (G138, lina-app#269).

## [0.0.1-alpha.20261102.1] - 2026-11-02

### Added

- Repository start.
