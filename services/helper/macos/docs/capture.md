# Activity capture on the device

LINA Helper can collect four streams of activity: finished typed text, app switches and window focus, clicks, and clipboard copies ([lina#50](https://github.com/lina-system/lina/issues/50)). The code is in `app/Sources/HelperCore/Capture*.swift`.

**Not connected yet.** The core's never-capture rules (lina#1969) and its capture writer (lina#1966) are not joined to the Helper. Until they are, `app/Sources/HelperApp/main.swift` passes neither a decision nor a sink, every granted stream reads `not_connected`, and the Helper reads nothing.

## What has to be true before anything is read

1. The root-owned policy file grants the stream. Neither `observe` nor `operate` does.
2. The owner switched the stream on. Every switch starts off.
3. A policy decision and a sink are connected.
4. macOS already granted the permissions the stream needs. The Helper never asks for one.
5. Capture is not paused, and LINA's own computer use does not hold the input lease.
6. The decision allows the app, then the window title, then the field. It is asked before each of these is read, and again right before the event is handed over.

A missing answer at any step means nothing is collected.

| Stream and policy action | macOS permissions | Event |
| --- | --- | --- |
| `capture.typed_text` | Accessibility, Input Monitoring | Finished text, the field's role, name and site, and the app and window it was typed in |
| `capture.app_switches` | None. Window titles and focus changes inside an app need Accessibility | App switch or window focus with app and title |
| `capture.clicks` | Input Monitoring | The app that owns the topmost window under the pointer |
| `capture.clipboard` | Paste from Other Apps set to Allow (macOS 15.4 and later) | The copied text and the app in front |

## Switches, pause and state

```sh
lina-helperctl capture.typed_text --json '{"on":true}'
lina-helperctl capture.pause --json '{"for_s":900}'   # without for_s: until resumed
lina-helperctl capture.resume
lina-helperctl status                                  # "capture" holds the state of each stream
lina-helperctl permissions --arg open=input_monitoring
```

The same switches and pauses are in a menu bar item, which appears once the policy grants a stream. Switches and pause are kept in `capture.json` in the Helper's home and survive a restart. A pause drops the text being typed.

A stream reads `not_granted`, `off`, `not_connected`, `permission_missing`, `paused`, `driven_by_lina` or `on`. A denied permission leaves its stream off; no other source takes its place.

## Typed text

- **No keys.** The event tap reports that a key went down, never which one. The text comes from the field itself, compared with what stood there before typing.
- **Composition.** Text an input method has not committed is left out, and a pause does not end a burst while a syllable is open. If an app does not report composition and an input method is selected, its text is read only after the field is left.
- **Bursts** end after 2 seconds without a key, on an app, window or field switch, and when the field is emptied in one step, as on sending a message.
- **Typed, not pasted.** Changes that follow a shortcut or a click are not typed text.
- **Protected fields.** Secure fields and fields named like a password, code, card, account or payment field are never read. The same holds for one-line fields without a label, for unknown roles and sites, and while macOS secure input is active. A key press there ends in the event tap: no text, time, count or record.
- A field with more than 100,000 characters is not read.

## Masking and clipboard

Passwords, credentials, and card, account and national ID numbers become `«redacted-secret»` before the hand-over. Names and phone numbers stay. Text is masked by its surroundings, so a password typed after an existing `password:` is masked too. A secret with no label and no known shape cannot be recognized.

The clipboard is checked every half second and right before an app switch. One change gives one event of at most 1,000 characters, masked before the cut. Two copies inside one check give one event with the later text. Copies marked concealed or transient, as password managers mark them, are not read.

## What the core's transport has to supply

`CaptureModels.swift` holds the whole contract. Pass the implementations to `CaptureService(home:policyPath:cua:decisions:sink:screen:)`.

- `CaptureDecisions.allows(_:)` answers from local state without blocking and says `false` when it cannot decide.
- `CaptureSink.accept(_:)` receives one event at a time and may be slow. `CaptureEvent.id` is the native event id and stays the same if the sink retries. If it throws, the event is dropped and counted. Captured content is never written to this Mac's disk.
- `CaptureScreenSession` is optional. While a separately authorized session is active, typing and clipboard events may ask it for a read, at most once every 1.5 seconds.

`status` counts events lost to a full queue, a failed hand-over, an oversized field or unverified composition, and how often macOS disabled the event tap and the Helper switched it on again.
