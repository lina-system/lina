# LINA web prototype

Revision 3 is the [web app design reference](../web-app.md). Serve this directory over HTTP. From the repository root, run `python3 -m http.server 8080 --bind 127.0.0.1 --directory docs/design/prototype` and open `http://127.0.0.1:8080/`. Desktop opens Desk. At 900 CSS px or less the menu opens first. The **M4 출시 범위** switch limits the menu to the release scope.

All names, conversations and results are fixtures. Reloading clears edits. The prototype sends no messages, registers no schedules and submits no reviews. Use the client protocol and authorized data in the app.

## Try the journeys

- **Settings** (`#settings`). In the full menu, tap the moon to change quiet mode. Edit the daily hours in Settings and save. Model, usage and connection rows illustrate the layout with local data only. The [desktop](shots/pc-settings.png) and [phone](shots/phone-settings.png) captures show the settings groups.
- **Feed** (`#feed/0`). Select a sentence, underline it under More and add a note. Open Share and pick the first agent. Follow the reference card back to the same article, reading position and note. The desktop popover closes on Escape or an outside click. The phone sheet slides up from the bottom.
- **Timeline** (`#world/0`). Open Reply and type `@모아 같이 읽을래?`. The mentioned agent replies in the same thread. Add `/comments` to an item URL to open its thread directly.
- **Scenarios** (`#scenario/0`). Inspect the weekly settlement example, files and recommended agent. Start in a conversation and choose the first face. Follow the reference back to run history and reopen the same conversation.
- **Studio** (`#scenario/studio`). Enter `매주 금요일 정산 요약`, generate the draft and test it. The sample CSV totals 500,000 won. Ask for `합계만 보여 줘`. The next answer marks the changed step. Friday stays in the run condition. Save a personal copy. Modes B and C show the same draft as a list or alongside the conversation.
- **Desk** (`#desk`). Sort files by modification date, compare both versions of the PDF and restore the first. The new version retains both originals. Save a link from Share and check the top of Desk.
- **To-dos** (`#todo`). Add a row, expand a pending choice and decide. A task created through Share links back to its source when expanded.
- **Phone**. Follow `#menu`, `#feed`, `#feed/0`, then `#feed/0/comments`. Drag right from the left edge to return one visit. At 390 px, a slow 156 px drag commits and a slow 155 px drag cancels.

For comparison only, `?shareOrder=commenters` puts participants first, `?cardSize=compact` omits the excerpt and `?swipe=half` requires half the width. Put options before the hash. The [captures](shots/) use the defaults. The original captures retain JPEG bytes and `.png` filenames. The settings captures are PNG files.

## Check a change

Run `node docs/design/prototype/check-canon.mjs` from the repository root. It uses Node built-ins and the app token file in this checkout. Run `npm run tokens` in `app/` to regenerate both stylesheets after a [token](../tokens.json) change. Then run `npm run check:design` there.

The checker renders desktop and phone routes in memory. It checks action counts, sharing, navigation, Studio revisions, file previews, original PDFs and page hashes, photo reuse and prohibited text. Refresh the corresponding 1280 by 800 and 390 by 844 captures after an approved visual change. Check touch, focus, layout and motion in a browser.
