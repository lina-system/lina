# Navigation

On a phone the app is a navigation stack: the first screen is the chat list (lina-app#514); a row pushes the next screen in from the right with a back control that names the screen it returns to, and the back control, the browser back button or, in the installed app, a swipe from the left edge slides it out again. An item (goal, to-do) opened over a list is not a pushed screen: it rises as a sheet over the screen it was opened from (lina-app#142); opened from a chat it is that chat's sidebar, a sheet over the chat (sidebar.md). On a wide window it is a split view: the chat list, then the chat or the list's panel, side by side.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- Every navigation pushes a history entry with a hash route (`#/todos`, `#/todos?detail=<id>`, `#/todos?chat=<agent>&card=<id>`, `#/goals/<id>`, `#/items/<id>`, `#/talk`, `#/talk/<agent>`, `#/talk/<agent>/me`, `#/talk/<agent>/activity`, `#/talk/<agent>/items/<id>`, `#/talk/<agent>/reports/<id>`, `#/desk`, `#/settings`). A notice's address (`#/talk/<agent>?card=<id>`, `#/talk?card=<id>`, `#/todos?at=first`) replaces itself with the chat or list it opens ([notifications-push](./notifications-push.md)).
- Back (the control, the browser button or the edge swipe) restores the screen, the selection and the scroll, and no frame shows the screen before its scroll is back.
- On a phone a push slides the next screen in from the right, and the back control or the edge swipe slides the top one out to the right (same-document View Transitions, direction set before the swap). The whole phone screen, its bar included, is the one moving box and moves only sideways, never down (lina#665, `tests/chat-layout.spec.ts`). Without `startViewTransition` or under reduced motion the screen swaps at once. The browser's own back or forward (its button, Safari's swipe in a tab) swaps at once, with the scroll back before the next frame, since the browser already draws that step.
- In the installed Home Screen app, a swipe from within 32 px of the left edge, moving right at least 40% of the width or faster than 0.45 px/ms at release, goes back like the back control. It does nothing in a browser tab (the browser's own swipe goes back there), on the first screen, for a mostly vertical gesture, or, as on iOS, while a push or pop still slides or a confirmation sheet (a rollback) is open (lina-app#33, `stackBusy` in `src/swipe-back.ts`); a detail sheet is not one of these: the swipe closes it like back.
- On a phone the back control reads the title of the screen it returns to (`대화` from the 할 일 view, `할 일` from an item's sheet).
- On a phone a detail rises as a sheet from the bottom over the screen it was opened from (lina-app#142), which stays drawn under it with its title and its scroll; the sheet has `닫기`, and back (the control, the browser button, the edge swipe or a tap on the dimmed screen) closes it. While the sheet is open the back control reads the screen under it, the one it returns to: the list's name. The screen under it never slides. Closing it leaves that screen at its scroll with the chosen row highlighted.
- On a wide window (over 900 px) the sidebar, the list and the detail sit side by side; the open row is an accent rounded rect with white text. With no detail open the detail pane folds away and the list takes the width; the row whose detail was just closed stays highlighted. The list and the detail each scroll in their own pane under the toolbar; the window never scrolls.
- The phone menu's top holds the logo and the wordmark `LINA`, which opens `#/todos` (lina-app#466), and nothing beside it but the install chip. Under it stand the plain rows `검색`, `할 일` and `데스크`, the head `대화` with the `목표` button at its right, one row per conversation, and a foot bar with the owner's button and the icons for `설정` and `노드`. A pushed screen's header shows the way to the goal list as an icon named `목표 목록`, and the goal list's own header is a back control, the title `목표` and, at its right end, an icon named `메뉴` that pushes the root menu (`#/talk`). A goal thread's header ends with the same `메뉴` icon, after its icon to the goal's detail.
- The wide rail has no conversation rows or `대화` divider. The adjacent goal list opens chats from agent names. `메뉴 접기` and `메뉴 펼치기` control the list and keep the rail at one width.
- On a phone the nav row and the bottom bar keep clear of the status bar and the home indicator (`env(safe-area-inset-*)`), so a Home Screen app on an iPhone puts neither under them.
- When the page carries `window.__LINA_APP_LABEL__ = {text, kind}` (set by the core on /app/, lina#730), a small chip with that text stands at the right of the head: in the wide toolbar of every screen, in the phone navbar of every pushed screen, detail sheets included, and beside the wordmark on the root menu (lina-app#181). `kind: "test"` is tinted orange, `real` or no kind is grey. At 390 the chip keeps its full text (up to 20 characters) and the back control's title shrinks first; the large titles are untouched. Text outside 1..20 characters after trim, or no variable, draws no element.

## Sub-features

- `nav-stack` pushes screens on a phone
- `nav-back` names the screen back returns to
- `nav-restore` restores screen, selection and scroll on back
- `nav-swipe` goes back on a left-edge swipe in the installed app
- `nav-split` shows the split view on a wide window
- `nav-install-label` shows which install the app is open on, at the right of the head

## How to get to it (user POV)

- Use the app on a phone or a narrow window.
- Use the back control or the browser back button; in the app opened from the Home Screen, swipe from the left edge.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`, the synthetic scene; the drive opens it fresh for each width.

- **First screen.** At 390, open `/app/?source=synthetic#/`. Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive phone-nav`. The chat list is on screen with its `할 일` row, no chat is drawn, and neither a menu nor a back control is.
- **Push.** Choose the `할 일` row: the address is `#/todos`, the title reads `할 일` and back reads `대화`. Choose the first goal. Its sheet opens at `#/todos?detail=<id>`. Choose its first link. The item replaces the goal in the same sheet. The list title and back control both read `할 일`.
- **Tap the dark part.** With the item's sheet open at 390, once its rise has ended, the strip between the bar's bottom and the sheet's top is at least 8 px tall, and a real pointer tap (`page.mouse.click`) in its middle closes the sheet: the goal returns in the same `detail-frame` (lina-app#184). A call on the scrim element does not count; whatever is drawn at that point takes the tap.
- **Back and scroll.** Go back in the browser: `#/todos`. In a 480 px tall window, scroll the 할 일 view to 120, open the first goal and go back in the browser as soon as the address changes: the list is at 120 again.
- **Reduced motion.** Emulate `prefers-reduced-motion: reduce` and choose the `할 일` row: the root never carries `data-nav`.
- **Edge swipe.** In a touch context with `navigator.standalone` set (the installed app), choose the `할 일` row, wait for the slide to end, and send synthetic touches from x 6 to x 200: the page returns to the chat list. From x 120, mostly vertical, slow and shorter than 40% of the width, on the first screen, or in a plain tab, the same touches leave the page where it was and call no history back.
- **Split view.** At 1280, open the first goal in the 할 일 view. The compact rail, goal list, to-do list and goal panel show together. Check the rail has no conversations. Browser back closes the panel.
- **Safe areas.** At 390, set `--safe-top: 47px` and `--safe-bottom: 34px` on the page (the tokens the page reads from `env()`). The back control starts at 47 px or lower; with `&live=down` the bottom bar's `연결 중` ends 34 px or more above the bottom; with all well no bottom bar is drawn and the screen's bottom padding is at least 54 px (lina-app#187).
- **Install label.** Before the page loads, set `window.__LINA_APP_LABEL__ = {text: "시험 사본", kind: "test"}` (Playwright `page.addInitScript`). At 1280 and 390, on `#/talk`, `#/todos` and `#/settings`, `install-label` reads `시험 사본`, sits at the right of the head and overlaps neither the title nor the back control. Without the variable there is no `install-label`. `npx playwright test tests/capture.spec.ts -g "install label"` captures both kinds as `captures/label-*`.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/phone-nav/phone-nav-1280.{png,aria.yml,json}` and `phone-nav-390.{png,aria.yml,json}`.

## Gotchas

- Headless Chromium has no notch and reports every `env(safe-area-inset-*)` as 0, so the safe-area step overrides the tokens instead; a device run still has to confirm it.
- The edge swipe is driven with synthetic `TouchEvent`s in a touch context with `navigator.standalone` forced true; Chromium cannot emulate `display-mode: standalone`, and a real finger on a device still has to confirm the feel.
- A swipe sent while the push still slides is ignored, as on iOS; the driver waits for the slide to end.
- On a phone the next screen enters the document when its slide starts, a frame or two after the tap; a step that reads it right after a tap waits for the root to drop `data-nav` first, or it reads the screen it left.
- The scroll steps use a 480 px tall window so the scroll they check is real on any scene.
- A detail opened from a shared link has no history behind it; back then replaces it with its list.

## Not goals

- No bottom tab bar.
- No restoring of folded or opened boxes on back.
