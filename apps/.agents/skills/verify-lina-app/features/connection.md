# Lost connection

While the app has lost its live connection, the 할 일 view keeps its rows and says over them that they may be old, and since when.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- A connection lost for three seconds draws a banner at the head of the 할 일 view (`#/todos`), over the add form. A shorter loss draws nothing.
- The banner reads `실시간 연결을 다시 잇는 중` while the app reconnects, and `연결 끊김` once a read of the to-dos has failed for want of a network.
- Its second line is `마지막 갱신 <time>`: when the to-dos last arrived from the core. It is never a later time, however long the page was open, hidden or reconnecting since. A time before today carries its day.
- The rows stay as they were and can still be opened.
- An app opened on its kept copy with no connection, or on a core that does not answer, draws the banner too, with the time of that copy.
- The banner leaves when the stream is back and the core answers a read of the to-dos, even with an error. A network that still fails after the stream opens is the same outage.
- A screen reader hears `연결 끊김` once per outage, on any screen, and does not hear it again on coming back to the 할 일 view.

## Sub-features

- `connection-lost` draws the banner over the kept rows
- `connection-back` takes it away
- `connection-offline` is the wording after a failed read (by hand: the drive reaches none; `web/tests/connection-banner.spec.ts` does)

## How to get to it (user POV)

- The 할 일 view (`#/todos`), with the network off or the core stopped for more than three seconds.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The driver serves the synthetic scene through the client API, with a stream it can cut; `?source=synthetic` has no network to lose.

- **Lose it.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive connection`. `#/todos` shows its rows and no banner. The driver cuts the stream; the banner `실시간 연결을 다시 잇는 중` with `마지막 갱신 <time>` is over the same number of rows, and the live region holds `연결 끊김`.
- **Get it back.** The driver lets the stream open again. The banner is gone and the live region is empty.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/connection/connection-1280.json` and `connection-390.json` record the banner's words. The screenshots beside them show the connected view.

## Gotchas

- Wait for the banner, not for a fixed time: it follows a three-second settle, and a reconnect waits up to 30 seconds between tries.
- The time is the last read of the to-dos. A quiet connection reads nothing again, so it can be much earlier than the moment the connection was lost.

## Not goals

- No banner on other screens: their foot line reads `갱신 지연` or `연결 끊김`.
- No banner on a first open with nothing kept: there are no rows to date.
- No reconnect button: the app reconnects by itself.
