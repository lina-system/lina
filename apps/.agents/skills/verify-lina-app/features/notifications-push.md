# Notifications open where they point

A pushed notice opens the app at what it is about (lina#33): the character's chat, scrolled to the card the notice is about, with the write field ready. A notice with no item of its own, such as the digest at a set time, opens the list of what waits on the person at its first row. The push itself says nothing of its item (lina#2146): the service worker reads the words and the address from the core with the app's session and puts them in the notice, so the page opens the address when it loads, whether or not the worker saw the tap.

## Platforms

- `web`: shipped. The web app cannot reply from a notification; it opens the chat at the card.
- `mac`: planned (a reply typed in the notification answers the card's open to-do).
- `iphone`: planned (a reply typed in the notification answers the card's open to-do).

## Intended behavior

- A push carries only a version and a random id, the same for every kind. The worker reads the message with `GET /api/lina/push/messages/{id}`. The app keeps the worker a copy of its session token in the `lina-session` cache. It removes it when the device is forgotten or the core refuses the session, and shares it again, and saves the device's subscription again, once a token is entered.
- When the worker cannot read the message (offline, locked before its storage opens, signed out, removed, or the item no longer waits), the notice is titled `LINA`, says `결정 필요` and opens `#/todos?at=first`. A worker from before lina#2146 shows the same notice for every push.
- When the core refuses the session the device holds (`401`), the worker removes its copy of the token and ends the push subscription.
- When the core saves a subscription it did not know, the app closes every LINA notification on the device, also of items that still wait: no later push can name them. The items stay in the list of what waits.
- The message the worker reads carries `navigate`, the app's address of what it is about, relative to the app's scope: `#/talk/<agent>?card=<id>` for a to-do's or a goal's card, `#/talk/<agent>/reports/<id>` for a report, and `#/todos?at=first` for a push with no item of its own. The worker resolves it against its scope into the absolute address and gives it to the notification (`navigate`, and in its data), so a browser that opens the notification itself lands at the same place.
- Loaded at `#/talk/<agent>?card=<id>`, the app shows that agent's chat with the card scrolled into view and marked, and the write field editable; on a wide window the field has the focus. This holds for an item the open app has not loaded in its lists.
- Loaded at `#/talk?card=<id>` (a row of the notice list, or a message with no address), the app finds the chat that holds the card, reading the item when its lists do not hold it, and replaces the address with `#/talk/<agent>?card=<id>`. It never opens the front agent's chat instead, unless no chat holds the item.
- Loaded at `#/todos?at=first`, the list of what waits starts at its top with its first row focused, and the address becomes `#/todos`.
- With the app already open, tapping a notice moves that window to the notice's address.
- The core is the only sender (lina#177). An open page raises no notification of its own; a new unread notice only appears in the list and on its dot.
- While the app is open, the installed app's icon shows the core's count of open `now` items (`GET /outgoing/badge`) and no number at zero. A question, an approval or a hand-over counts until it is answered, withdrawn or closed: opening it withdraws its notification but does not lower the number. Any other item counts until it is seen. The app reads it when its data changes, when the core sends notifications, when the event stream connects or resyncs, and after an opened item is marked seen. A browser without the Badging API is not asked and reads nothing.
- While the app is closed, the worker sets the number from the message it reads for a push, and after a push that closes a notice from `GET /outgoing/badge`; zero takes it off. When it cannot read, the number stays. A question answered before any notice of it was sent changes the number only at the next message or when the app opens.
- Showing a report, expanding a row of the to-do list, or opening a listed to-do or goal card in the list's chat panel sends `POST /outgoing/seen` once per opening. A report that has not loaded sends nothing. The core drops the rows of an item whose detail it serves, so the detail screens send nothing; an item opened again is read again. An item that changes while no screen shows it takes its new row from the lists, and is read by itself only when they do not hold it.
- A refused seen call is logged and the screen stays as it is. While the item stays open, the call goes again whenever the app reads the number for one of the first three reasons above.
- A floor approval card is never answered by a reply typed to its notice or by chat text: the notice opens the card, and only `승인` or `거절` on the card ends it. Words sent to it are refused (`400 not_an_option`); a reply to a to-do that has closed meanwhile is refused (`409 not_open`).
- `알림` opens from its row on `나` or from the profile menu. Closing it returns the focus to where it was opened; Back in a list opened from the menu goes to the menu. On a phone, a list opened from the profile page closes to that page with the focus on its Back button.

## Sub-features

- `notice-list` opens the notices from `나` and from the profile menu.
- `notice-card` opens the chat of the card's agent at the card, with the field ready.
- `notice-unloaded` opens the right chat for an item the app has not loaded.
- `notice-first-row` opens the list of what waits at its first row.
- `notice-floor` keeps a floor approval card answerable only on the card.
- `notice-badge` keeps the installed app's icon at the core's count.
- `notice-seen` drops an opened item's waiting rows.

## How to get to it (user POV)

- Tap a LINA notification on the lock screen, in the notification center or in the browser's notification list.
- Choose a row in the profile menu's `알림` list: it closes the menu, marks that notice and every older one read, also those on pages not loaded yet, and opens the same address by link, so Enter and a tap both work and Back returns to the previous screen. A notice with no item stays text. An item the core no longer shows says `삭제됐거나 볼 수 없는 항목` and leaves the chat list.
- Opening the list marks its notices read, and the rows unread at that moment keep their tint and dot while it is open. `안 읽음` holds those rows, older pages included, and any that arrive meanwhile. When more are unread than the first page holds, the older pages that hold them are read before anything is marked; if one of them fails, opening marks nothing, both tabs offer `다시 시도`, and `안 읽음` shows no count. The retry, or scrolling to the end of the list, goes on with the reading and then the marking. Until then only choosing a row or `모두 읽음` marks anything. A retry pressed while such a read is already going reads the page once more if that read fails. A list closed and opened again while this goes on joins it. When another device marks some of the notices before their page is read, `안 읽음` shows no count. `모두 읽음` shows only while a listed notice is still unread in the core: one that arrived with the list open, or one whose marking failed. When it goes, its focus moves to the chosen tab. Once the core confirms a marking the app shows it at once, also with the change stream down: a list opened again then starts with nothing unread but what is newer than the marked notice.
- A finished sentence from the core stands as sent, with the agent's name on the last line. A notice sent as an action and its object starts with the name instead. The last line also carries the item's title or the machine, and the time.
- A count shows only when the list holds every row it counts, so a list with older pages left to read shows no total. When so many notices arrive between two reads that some are on no page the list holds, neither tab counts them; opening the list again brings them in. The unread count can still leave some out when more than 100 arrive while a marking is unanswered. A list that could not be read says so with `다시 시도`, also when it was read as empty before; only a list whose last read succeeded says `없음`.
- When a read succeeds and its `다시 시도` goes, the focus it held moves on: to the first older row that came, or to the chosen tab after the whole list was read. With 200 or more unread and a failure on a later page, `안 읽음` moves it to the tab instead. Focus the person has moved elsewhere stays there.
- Open the address of a notice in the browser (the same address the notification carries).

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The drive loads the addresses directly; a real push needs a device and a core with a push key, which a disposable instance has not.

- **Card from the core's address.** Load `/app/?source=synthetic&cards=demo#/talk/ag-1?card=G7`. Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive notifications-push`. The address stays `#/talk/ag-1?card=G7`, the card `G7` is in view with `is-marked`, and the write field is editable (focused at 1280).
- **Card alone.** Load `/app/?source=synthetic&cards=demo#/talk?card=G7`. The address becomes `#/talk/ag-1?card=G7` and the card is marked as above.
- **First row.** Load `/app/?source=synthetic#/todos?at=first`. The address becomes `#/todos` and the first row's button has the focus.
- **Notice list.** Load `/app/?source=synthetic#/me`, open the profile menu and choose `알림`. The tabs read `전체 3` and `안 읽음 2`, two rows carry the unread dot, and `안 읽음` leaves those two. Go back and choose `알림` again: `안 읽음 0` and no dot, because opening marked them. The first row opens `#/talk/ag-1?card=G1`.
- **From Me.** Load `/app/?source=synthetic#/me` and choose the `알림` row. Escape, or Back on a phone, returns the focus to the row, which then reads `읽지 않음 0`.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/notifications-push/notifications-push-1280.png` and `-390.png`, with the step log in the matching `.json`.

## Gotchas

- An item the app has not loaded cannot be staged on the synthetic scene from the address bar; `web/src/notice-open.test.tsx` holds that case with a source that leaves the item out of its lists.
- The focus of the write field is checked only on a wide window: a phone does not move the focus, so its keyboard does not cover the card.
- Whether `notificationclick` fires on the owner's iPhone is a device run (lina#6), not a drive.
- The number on an installed app's icon, with the app open and closed, is a device run too (lina#6). `web/src/push-sw.test.tsx` holds the calls the page and the worker make.

## Not goals

- No reply from a web notification: the web app opens the chat, where the person answers.
- No notification actions (an option as a button) on the web: they belong to the native apps.
