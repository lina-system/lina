# Activity capture on the device

LINA Helper can collect four streams of activity: finished typed text, app switches and window focus, clicks, and clipboard copies ([lina#50](https://github.com/lina-system/lina/issues/50)). The code is in `app/Sources/HelperCore/Capture*.swift`.

**Not connected yet.** The core's never-capture rules (lina#1969) and its capture writer (lina#1966) are not joined to the Helper. Until they are, `app/Sources/HelperApp/main.swift` passes neither a decision nor a sink, every granted stream reads `not_connected`, and the Helper reads nothing.

## What has to be true before anything is read

1. The root-owned policy file grants the stream. Neither `observe` nor `operate` does.
2. The stream is switched on. Every switch starts off, and [only the owner](#switches-pause-and-state) switches one on, in the menu bar.
3. A policy decision and a sink are connected.
4. macOS already granted the permissions the stream needs. The Helper never asks for one.
5. Capture is not paused, and LINA's own computer use does not hold the input lease. What was copied, typed, clicked or brought forward meanwhile is not collected afterwards. A lease that began and ended between two checks counts too: until the next check, at most half a second later, clicks and app switches are left out.
6. The decision allows the app, then the window title, then the field. It is asked before each of these is read, and again right before the event is handed over.

A missing answer at any step means nothing is collected.

For typed text the title is read again before each look at the field, and a new title is decided before anything else is read. What happens to the burst then:

- **The new title is excluded:** the burst is dropped.
- **The text goes on:** the burst stays open and keeps its first title. This is the case when the title is made from the text, as in a mail's subject field, or shares a word with the last title, as with an "Edited" mark.
- **The text was replaced,** as when a chat shows another conversation: the burst ends under its first title, and what follows belongs to the new one. If input since the last look may have erased the text, it is dropped and counted instead.
- **A title with nothing in common** with the text or the last title stands for another document, so it ends the burst as well. It never cuts a number, and it cuts at most once in 2 seconds.

At the hand-over the decision is asked about the first and the current title, so text typed just before a move to an excluded title is dropped.

| Stream and policy action | macOS permissions | Event |
| --- | --- | --- |
| `capture.typed_text` | Accessibility, Input Monitoring | Finished text, the field's role, name and site, and the app and window it was typed in |
| `capture.app_switches` | None. Window titles and focus changes inside an app need Accessibility | App switch or window focus with app and title |
| `capture.clicks` | Input Monitoring | The app that owns the window the click event names |
| `capture.clipboard` | Paste from Other Apps set to Allow (macOS 15.4 and later) | The copied text and the app in front |

## Switches, pause and state

```sh
lina-helperctl capture.typed_text --json '{"on":false}'
lina-helperctl capture.pause --json '{"for_s":900}'   # without for_s: until resumed
lina-helperctl status                                  # "capture" holds the state of each stream
lina-helperctl permissions --arg open=input_monitoring
```

The menu bar item holds every switch, the pauses and Resume. It appears once the policy grants a stream. Switches and pause are kept in `capture.json` in the Helper's home and survive a restart. If the file cannot be written, a pause or a switch-off still takes effect at once but lasts only until the Helper restarts; the caller gets an error and the menu bar item beeps. A timed pause ends by the Mac's clock, so setting the clock ahead ends it early. "Until resumed" does not depend on the clock. A pause drops the text being typed.

**Who can do what.** Only the owner, in the menu bar item, can switch a stream on or end a pause. Every other local caller the Helper accepts can switch a stream off and pause, also after a restart. Its pause never shortens one that is already set. `capture.resume` and `{"on":true}` are refused with `not_allowed` and the reason. Accepted callers are processes of the same user, or root, signed by the Helper's team; in a development build without a team, any validly signed one.

A stream reads `not_granted`, `off`, `not_connected`, `permission_missing`, `paused`, `driven_by_lina` or `on`. A denied permission leaves its stream off; no other source takes its place.

## Typed text

- **No keys.** The event tap reports that a key went down and whether it was Return without a shortcut, never any other key. The text comes from the field itself, compared with what stood there before typing.
- **Composition.** Text an input method has not committed is left out, and a pause does not end a burst while a syllable is open. A field that reports a composition outside its own text is not read. If an app does not report composition and an input method is selected, its text is read only after the field is left.
- **Bursts** end after 2 seconds without a key, on an app, window or field switch, on a title that stands for other text (see above), and when Return empties the field, as on sending a message.
- **Erased text** is not recorded: a field emptied in any other way than by Return leaves nothing. Return counts only if no other key, shortcut or click is unexplained since the last look. Otherwise the text may have been erased, or its last letters were never seen, so the burst is dropped and counted. The same holds if the field cannot be read again.
- **Typed, not written by the app.** Changes that follow a shortcut or a click are not typed text. After a key, an insertion counts as typed only if it is at most one character longer than the number of keys pressed. Composed text that the key commits comes on top. A terminal's output, a long completion or a recalled message is longer and is left out.
- **Protected fields.** Secure fields and fields whose name is on the lists in `CaptureMask.swift` and `CaptureField.swift` (passwords, codes, tokens, keys, cards, accounts, payment, national ID numbers) are never read. The same holds for one-line fields without a label, for unknown roles and sites, for a browser's own pages and extensions, and while macOS secure input is active. A key press there ends in the event tap: no text, time, count or record. Keys pressed before the app reports the new focus are held in memory for a moment and never handed over.
- A field with more than 100,000 characters is not read.

## Masking and clipboard

Passwords, credentials, and card, account and national ID numbers become `«redacted-secret»` before the hand-over. Names and phone numbers stay. Text is masked by its surroundings, so a password typed after an existing `password:` is masked too. A secret with no label and no known shape cannot be recognized.

The clipboard is checked every half second and right before an app switch. One change gives one event of at most 1,000 characters, masked before the cut. Two copies inside one check give one event with the later text. Copies marked concealed or transient, as password managers mark them, are not read.

## What the core's transport has to supply

`CaptureModels.swift` holds the whole contract. Pass the implementations to `CaptureService(home:policyPath:cua:decisions:sink:screen:)`.

- `CaptureDecisions.allows(_:)` answers from local state without blocking and says `false` when it cannot decide.
- `CaptureSink.accept(_:)` receives one event at a time and may be slow. `CaptureEvent.id` is the native event id and stays the same if the sink retries. If it throws, the event is dropped and counted. Captured content is never written to this Mac's disk.
- `CaptureScreenSession` is optional. While a separately authorized session is active, typing and clipboard events may ask it for a read, at most once every 1.5 seconds.

`status` counts events lost to a full queue, a failed hand-over, an oversized field or text that could not be verified, and how often macOS disabled the event tap and the Helper switched it on again.

## Known gaps

**Never tried on a real Mac session.** The tests use stand-ins. Not run: a real input method, the real event tap, fields and titles of other apps, the window list a click is looked up in, a real clipboard, and typing "abcd" in an Electron app or in Chrome's address bar and then ending the Helper.

**Protected content that can still get through**

- Field names are recognized in English and Korean, and neither list is complete. In German, French, Spanish, Japanese and simplified Chinese only the word for "password" is. A visible password, code, card or ID field with another name, such as plain "Code" or "Account", is read.
- An unlabelled text area is read. Masking there catches only labelled secrets and known shapes.
- Masking sees one burst and the field around it. A card number typed with a pause of 2 seconds or more goes out in parts, and the first part may not be masked.
- Text that stood in the field for 2 seconds without a key is already handed over when it is erased later.

**Typed text that is missing or cut**

- Text the app writes is told apart by its length only. Up to one character more than the keys pressed in the last half second to second passes as typed.
- A word that autocorrect replaces can be left out, except for its unchanged letters. So can a kanji or hanzi conversion in an app that hides composition.
- A message sent with a button or a shortcut is recorded only as far as an earlier pause had already ended the burst.
- A message sent within about half a second to a second of a paste or another shortcut is dropped and counted, because a paste and then Return looks the same as a cut and then Return. The same holds if its last letters were not seen before it left, or the next message was begun before the field was looked at again.
- When a title with nothing in common with the last one appears, letters typed since the last look, or a syllable still open, can be missing. After any new title, a paste, cut or correction within 2 seconds can drop the burst, which is counted.
- An open burst is dropped without a count if macOS secure input is active when the app, window or field changes.
- An app that answers no Accessibility request within 0.25 seconds is treated as unreadable for that moment.

**Labels and rules**

- An app that shows new content before it changes the title is seen under the old title until then. One that shows it more than 2 seconds after the title may have its first letters counted under the old one.
- A framed page is known by the frame's own host. A rule against the outer site does not match it.
- Browser pages without a readable host, and extension pages, are refused as a whole, not by name.
- A copy carries the app and title in front when the clipboard is checked, up to half a second later. Only an app switch checks it first.
- A click event without a window number falls back to the topmost window at that point, which may not be the one clicked. A click whose window has already closed is left out without a count.
- A policy grant or macOS permission that disappears and returns between two checks, half a second apart, is not noticed.

**The settings file.** `capture.json` is an ordinary private file of the user. A process of the same user, or root, can change it and restart the Helper, which goes around the menu bar rule. So can another program with the Accessibility permission, by pressing the menu item. LINA's bundled computer-use driver runs only under the `operate` profile, which grants no capture stream. The policy grant is root-owned and not affected.
