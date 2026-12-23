# Input check on real glasses

The input check records each input event as the glasses send it, before the client reads it. It exists only on the development server; `npm run build:glasses` leaves it out. It reads no conversation and needs no app token.

## Run

1. In `apps/`, run `npm ci`, `npm run generate`, then `node_modules/.bin/vite -c glasses/vite.glasses.config.ts --host 0.0.0.0`. The server is open to the local network: use a network you trust and stop it after the run.
2. Make a QR code with the maker's CLI: `evenhub qr --url "http://<computer's address>:5173/?input"`. Scan it in the Even Realities app. The phone shows eight step buttons and the record; the lens shows `Choose a step on the phone`.
3. Choose a step on the phone, wait until the lens names it, then make that gesture three times on one temple, a second or two apart. Wait two seconds before the next step. Do all eight steps, also those that show no event.
4. If the phone says that the glasses refused a page, reload and start again. The record is lost on a reload.
5. Check where the highlight starts after a redraw: choose `list | swipe down` and swipe until the highlight has left `Item 1`. Choose `text | press`, then `list | press`, and note which item is highlighted before you touch the glasses. Then press once.
6. Tap the record on the phone to select it all, copy it, and paste it over the table below. Fill in the versions.
7. If you have the ring, repeat the run with it and keep a second table.

An event belongs to the step chosen when it arrived. `Event kind` is the name the phone app sent, and `Raw event` is the whole event. `no event` means that the step was chosen and nothing arrived; `not run` means that it was never chosen. A `-` means that the glasses left the field out: a press usually arrives with no raw type, and the first row of a list with no index.

## Read the result

- `text | swipe up` and `text | swipe down` decide whether a swipe moves through the conversation. If either shows `no event`, the [gesture table](../README.md#glasses-gestures) still holds through press and double press.
- `text | press`, `text | double press`, `list | press` and `list | double press` must each show events. The client depends on all four; open an issue if one shows none.
- Each double press must show one event, with raw type `3`. A press in either `double press` step, which is an event with raw type `-` or `0`, is a failure even when the double press follows it: over a list the client would send an answer, and over text it would go forward and back again. Open an issue and do not rely on press and double press alone.
- After the redraw in step 5, `Item 1` must be highlighted, and the press must show index `-` or `0`. Anything else is a failure: without a swipe, a person could then not reach every option. Open an issue.
- `list | swipe up` and `list | swipe down` may show `no event` while the highlight moves, because the glasses scroll a list themselves. Note whether the highlight moved.

## Record

| Date | Glasses firmware | Even app | Phone system | Input (temple or ring) | List highlight moved | Highlighted item after the redraw |
| --- | --- | --- | --- | --- | --- | --- |
| | | | | | | |

| Container | Gesture | Order | Time (ms) | Event kind | Event container | Raw type | Index | Raw event |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| text | press | | | | | | | |
| text | double press | | | | | | | |
| text | swipe up | | | | | | | |
| text | swipe down | | | | | | | |
| list | press | | | | | | | |
| list | double press | | | | | | | |
| list | swipe up | | | | | | | |
| list | swipe down | | | | | | | |
