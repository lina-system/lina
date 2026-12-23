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
- The message the worker reads carries `navigate`, the app's address of what it is about, relative to the app's scope: `#/talk/<agent>?card=<id>` for a to-do's or a goal's card, `#/talk/<agent>/reports/<id>` for a report, and `#/todos?at=first` for a push with no item of its own. The worker resolves it against its scope into the absolute address and gives it to the notification (`navigate`, and in its data), so a browser that opens the notification itself lands at the same place.
- Loaded at `#/talk/<agent>?card=<id>`, the app shows that agent's chat with the card scrolled into view and marked, and the write field editable; on a wide window the field has the focus. This holds for an item the open app has not loaded in its lists.
- Loaded at `#/talk?card=<id>` (a notice the page showed itself, or a message with no address), the app finds the chat that holds the card, reading the item when its lists do not hold it, and replaces the address with `#/talk/<agent>?card=<id>`. It never opens the front agent's chat instead, unless no chat holds the item.
- Loaded at `#/todos?at=first`, the list of what waits starts at its top with its first row focused, and the address becomes `#/todos`.
- With the app already open, tapping a notice moves that window to the notice's address.
- A floor approval card is never answered by a reply typed to its notice or by chat text: the notice opens the card, and only `승인` or `거절` on the card ends it. Words sent to it are refused (`400 not_an_option`); a reply to a to-do that has closed meanwhile is refused (`409 not_open`).

## Sub-features

- `notice-card` opens the chat of the card's agent at the card, with the field ready.
- `notice-unloaded` opens the right chat for an item the app has not loaded.
- `notice-first-row` opens the list of what waits at its first row.
- `notice-floor` keeps a floor approval card answerable only on the card.

## How to get to it (user POV)

- Tap a LINA notification on the lock screen, in the notification center or in the browser's notification list.
- Choose a row in the profile menu's `알림` list: it closes the menu, marks the notice read and opens the same address by link, so Enter and a tap both work and Back returns to the previous screen. A notice with no item stays text. An item the core no longer shows says `삭제됐거나 볼 수 없는 항목` and leaves the chat list.
- Open the address of a notice in the browser (the same address the notification carries).

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The drive loads the addresses directly; a real push needs a device and a core with a push key, which a disposable instance has not.

- **Card from the core's address.** Load `/app/?source=synthetic&cards=demo#/talk/ag-1?card=G7`. Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive notifications-push`. The address stays `#/talk/ag-1?card=G7`, the card `G7` is in view with `is-marked`, and the write field is editable (focused at 1280).
- **Card alone.** Load `/app/?source=synthetic&cards=demo#/talk?card=G7`. The address becomes `#/talk/ag-1?card=G7` and the card is marked as above.
- **First row.** Load `/app/?source=synthetic#/todos?at=first`. The address becomes `#/todos` and the first row's button has the focus.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/notifications-push/notifications-push-1280.png` and `-390.png`, with the step log in the matching `.json`.

## Gotchas

- An item the app has not loaded cannot be staged on the synthetic scene from the address bar; `src/notice-open.test.tsx` holds that case with a source that leaves the item out of its lists.
- The focus of the write field is checked only on a wide window: a phone does not move the focus, so its keyboard does not cover the card.
- Whether `notificationclick` fires on the owner's iPhone is a device run (lina#6), not a drive.

## Not goals

- No reply from a web notification: the web app opens the chat, where the person answers.
- No notification actions (an option as a button) on the web: they belong to the native apps.
