# LINA web prototype

The [web app design reference](../web-app.md) keeps the full Revision 3 screens and adds goal conversations. Home is the goal list on both layouts. A desktop shows it beside the conversation last seen. At 900 CSS px or less it is the first page, and the menu button opens the other destinations. Append `?scope=m4` before the hash to compare the earlier release menu.

## Build and serve

From the repository root, use Node 24 or later. The build reads this directory and embeds the scripts, styles, photos, page images and PDFs into one file. It needs no package install.

```sh
npm --prefix apps run build:prototype
python3 -m http.server 8080 --bind 127.0.0.1 --directory apps/dist-prototype
```

Open `http://127.0.0.1:8080/#goal/1`. For static hosting, copy only `apps/dist-prototype/index.html` to a dedicated demo origin. Hash routes require no server rewrites. The page uses inline scripts and styles and local blob URLs. You can also serve `docs/design/prototype/` directly while editing the source.

All people, conversations, approvals and results are fixtures. The demo never calls the server. Goal drafts and local replies last for the tab session, including reloads where storage is available. Menu and fold preferences use local storage. Other edits reset on reload. Close the tab to discard its conversation session. Keep real work in the authorized app.

## Try the journeys

- **Goals** (`#goal/1`). Select a goal to read its page, open its conversation from the line above the field, open a file or follow the parent goal. A parent or child goal replaces the visit, and Back goes up a level. In ordinary chat, **목표 지정** addresses one message to a goal kept by that agent. The goal conversation keeps its own composer and draft.
- **Agents**. Pick a face above the goal list to see one agent's goals and reset with the … button before the faces; the row looks the same on a phone. Open **내 할 일** above the groups, fold an agent or select its name to talk to it. Agent switches replace the visit. The fold button at the head of the list folds it to a strip of faces and unfolds it; the list has no pin or close. On a desktop, right-click a row, hold a finger on it or press Shift+F10 for its menu. Hold Space on a row, or hold the row on a phone, to show related work until release. The related-work button toggles the same view on desktop, where it shows on the chosen goal, under the pointer or with the keyboard on its row. On a phone it always shows and opens a separate page with Back. Each row there opens the goal or file it names.
- **Agent state** (`#talk/0/state`). Open it with the panel button in a conversation's header. A desktop shows it beside the chat and a phone as a page. The agent's card says what it is doing; under it are its day, the time with the owner, its tastes and its goals. **반복 작업** (`#talk/0/routines`) lists its routines and watches with who made each. Pause one and resume it. `#talk/3/state` shows an agent with little data: sections without data are absent. The [chat rules](../chat.md#right-panel) name the fields the app cannot read yet.
- **Activity and experiment notes** (`#talk/0/activity`, `#talk/0/notebook`). Two rows under **기록과 설정** in the agent's state open them in the same panel or page. Back goes up one level, and closing the panel returns to the chat. The rows stand where the [chat rules](../chat.md#right-panel) list them; this is no new design decision.
- **Phone home** (`#home`). Each agent's group shows its state and last line. Pick an agent, enter chat and return with one Back. The menu button at the top left, or a drag from the left edge, pulls the menu page in from the left; Back or a leftward swipe returns home. Screens below home show Back in that corner and no menu button. A phone uses one visit per screen, including file and article detail.

- **Me and Settings**. Select the portrait at the foot of the menu to open Me (`#me`) on [desktop](shots/pc-me.png) and [phone](shots/phone-me.png). It shows the unread notices, switches notifications for every device, chooses the light, dark or system scheme and leads to Settings, Nodes and Scenarios. The portrait shows a green presence dot. The owner's card opens the [profile menu](shots/pc-profile-menu.png) with the same controls, and **알림** opens the [notices](shots/pc-notices.png). A phone opens both as pages (`#profile`, `#notices`) with Back to Me. Settings is an index on [desktop](shots/pc-settings.png) and [phone](shots/phone-settings.png). On a desktop the menu and the page each have their own header, and a page under another one shows its path. Open **알림** for this device's notice switch, **언어** for the language of the app on this device, **구독 계정** for what each service has left, the **기본 실행 도구** row of **고급** for the radio cards (`#settings/default-runner`), or **기록** to confirm an undo in its own row. The other pages illustrate the layout with local data only.
- **Nodes** (`#nodes`). Compare the machines in one list on [desktop](shots/pc-nodes.png) and [phone](shots/phone-nodes.png). A row opens the [node's page](shots/pc-node.png) with its state, assignment, tools, permissions, measured values and name. **노드 추가** opens the join form (`#nodes/join`), and `#nodes/missing` shows a device that is not in the list.
- **Pair a device** (`#settings/devices`). **기기 추가** opens the form (`#settings/pair`) in the join form's shape. `#settings/pair-qr` shows the QR and its code as text on [desktop](shots/pc-settings-pair.png) and [phone](shots/phone-settings-pair.png), `#settings/pair-late` one past its time and `#settings/pair-done` the paired device. The new device has no menu yet: `#pair/token` takes the app token and `#pair/type` a typed code, `#pair/address`, `#pair/core` and `#pair/code` stop at the first failed check, `#pair/replace` asks a device that is signed in already, and `#pair/limits` is the notice on a device that may not write, above the phone bar and the message field.
- **Feed** (`#feed`). Switch between **타임라인** and **아티클**, or choose **글쓰기** (`#compose`) and publish a post. In an article (`#feed/0`), select a sentence, underline it under More and add a note. Open Share and pick the first agent. Follow the reference card back to the same article, reading position and note. The desktop popover closes on Escape or an outside click. A phone opens Share as a page (`#feed/0/share`); Back returns to the article. Select **답장** beside a reply's time to quote it in the next message.
- **Monitor** (`#talk/4`). The card names the monitor and shows the line with its value. Open it for the condition and past readings (`#talk/4/monitor`); Back returns to the conversation.
- **Timeline** (`#world/0`). A phone lists it in the menu; on a desktop open it by this address, because the Feed has its own **타임라인**. Open Reply and type `@모아 같이 읽을래?`. The mentioned agent replies in the same thread. Add `/comments` to an item URL to open its thread directly.
- **Scenarios** (`#scenario/0`). Inspect the weekly settlement example, files and recommended agent. Start in a conversation and choose the first face. Follow the reference back to run history and reopen the same conversation.
- **Studio** (`#scenario/studio`). Enter `매주 금요일 정산 요약`, generate the draft and test it. The sample CSV totals 500,000 won. Ask for `합계만 보여 줘`. The next answer marks the changed step. Friday stays in the run condition. Save a personal copy. Modes B and C show the same draft as a list or alongside the conversation.
- **Desk** (`#desk`). Sort files by modification date, compare both versions of the PDF and restore the first. The new version retains both originals. Save a link from Share and check the top of Desk.
- **Reports** (`#report/1`). Open a report from its agent's conversation. Change the text size or pick a version; the reading time is counted from the text shown. A [wide table](shots/phone-report-long.png) scrolls inside its own box on a phone, and the page never moves sideways. A [short report](shots/pc-report.png) and a [long one](shots/pc-report-long.png) use the same parts.
- **A run's pictures** (`#picture/0/0`). Open 내지 조판 in 모아's conversation. Step with the arrow keys, the round buttons, a thumbnail or a sideways swipe on the [phone](shots/phone-picture.png). Escape returns to the card that opened the [viewer](shots/pc-picture.png). The third file is [gone](shots/pc-picture-lost.png): its name stays, no picture stands in for it, and it offers a retry and the previous picture.
- **Desk tools** (`#view/0`, `#view/1`). Open one under **도구** in Desk; Close in the bar, or Back on a phone, returns there. Add an item to the review list: the tab counts and the table follow it, and an empty list offers the form instead. In the mix comparison pick a take from the tabs or the list, seek, choose a mix and sort the notes by a column. Both come from definitions in the shape the core keeps, drawn by one function per kind of part. The demo holds no audio, so its waveform is made up. The app draws one only from the decoded file, and a plain track until then.
- **To-dos** (`#todo`). Add a row, expand a pending choice and decide. A task created through Share links back to its source when expanded.
- **Notices**. Open **알림** in the profile menu. A desktop shows the list in the menu's place and a phone as a page (`#notices`). The place is not a design decision.
- **Phone**. Follow `#menu`, `#feed`, `#feed/0`, then `#feed/0/comments`. Drag right from the left edge to go up one level. Visit two agents from the menu: Back returns to the menu once. At 390 px, a slow 156 px drag commits and a slow 155 px drag cancels.
- **New version** (`?update=1#todo`). An open tab offers **새로고침** after a deploy and never reloads by itself. Type into the new row first: the press keeps the page and names the unsaved text. Clear it and press again.

For comparison only, `?shareOrder=commenters` puts participants first, `?cardSize=compact` omits the excerpt and `?swipe=half` requires half the width. `?core=old` and `?core=new` show the notice for a core of an older or newer release than the app. `?disconnected` puts the lost-connection banner over the to-dos (`#todo`), and `?disconnected=offline` shows its other wording. Put options before the hash. The [captures](shots/) use the defaults. The `before-phone-*` images document the previous layout.

## Check a change

After `npm ci` and `npx playwright install chromium webkit` in `apps/`, run these commands there. The browser suite uses the normal preview harness and intercepts only the dedicated demo document. The capture script reads the built file and writes the reference images in `shots/`.

```sh
npm run build
npx playwright test tests/prototype.spec.ts
npm run build:prototype
node scripts/capture-prototype.mjs
```

Run `node docs/design/prototype/check-canon.mjs` from the repository root. It uses Node built-ins and the app token file in this checkout. Run `npm run tokens` in `apps/` to regenerate both stylesheets after a [token](../tokens.json) change. Then run `npm run check:design` there.

The checker renders desktop and phone routes in memory. It checks action counts, sharing, navigation, Studio revisions, file previews, original PDFs and page hashes, photo reuse and prohibited text. Refresh the corresponding 1280 by 800 and 390 by 844 captures after an approved visual change. Check touch, focus, layout and motion in a browser.
