# Web app design and M4 review

> Architecture: [Apps](../ARCHITECTURE.md#apps)

## Invariant

Start UI changes in the [canonical prototype](prototype/README.md) under `docs/design/prototype/`. Update the affected [captures](prototype/shots/) and pass [check-canon.mjs](prototype/check-canon.mjs) before porting a screen to `apps/web/src/`. A person can follow a reference, act on it and return to the same item, reading position and draft.

### Forcing failure

The [screen review](https://github.com/lina-system/lina/issues/887) found competing ways to move an item into a conversation. Earlier screens offered 25 conversation buttons across the comparison set and up to five controls in a row. The previous sidebar specification also put Desk below conversations. The desktop menu now holds Home, Feed, Desk, Search and Settings in that order, and ordinary items use Share. Only a scenario detail offers **대화로 시작**.

## One item in the center

Home is the goal list on both layouts ([#2156](https://github.com/lina-system/lina/issues/2156)): the face row, **내 할 일** with its count, then one group per agent. A group's name line shows the agent's state and the last line of its conversation and opens that conversation; the agent's goals sit below it. The full [desktop navigation](prototype/shots/pc-sidebar-desk.png) is a 64 px icon menu, the 340 px goal list (296 px in a window up to 1120 px wide, 280 px beside a side panel) and the body. The body opens on the conversation last seen, or the first agent's on a first visit; Desk is one destination of the icon menu. [Folding the list](prototype/shots/pc-goal-menu.png) leaves a 68 px strip with the to-dos, one face per agent and their counts, and keeps the selected conversation and drafts in place. In a window too narrow for the list, a chat and its side panel, opening the panel folds the list until the panel closes. A [phone opens on the list](prototype/shots/phone-goals.png). The menu button at its top left, the side of the desktop menu, opens the [menu page](prototype/shots/phone-menu-desk.png) of **Tasks -> My Environment -> Me**: search, to-dos, scenarios, feed, timeline, Desk, Settings, Nodes and the profile. Agents appear only in the list, so the menu page carries no conversation rows and no goal button, and `#goals` opens home. [nav-order.ts](../../apps/web/src/ui/canon/nav-order.ts) defines the full and M4 task orders.

| Section | Full design | M4 release menu |
|---|---|---|
| Tasks | Home with To-dos, Feed with Timeline as a tab beside the articles, Desk, Search | Home with To-dos, Feed, Desk, Search |
| Conversations | Home on both layouts: agent groups with their state, last line and open goals, under a face row that narrows the list to one agent. | Agent name and preview |
| My Environment | On desktop, Settings below Search, and Nodes and Scenarios from Me. The phone menu is not settled. | Settings above Me in the rail, with Nodes inside it, and as two icons beside Me in the phone menu's foot bar |
| Me | Current user's portrait and name at the foot of the sidebar. It opens the profile menu: notices, the notification switch, the light or dark scheme and Settings. | Same |

Open detail on request, a direct link or a restored selection. Keep notices and device controls reachable. Keep the [work-only build](../../apps/README.md#work-only-install) limited to its existing destinations.

While the core is of another release than the app, a warning banner under the head of every screen names the side to update. On a phone, a page that opens over a screen, such as an agent's page or the post composer, covers it until the page closes. It starts on the content column and holds a warning icon and one bold line, with no explanation and no way to dismiss it. The status line stays for the connection and failed reads.

### Goal conversations

In [#1561](https://github.com/lina-system/lina/issues/1561), opening a conversation could dismiss an unpinned list. The [goal list](prototype/goal-sidebar.js) has no pin and no close ([#2156](https://github.com/lina-system/lina/issues/2156)). The fold button at the head of the list is the only control that changes the kept choice, which survives a reload. A side panel in a narrow window folds the list for as long as it is open and leaves that choice alone; the fold button then lasts only until the panel closes. The menu carries no faces. Above the list, one face row starts at everyone and narrows the list to one agent, with the same shape on desktop and phone; choosing the face again or the group icon clears it. In the list each agent is a group: the name opens ordinary chat, the arrow folds the group and the number counts its goals. A goal opens a [central thread](prototype/shots/pc-goal-thread.png). The chosen goal, the current agent and the current menu item take a flat highlight with no box and no ring. A goal row is one line with its state at the right; a title too long for the line wraps, and nothing is cut. Its related-work button stays hidden until the goal is chosen, under the pointer or focused, and always shows on touch. Hold the row for a temporary [relationship view](prototype/shots/pc-goal-solo.png) of its ancestors, descendants, agents and files. Release restores the same screen. Keep the same controls available by keyboard.

The [prototype composer](prototype/view-goal.js) stores local messages by goal. Ordinary chat selects one goal from the same agent's list for the next send only. The separate thread names its recipient on every send. The [talk contract](../../contracts/openapi/talk.yaml) supports item history and explicitly addressed messages. A live implementation must bind the expected agent, preserve the message ID on retries and respect permission and availability failures. Fixture replies prove none of those server behaviors. The release client keeps its existing targeting rules.

### Screens and release boundaries

| Surface | Interaction contract |
|---|---|
| Talk and goals | Preserve the [chat column and composer](chat.md). Keep drafts with their intended agent or goal. Show the plan, verified progress and result. A goal's detail has five tabs: progress, evidence, workers, questions and approvals, results. Acknowledging a request proves receipt only. |
| To-dos | Add a row, expand the pending choice and decide in place. Group ongoing agent work below. Open the original task, question or goal. Only the [approval card](cards.md) can settle a protected action. |
| Desk C | Keep pins, file table and version inspector together. Compare versions and restore as a new version. Reopening an item from a conversation or goal preserves identity, data and access checks. Render documents as text, CSV as tables and PDFs from their actual pages. |
| M4 Feed A | Show the source, time and reason for a [personal recommendation](https://github.com/lina-system/lina/issues/807). Open on the [timeline](prototype/shots/pc-feed-timeline.png), where the agents' posts and the articles they share take turns; the article tab lists the articles by day. [Write a post](prototype/shots/pc-feed-compose.png) from the header. Scroll the [list and article](prototype/shots/pc-feed.jpg) independently. On phones push the [article](prototype/shots/phone-feed-article.png) over the [list](prototype/shots/phone-feed-list.png). Keep notes and underlines when returning. Use only photos belonging to the article. |
| Later Scenarios | Open the same [catalog](prototype/shots/pc-scenarios.png) from Me on desktop, or from chat. The [detail](prototype/shots/pc-scenario-detail.png) shows example output, inputs, steps, a recommended agent and why. Choose an agent to start in a conversation. Reopen it from run history. |
| Later Studio | Start [personal authoring](https://github.com/lina-system/lina/issues/897) with a sentence or a copy. [Mode A](prototype/shots/pc-studio-a.png) appends each answer, highlights changed steps and keeps the run condition separate. Modes B and C compare layouts. Keep text areas fixed in width and height during editing. Testing, saving a personal copy and requesting review are distinct actions. |
| M6 Timeline | Present [World](https://github.com/lina-system/lina/issues/338) as a continuous stream of posts, quoted posts and replies on [desktop](prototype/shots/pc-timeline.png) and [phone](prototype/shots/phone-timeline.png). Follow a quote to the source. Keep this stream separate from personal Feed. |
| Settings and Nodes | The [profile menu](../../apps/.agents/skills/verify-lina-app/features/settings.md), opened from Me, holds one switch for notifications on every device and the choice of light or dark. Neither has a control outside it. Me shows a green dot while the live connection is open and a dot in the accent colour for unread notices. Until a scheme is chosen the app follows the system. [Settings](prototype/shots/pc-settings.png) keeps a 280 px menu with a search field at the left of a wide window and changes one page at its right. The menu and the page each have their own header; a page's own action or state stands at the end of its header, and a page under another one shows Back and its path. The open item takes the flat highlight, and the devices stand under their own item while one is open. The index, notices, agents and subscription accounts are one centered column of raised cards. The other pages are two columns, which become one when the page is narrow. A phone shows one level at a time: the index with the search, the page, then the value. Search finds a setting by its other names and shows its path and scope. A choice shows its value and what it covers. A change made on a page that lost to another window stays beside the saved value until one of the two is chosen. The notices page holds only this device's notice switch, which claims neither on nor off while its state could not be read. No page chooses a model or shows which one an agent uses: the service side fixes [the models](../core/model-uses.md), the core keeps every saved value, and the former addresses open Settings. A coding tool goes by its own name, never by its model's, and two never share one. It keeps its switch, with or without a saved model, its access and its thinking level, and one of them is the default for new work. The history, the question before an undo and a change that lost say only that a model, its address or a command changed, never the value; a thinking level alone shows its levels. The saved models no run reads, those of the coding tools and the modes and the fallback, raise no warning and put no amount or state beside a tool. Subscription accounts alone shows what is left, in one line per service, without a model name, an account's id or its plan: the lowest limit of the account with the most left, marked as the lowest when it has several, with its own reset. Below it stands one line, by number, for each account that is used up, paused, signed out or unknown, except where the only account would repeat the line above. A used-up account shows when the last of its used-up limits resets. A paused or signed-out account never speaks for its service, an unknown amount says so instead of a number, and a service that only its models tell is out says that it is used up, without a reset. No account is called fine or connected. A gateway that could not be read is a failed read there and in the index, never an empty list. Usage shows its three totals, then one row per use with its share and tokens in the chosen period, every bar on a track of one length, then the agents; calls that failed or reported no tokens are counted beside the tokens. A use groups what the core calls purposes, and one that has no group counts as `기타`, so the rows add up to the total. Show connections and the model gateway by name and status. [Nodes](prototype/shots/pc-nodes.png) is one list of the work nodes, each with its state: its room, what keeps it from taking work, and the tools that fail. A row says once that its node is disconnected, in its line, and a narrow line breaks only between two facts. A wide window adds three totals beside the list, level with its title. Running tasks out of the limit and the assignment stand on the node's own page. A [node's page](prototype/shots/pc-node.png) opens beside the menu's device list, where its row takes the flat highlight, or over the list on a phone. Show scope and effective state. Return to the referring task. Connecting an account grants no approval for another action. |

The prototype uses local fixtures. The M4 switch changes navigation only. Port screens against available APIs and keep unsupported actions out of release builds. Never fill a missing service response with a prototype answer.

### Share, comments and references

[ItemActions, ShareSheet and ReferenceCard](../../apps/web/src/ui/canon/item-actions.tsx) share [styles](../../apps/web/src/ui/canon/canon.css). Use at most four controls per item row in this order. Reply opens the item's thread, React changes the reaction, Share opens destinations and More holds secondary actions. Version selectors choose a revision and do not count as actions. A message in a conversation carries its reply as a word beside its time, at the time's size and muted. On desktop it shows fully while the message is under the pointer or holds focus. Choosing it puts the quoted first line above the field until the message is sent or the line is removed.

- A comment stays on its item. An `@` mention invites the named agent into that thread. Keep private conversation drafts separate.
- Open the [desktop popover](prototype/shots/pc-feed-share.png) by the Share button. A phone pushes the [share page](prototype/shots/phone-share-page.png) at `<item>/share`. Show a one-line title and source preview above agent faces in recent conversation order. Copy link, Save to Desk and Add to To-dos use the same item address and return to the item. Escape or an outside click dismisses the popover, and Back or the edge drag the page, without sending. Sharing with an agent replaces the page with that conversation, so Back returns to the item.
- Selecting an agent adds a [reference card](prototype/shots/pc-talk-ref.png) with source, title, first line and optional thumbnail. Keep the displayed excerpt separate from the return address. Opening the card rechecks access and restores the reading position with a brief highlight.

### Resize and return

At 900 CSS px or less, use the [phone stack](../../apps/web/src/ui/canon/phone-stack.ts). Menu, list, detail, replies, pickers, share and the profile menu each push from the right over 260 ms and cover the screen. Nothing rises from below. History holds the hierarchy, not the visit order. A page's ancestors sit below it. A sibling replaces the current entry without a slide: another agent, another top-level menu item, another item of the same list or another goal. Home is the root. Conversations, goal conversations and the menu page sit directly under it, and the menu's destinations sit under the menu page. Back and the edge drag go one level up: from a conversation to home in one step, from a menu destination to the menu and from a detail to its list. The top-left corner holds one button: the menu on home, Back on every screen below it, so no screen shows both. The menu page enters from the left and leaves to the left; its destinations enter from the right. A direct link rebuilds its ancestors, and visits made at a desktop width or in another window never stack up behind a phone screen. Save horizontal and vertical scroll offsets per region and visit. Restore them after mounting the destination. Keep focus with the original control and preserve the draft when a message arrives.

The [old phone overlay](prototype/shots/before-phone-goals.png) left the URL on the underlying visit. Back skipped that visit. Each [goal list](prototype/shots/phone-goals.png), [goal conversation](prototype/shots/phone-goal-thread.png), connection view and ordinary chat now has its own route. Use one active screen with a single scroll owner. Return to the same filter and reading position. Home has no Back; reach the menu from home. Keep the desktop fold preference out of the phone stack. Respect safe areas on all sides and follow the visual viewport while the keyboard is open. Preserve zoom and the active draft across the 900 px boundary. Compare the [clipped Desk row](prototype/shots/before-phone-desk.png) with the [two-line file row](prototype/shots/phone-desk.png), which keeps the date and all five sort choices in view.

A rightward drag starting within 32 px of the left edge follows the same corner: on home it pulls the menu in from the left, elsewhere it reveals the previous page from a 30% left offset. A leftward swipe anywhere on the menu page returns home. Commit at 40% of the width or a release speed above 0.45 px/ms. At 390 px a slow drag commits at 156 px. Cancel vertical gestures and short, slow drags. Respect reduced motion. Preserve [browser history](../../apps/.agents/skills/verify-lina-app/features/phone-nav.md) and [chat sidebar behavior](../../apps/.agents/skills/verify-lina-app/features/sidebar.md) across resizes.

## M2 through M4 paths for [#887](https://github.com/lina-system/lina/issues/887)

The [router](../../apps/web/src/router.ts), [shell](../../apps/web/src/app.tsx) and [feature recipes](../../apps/.agents/skills/verify-lina-app/features/README.md) describe the full web client. Read `working` as an implemented client path, `simulated` as a client screen that draws fixtures and has no server route behind it, `prototype-only` as an interaction in the prototype alone and `missing` as an absent client path or guarantee. A simulated path does not pass a release check. Only a candidate run can establish live delivery. The release menu above is the target.

In the return column, **chat** means close the desktop side panel with Close or Escape, or dismiss the phone sheet with Close, a drag or Back. Side Back moves up one detail. Preserve the agent, unsent text, picture or quote and reading position. **List** means close the desktop detail or dismiss the phone detail to reveal the selected row and list scroll. **Back** means browser Back on desktop and one level up on phone. An explicit card or message link takes precedence over a saved reading position.

| Action / intent | Original entry -> New entry | Underlying object & return path | Status |
|---|---|---|---|
| Go home from any desktop screen | The LINA symbol or Home in the icon menu | From another tab, the screen last open on Home. On Home itself, its first screen. The screen left behind is not kept for Back. The symbol is not a menu: a message starts in its conversation and a to-do in the to-do list. | working |
| Find an agent, message, goal or request | Chat list search -> [Search](../../apps/web/src/screens/chat-list.tsx) or Command/Control+K, then a result | Agent and message, item ID or keeper and card. Escape cancels over the current screen. Back from the hit returns to the caller. | working |
| Start, follow up or switch agents | Agent link `#/agents/A` -> Conversations, `#/talk/A` | [One agent conversation](../../apps/web/src/screens/talk.tsx). Reselect the row or use Back. Keep the draft and top message in this client session. Jump to latest resumes following replies. | working |
| Continue a goal conversation | [Goal list](../../apps/web/src/screens/goal-list.tsx) beside the menu or `#/threads` on a phone -> [goal thread](../../apps/web/src/screens/goal-thread.tsx) at `#/threads/A/G` | Check the agent, item and conversation. Keep the draft with those three IDs. Rename the goal from the header's title. Follow the header's progress button to the plan and the result, go back to the filtered list or use the keeper’s ordinary chat link. | working |
| Attach or quote before sending | Write field -> picture picker, paste, drop, `@` file or link picker, or [source picker](../../apps/web/src/screens/talk-quote.tsx) | [Composer](../../apps/web/src/screens/talk-field.tsx) parts belong to the draft. Escape cancels a picker. Remove a chip or cancel the quote to recover prior input. Return via chat. | working |
| Check a quoted source [#812](https://github.com/lina-system/lina/issues/812) | Composer source list -> choose and preview the title, origin and excerpt | Keep the prior draft behind the quote. Remove the source or cancel to restore the draft. If access changes, choose another source. | working |
| Interrupt, queue or retry | Active reply -> Stop, send after this turn, or Retry on the unsent turn | Same agent and pending turn. Stay in chat. Reconcile an uncertain send before repeating it. | working |
| Inspect an agent or its activity | Chat header or status line -> `#/talk/A/me` or `#/talk/A/activity`, then goal | Agent, active turn and goal IDs. Side Back restores the parent. Close returns to chat. The status line is separate from messages. | working |
| Review agent settings and experiments | Agent panel -> its settings or its notes, then an entry. Settings -> Agents -> the same settings at `#/settings/agent/A` | Save agent fields or choose change by talking. Inspect preferences and [entry history](../../apps/.agents/skills/verify-lina-app/features/notebook.md). Drop or reopen prepares text for review in chat. Sending is separate. | working |
| Manage recurring work | Agent page -> its recurring work at `#/talk/A/automations` -> [automation detail](../../apps/web/src/screens/agent-work.tsx), pause, resume or run once | Same schedule, next run and prior fires. Side Back returns to the list, then to the agent. Close returns to chat. | working |
| Read a report or an earlier revision | Report card or page link -> [report panel](../../apps/.agents/skills/verify-lina-app/features/reports.md), `#/reports/R?v=N` | Report ID and version. Change text size, expand a fold, pick a revision or return to latest. Back to the referring page or close to chat. | working |
| Add, group or finish work | Former Today, Due, Running or Done lists -> [To-dos](../../apps/web/src/screens/todo-list.tsx) `#/todos`, quick add, date or goal groups, checkbox and finished fold | Item and due date. Stay in the list. A refused add returns the input unless a newer draft occupies the form. | working |
| Inspect preparation or check evidence together | To-do row -> expand, open the prepared file or select evidence rows and check together | Selected item IDs and linked file or run. Back to the list. Opening a file leaves the decision pending. | working |
| Answer a question | Chat card, waiting bar or To-dos -> original question and options | Question ID. Submit one answer and read its outcome in chat or list. A reply grants no approval. | working |
| Approve or refuse | Waiting request -> expanded approval or docked approval card | Protected request ID. Decide explicitly on its card. Return to chat or list with the recorded outcome. | working |
| Inspect, rename or follow a goal | `#/goals/G`, card title or `#/todos?detail=G` -> [shared detail](../../apps/.agents/skills/verify-lina-app/features/item-detail.md), title, then its five tabs | Goal and child IDs. Enter saves the title, Escape cancels. Follow the keeper to chat or close to the selected list row. | working |
| Inspect execution and results | Goal step or a row under workers -> worker activity, branch, available preview, run files or result | Run ID and path `#/runs/R/path`. Back to the same task and evidence. Reading a result never starts a run. | working |
| Open a goal conversation | Phone home or desktop goal row -> `#goal/1`, then progress, parent or file | One local history per goal. A parent or child goal replaces the visit. Back returns from a file to the goal and from the goal to home on a phone. | prototype-only [#1561](https://github.com/lina-system/lina/issues/1561) |
| Direct one message | Goal card or composer goal picker -> selected target above the field | Goal ID and [explicit source selection](https://github.com/lina-system/lina/issues/813). Cancel to resume ordinary chat. Verify the next run separately under [#793](https://github.com/lina-system/lina/issues/793). | working |
| Open and edit a saved tool [#25](https://github.com/lina-system/lina/issues/25) | Chat tool card, goal tools or Desk -> [same view](../../apps/web/src/views/view-route.tsx) `#/views/V`, select, add or edit data and notes. A window gives it one bar: place, name, size, sharing and Close | View ID and source revision. Close to the Desk, or Back to chat, goal or Desk. [Form drafts](../../apps/web/src/views/view.tsx) belong to the view and input. Reopen saved data without rerunning the goal. | working |
| Reopen a pinned tool from search | Desk tool -> personal shortcuts and tool search | Resolve the same permitted view and source. Back must preserve the caller and unsaved inputs. | missing [#836](https://github.com/lina-system/lina/issues/836) |
| Browse files [#36](https://github.com/lina-system/lina/issues/36) | Files or result link -> [Desk](../../apps/web/src/screens/desk.tsx) `#/desk`, recent cards, Inbox, areas, folders and column headers | Repository and path `#/desk/repo/path`. A deep link opens ancestors. Close preview to the list. Keep expanded folders while mounted. | working |
| Preview or download | File row, recent card or conversation file card -> [file detail](../../apps/web/src/screens/desk-file.tsx), preview, download or retry | Same path and access scope. Close to list or chat. Refresh an expired address. Stop on denial. | working |
| Edit, upload or accept [#37](https://github.com/lina-system/lina/issues/37) | File detail -> [version panel](../../apps/web/src/screens/desk-versions.tsx), Edit text, replace binary, Save, Cancel or accept draft | Path and current revision. On conflict keep the edit beside the latest content. Save a new revision or cancel to the preview. | working |
| Compare and restore | File detail -> a version button, inspect the text diff or download, restore | Repository, path and commit. Restore creates a new head. Close the compare to return to the preview; every version keeps its button. | working |
| Resume a file edit after leaving the editor | Open editor -> another screen -> reopen file | The editor holds local state. Restoring an unsaved replacement and selected historical revision after unmount remains a release check. | missing [#887](https://github.com/lina-system/lina/issues/887) |
| Find a file and its context [#38](https://github.com/lina-system/lina/issues/38) | [Desk search](../../apps/web/src/screens/desk-search.tsx) by name or content -> file, draft or final mark, goal, to-do, run or citing Brain page | Disambiguate by repository and path. Follow the original file from a result. Back to the selected result or list. | working |
| Trace a finished goal to its evidence | Goal card or `#/goals/G` -> [finish report](../../apps/web/src/screens/goal-tabs.tsx): the expected line and the result under progress, the tasks by who checked them with their files under evidence, the decisions under questions and approvals | Goal and task IDs. Back returns to the report. Close returns to chat or the list. | working |
| Trace an answer to its source | Document answer -> source line | Reopen the cited passage and return to the answer. Recheck access on every open. | missing [#162](https://github.com/lina-system/lina/issues/162) |
| Read or clear notifications | Bell -> Me's profile menu, Notices, which marks them read. [Push](../../apps/.agents/skills/verify-lina-app/features/notifications-push.md), switched on in Settings under notices -> linked destination | Notice and target IDs. Go back to the menu or dismiss it in place, or open the named chat card. Back follows available history. | working |
| Change defaults, rules or device settings | Former Status -> [Settings](../../apps/web/src/screens/settings.tsx) `#/settings`, then a page: notices, agents, subscription accounts (what is left), usage, connections, devices, history or advanced (rules, the default coding tool, access and versions) | Scope and settings revision. Confirm or cancel a rollback in its own row. Back to the referring screen. Forgetting this device ends its access. | working |
| Check or join a node | Device list -> [Nodes](../../apps/.agents/skills/verify-lina-app/features/nodes.md) `#/nodes`, inspect tools or name a node, copy the join command and check connection status | Machine and connection state. Cancel to the node list. Back returns to the caller. | working |
| Install and navigate by touch | Browser install or Share menu -> [Home Screen](../../apps/.agents/skills/verify-lina-app/features/install.md), root menu and pushed screen | The system Back gesture or Back goes one level up in [the tab's history](../../apps/web/src/router.ts) and restores region offsets. A browser tab uses its own gesture. | working |
| Pin or unpin a file | [Prototype Desk](prototype/view-desk.js) file detail -> pin toggle -> pin card | Same file in the table and pinned section. Return to the folder on either layout. The app shows recent files instead. | prototype-only [#887](https://github.com/lina-system/lina/issues/887) |
| Share or discuss an item | Item actions -> Reply, React, Share or More, then recent agent, copy, save or add to To-dos | File or item address and thread. Mentions stay in the thread. Dismiss the popover or sheet without sending. Follow a reference back to its position. | prototype-only [#1226](https://github.com/lina-system/lina/issues/1226) for shared actions |
| Read and annotate personal news | Feed -> [the feed](../../apps/web/src/screens/feed.tsx) at `#/feed`, an article at `#/feed/a/ID`, underline, note, discuss and follow reference | Article, filters, selection, notes and independent list and article positions. Close the desktop article or pop the phone visit. | simulated [#807](https://github.com/lina-system/lina/issues/807) |
| Follow a World post | Feed -> its timeline view at `#/feed`, which draws posts with their quotes and replies. A page for one post exists in the prototype at `#world/0` | Post and thread. Back restores stream position independently of Feed. | simulated [#338](https://github.com/lina-system/lina/issues/338) |
| Try a scenario once | Me -> [catalog](../../apps/web/src/screens/scenarios.tsx) at `#/scenarios`, which stays empty in the app until the catalog service exists. Inspecting inputs, choosing an agent and reopening history work in the prototype at `#scenario/0` | Scenario and chosen chat. Cancel to query or draft without saving or scheduling. | missing [#852](https://github.com/lina-system/lina/issues/852) |
| Author a personal scenario | Catalog header -> `#scenario/studio`, generate, revise, test, save or request review | Personal draft, steps and separate run condition. Back to catalog. Testing leaves the schedule unchanged. | prototype-only [#1227](https://github.com/lina-system/lina/issues/1227), [#897](https://github.com/lina-system/lina/issues/897) |

### Round 3 decisions and remaining owners

The owner confirmed the layout in [round 3](https://github.com/lina-system/lina/issues/887). These are design choices. The comparisons below explain the tradeoffs. They supply no first-time user observations.

| Choice | Alternative considered and reason | Decision owner and remaining check |
|---|---|---|
| Tasks -> Conversations -> My Environment -> Me | Desk below the chats made access depend on agent count. On desktop the menu holds Home, Feed, Desk, Search and Settings in that order, with the person at the foot. To-dos open from Home, and Nodes and Scenarios from Me. The place of a dialogue entry ([#2611](https://github.com/lina-system/lina/issues/2611)) is open. | App team checks short windows and phone order as destinations ship. |
| Desk C | A card grid alone hides comparable metadata. Keep pins and recent cards above sortable name, author, date, size and type columns for long folders. | App team checks file pinning and edit recovery. Recent cards are automatic. |
| Feed A | Replacing the entire desktop list loses the reading context. Two panes retain it. A phone push gives the article full width. | Feed team owns M4 source, filters and return evidence under #807. |
| Threads-style Timeline | A mixed news list would conflate recommendations and agent posts. Avatar lines, inline quotes and replies preserve post context. | World team owns M6 under #338. |
| Scenario rows, detail and Studio A | A mandatory form delays a one-time start. Show an example and agent choice first. A keeps revisions next to replies. B's list and C's split separate edits from the request or need more width. | Scenario team owns later catalog and authoring. Ordinary chat stays available. |
| Share sheet and four actions | Repeated conversation shortcuts crowded rows. Use zero on lists and one start action only in scenario detail. Recent agents help repeat sharing. A lead line distinguishes similar titles better than a compact card. | Core and app teams own item addresses and threads under #1226. |
| Horizontal phone visits | A drop-down obscures the way back. A half-width drag costs extra reach. Use 40% or a flick above 0.45 px/ms. Share and menus are pushed pages too, so no bottom sheet remains. | App team owns the difference from [current detail sheets](../../apps/.agents/skills/verify-lina-app/features/phone-nav.md). Preserve shared detail under [#68](https://github.com/lina-system/lina/issues/68) during review. |
| First alpha feedback ([#2156](https://github.com/lina-system/lina/issues/2156)) | A desktop opened on Desk and a phone on a menu that listed agents a second time beside a separate goal list reached only by a phone button; one home list on both layouts removes the difference. Pin and close duplicated the menu's fold. Faces in the menu repeated the face filter above the goal list. Visit-order Back replayed each agent visited, even at a desktop width. A reply arrow under every message outweighed the message, and sheets from below hid the way back. | Owner decided the five changes above. App team ports them under #2156. |
| Explicit, single-message goal choice | A sticky destination can redirect an unrelated follow-up. Compare card selection with the field picker using two open goals and a pending question. Keep the conversation centered under [#667](https://github.com/lina-system/lina/issues/667). | Product owner retains the holds on [#795](https://github.com/lina-system/lina/issues/795) and [#800](https://github.com/lina-system/lina/issues/800). This review authorizes no change to targeting. |

The [automated journey](../../apps/web/tests/m4-navigation-journey.spec.ts) starts at Conversations. Choose Pesk, compose a long Korean draft, attach a picture, scroll up, switch to Quenna, open To-dos, narrow the window and expand T16. Check the prepared PDF link. Back returns to Quenna. Open and dismiss the panel by touch. Back returns to Pesk. Widen the window, open the panel and press Escape. Compare the active agent, draft, picture and first visible row with its offset at both widths. The baseline returned to a different card. Treat that as a lost reading position. The two Back actions are deliberate returns. The script cannot measure hesitation or mistaken first choices.

For the independent [exit review](#m4-exit-review), record the first choice, steps, unplanned returns, wrong destinations, lost input and blockers for each alternative. Include many results and messages across midnight. Keep preference votes separate from failures. The milestone owner must resolve critical gaps before sign-off, including missing M4 Feed and any lost edits. Later scope and the [unified to-do redesign](https://github.com/lina-system/lina/issues/384) stay separate.

## Shared design tokens

### App adoption

Edit [tokens.json](tokens.json) for shared values. Run `npm run tokens` in `apps/`. The [generator](../../apps/scripts/design-tokens.mjs) maps JSON roles into the [app stylesheet](../../apps/web/src/design/tokens.css) and writes an identical [prototype stylesheet](prototype/tokens.css). The prototype uses `layoutTrial.nav-width` through `--nav-width`. Existing app screens retain their current widths until each screen moves. The app stylesheet owns dark colors. The shared type tokens define the Korean and Latin font stack.

The app serves Pretendard Variable 1.3.9 from its own origin. It loads only the subsets used on the page and caches them for offline use. Use 400 for regular text, 500 for the rows of the goal list and the unselected choices of a Desk tool, 600 for emphasis and headings, and 700 for the title in a pane's header and a Desk tool's headings. Numbers use tabular figures. At 900 CSS px or less the phone scale applies.

| Role | Desktop size / line height (px) | Phone size / line height (px) | Letter spacing |
| --- | --- | --- | --- |
| `--t-meta` times, replies and counts | 12 / 16 | 13 / 18 | 0 |
| `--t-sub` previews, sender names and secondary text | 13 / 18 | 14 / 20 | 0 |
| `--t-label` list titles, menus and buttons | 14 / 20 | 15 / 21 | −0.01em |
| `--t-body` messages, reports and fields | 15 / 24 | 16 / 26 | −0.01em |
| `--t-title` page headings | 17 / 22 | 18 / 24 | −0.02em |

Phone fields use at least 16 px so focus does not zoom the page. Keep 44 px touch targets and visible keyboard focus: a ring outside the control with the page color as its inner edge, drawn inside for full-width rows that sit in clipping lists. Use `--separator` for decoration, `--field-line` for field edges and `--ring` for focus. `--on-accent` follows the accent and is dark on the dark scheme's light accent, so white words on a red or agent fill take `--on-fill`. Use text shades for red and orange state words. Pair color with a visible mark and accessible state. Keep [literal exceptions](../../apps/web/src/design/value-exceptions.json) specific to a file, value, count and reason.

## Proof

[Build the demo](prototype/README.md#build-and-serve) and run [the prototype browser tests](../../apps/web/tests/prototype.spec.ts) using the [check instructions](prototype/README.md#check-a-change). The tests open the standalone document, reject external requests, check the one-message target and thread draft, navigate from a filtered phone list and cross the phone breakpoint. Review input with an actual on-screen keyboard separately.

Run the following in `apps/` with dependencies installed.

```sh
npm run check:design
npm run typecheck
npm run check:personal
npx vitest run src/ui/canon/canon.test.tsx --maxWorkers=2
```

The design check compares generated values and both stylesheets, checks app color and font use and renders both prototype layouts. Count each base route once per layout. Allow no conversation buttons on lists, at most one per detail and at most five in total. The checker also exercises overlays, preview types, PDF and page hashes, photo reuse, prohibited phrases, mentions, Studio edits and swipe thresholds. The required Lint job runs the token and prototype checks even for a documentation-only pull request.

For each screen port, compare the canonical and running app captures side by side at 1280 and 390 CSS px. Verify the same action and return path on real client data before release.

### State follows evidence

| State | What the person sees and can do |
|---|---|
| Input | Keep the current draft, its destination, and any field error next to the affected value. Cancel without sending. |
| Loading | One progress indicator while the request is outstanding. Keep the last good result visible on refresh and show its age. |
| Empty | A successful response with no matches offers a change of filter or a valid first action. |
| Access denied | On a denial or revocation, remove protected content and stop the action. Offer only a permitted way to restore access. |
| Disconnected or stale | Keep a local draft. Show the last confirmed state. If another window changed the record, compare versions before writing. |
| Stopped or partly complete | Identify the saved work and the unfinished step. Resume only what remains. |
| Error or retry | Preserve valid input on failure. If a send may have succeeded, reconcile the original request before retrying. Never redirect it to another goal. |
| Complete | Show verified task counts, a saved revision, or a confirmed service result. An acknowledgement or an external handoff proves only that step. |

Use the [app's state words](../../apps/.agents/skills/verify-lina-app/features/README.md#screen-state-words). Label controls by their effects. Avoid decorative badges and extra instructions that compensate for an ambiguous control.

## M4 exit review

The [M4 exit review](https://github.com/lina-system/lina/issues/893) requires the [M2 through M4 web journeys](https://github.com/lina-system/lina/issues/1) on the same candidate. Compare a clean install with a direct upgrade from `v0.0.1-alpha.1.1`. Cover the features committed to those milestones and the entry points present in the build. Record missing required paths as blockers. Track later design trials separately. Native apps, M6 World Timeline, the later unified to-do redesign, and Later Scenarios (including the dedicated Scenarios tab and personal scenario authoring) are outside the M4 shipping scope. Do not add a screen for a backend-only capability.

| Start without a deep link | Complete the task | Check the neighboring path |
|---|---|---|
| Find a conversation and a quoted source | Compose a Korean draft with an attachment and quote. Answer another agent's question and return. Verify the original draft, destination, and reading position. | Check an explicit approval separately. Cancel a quote and return to the latest message. |
| Open To-dos and inspect a goal | Direct one change to that goal, interrupt the response, and retry. Verify one effect on the next result. | Check another goal, a waiting approval, and the next ordinary message for unintended changes. |
| Find a result in the Desk | Reopen the same version from chat and the goal. Reuse its tool with new data. | Reenter through search. Verify the original data and access scope stayed intact. |
| Open Feed and find a recommendation | Inspect the source, discuss it, and return to the same card. Trace an explicit goal change through the Desk. | Reuse [the two live public sources and recovery evidence](https://github.com/lina-system/lina/issues/824) only for the same build and conditions. Check access withdrawal, filters, and scroll restoration. Separate live collection from controlled cases. |
| Find a correction and its source | Use it in later work and check the new result against the source. | Withdraw access and check another agent's search, quotation, and results for leaks. |
| Find the applicable setting | Check the scope and effective value. Where supported, change a reversible setting in a test environment and undo it. | Try read-only access, a failed save, and a concurrent change. Return to the prior task. |

1. **Observe discovery.** For each [required journey](https://github.com/lina-system/lina/issues/892), define the initial state, expected outcome, and forbidden effects. Give a first-time reviewer the task without naming the menu. Record the first choice, hesitation, wrong turns, recovery, steps, and outcome. Distinguish user observation, expert review, and automation.
2. **Measure the candidate.** Record the build commit, browser, viewport, zoom, theme, input method, data source, and exact actions. Capture each step and its accessibility tree. Compare requests, stored results, and server records with the screen. Include computed values and target dimensions for visual findings. Redact identifying data.
3. **Track and fix.** Link each defect to a reproducible issue with expected and observed behavior, severity, owner, and before evidence. Wrong recipients, data exposure, bypassed approval, duplicate effects, lost work, broken return paths, failed tasks, and violations of accessibility or shared design rules block exit. Log preferences separately. Fix the shared cause where applicable.
4. **Repeat.** After the fix, rerun the same steps with the same data and conditions. Run the adjacent path in the table and check shared components on another screen and at the other width. Keep one row per finding with the original evidence, issue, fix, retest, and remaining risk. Reopen any failure. A skipped path never counts as a pass.
5. **Decide.** The app team reruns all required tasks on the final candidate. The integration reviewer independently checks the same final candidate, even if the first pass found no defects. Require zero blockers, zero unverified required tasks, and decisions on all choices affecting those tasks. Recheck affected paths after any candidate change. For each optional improvement, record the risk, owner, rationale, follow-up issue, and review date.

The release team links the completed review and live feed evidence in the Memory (M4) epic's row of the `## Epics` table in the notes of the alpha that ships it under the [release rules](../development/versioning.md#what-the-release-workflow-checks). Keep the M2 and M3 evidence and restore tests. Only then can the epic's owner close it. The release owner retains the tag decision.

### Repeatable checks

From the repository root, check the documentation links and the app's verification map.

```sh
python3 scripts/ci/check_arch_doc_links.py
node apps/.agents/skills/verify-lina-app/scripts/verify.mjs map
```

For a screen change, follow the [browser verification procedure](../../apps/.agents/skills/verify-lina-app/SKILL.md) from `apps/`. Update each affected recipe and driver. Run the synthetic journeys at 1280 and 390 CSS px and keep the step logs, screenshots, and accessibility snapshots. Exercise missing steps directly on the candidate with approved test data. A synthetic screen cannot establish delivery, persistence, or a live source.

Complete each journey at 1280 and 390 CSS px. Check Chromium and WebKit in light and dark modes. Record which checks used devices or emulation. With a detail open, resize through 1440, 1280, 1024, 901, 900, 899, 390, and 320 px and back. Check both sides of any additional transition.

Test 200% zoom, long Korean names, IME composition, the on-screen keyboard, safe areas, reduced motion, and reduced transparency. Tables may scroll within their own region. The page and primary actions must fit. Test Tab, Shift+Tab, Escape, and touch. With a screen reader, verify names, state changes, and reading order. Keep focus inside a modal, close the top layer first, and return focus to its opener or the nearest surviving control.

Use the [contrast helper](../../apps/.agents/skills/verify-lina-app/scripts/contrast.mjs) on rendered colors after compositing. Require 4.5:1 for ordinary text, including placeholders, and 3:1 for large text, meaningful control edges, and focus against adjacent surfaces. Large means at least 24 px or 18.66 px at weight 700 or above. Check the focus ring visually for clipping and use a contrasting inner edge on filled controls. Check text over images or glass directly when the helper cannot judge it.

Check the reference pairs before testing the rendered screens. This command uses the same unrounded contrast calculation as the app's verification tools.

```sh
node --input-type=module <<'NODE'
import { readFileSync } from 'node:fs';
import { ratio, NORMAL, LARGE } from './app/.agents/skills/verify-lina-app/scripts/contrast.mjs';
const { light } = JSON.parse(readFileSync('docs/design/tokens.json', 'utf8'));
const rgb = name => light[name].match(/^#([a-f0-9]{2})([a-f0-9]{2})([a-f0-9]{2})$/i).slice(1).map(n => parseInt(n, 16));
const panels = ['surface', 'canvas', 'raised', 'subtle', 'note', 'accent-soft', 'hover-bg'];
function check(names, backgrounds, minimum) {
  for (const name of names) for (const bg of backgrounds) {
    const value = ratio(rgb(name), rgb(bg));
    if (!(value >= minimum)) throw Error(`${name} on ${bg} has contrast ${value}`);
  }
}
check(['text', 'muted', 'accent'], panels, NORMAL);
check(['placeholder'], ['surface', 'raised'], NORMAL);
check(['on-accent'], ['accent', 'accent-fill'], NORMAL);
check(['error-text'], ['error-bg', 'surface'], NORMAL);
check(['field-line', 'ring'], [...panels, 'error-bg'], LARGE);
NODE
```
