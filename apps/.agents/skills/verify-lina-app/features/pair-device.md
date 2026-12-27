# Pair a new device by QR

An owner device makes a QR on the devices page. A new device opens the QR's address and is signed in, or reads which of three checks failed.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

- `설정` › `기기` carries `기기 추가` at the end of its header, and over the list on a phone. It is off on a device that may only look.
- The form asks for `기기 이름`. `QR 만들기` shows the QR, its `연결 코드` as text, the name and how long is left. In the address the code is in the fragment alone. `링크 복사` copies the address.
- The QR stays through a refresh of the page's lists and a lost connection. When its time is over it goes away with the code, and `새 QR 만들기` makes another for the same name.
- Once a device has used the QR, the form drops it and reads `<name> · 연결됨`. `연결 해제` ends that pairing.
- A device that opens the address leaves the code out of its address at once and signs in as with a typed token. A device that is signed in already is asked first, since changing the sign-in can lose unsent text. A sign-in that another window stores while the code is checked is asked about too, before it is replaced. Declining leaves it where it stood, with its drafts. Accepting starts the app again as the new sign-in, with nothing the former one had typed, queued or kept.
- The token screen carries the symbol and the name `LINA`, and under its field one line on where the app token is found. The code's field has no such line (`web/tests/first-use.spec.ts`).
- The token screen takes a typed code too: `연결 코드 입력` turns it into a field for the code, `앱 토큰 입력` back. Capitals and dashes make no difference. A token may be any text its owner chose, so the app never guesses which of the two was typed.
- A failure lists `주소 연결`, `LINA 응답` and `코드 확인` and stops at the first that failed. A code that is used, past its time or unknown fails `코드 확인`; the core gives one answer for all three, so the screen does not say which.
- After a sign-in, a device that may not write reads once `이 기기에서는 읽기와 대화만 가능 · 승인 불가`.

## Sub-features

- `pair-offer` the form, the QR, its time and the copied link
- `pair-done` the paired device under its name, and ending the pairing
- `pair-refused` the three checks on the new device
- `pair-typed` the code typed on the token screen

## How to get to it (user POV)

- `설정` › `기기` › `기기 추가`.
- On the new device, the camera on the QR, the copied link, or `연결 코드 입력` on the token screen.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app. The scene plays the second device: it uses a new code 2.5 seconds after the QR appears.

- **Offer.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive pair-device`. On `#/settings/devices` press `기기 추가`, enter `거실 태블릿` and press `QR 만들기`. Check that `기기 연결 QR` is drawn, `pair-code` holds ten characters and `pair-state` reads `거실 태블릿 · 10분 동안 유효`.
- **Paired.** Within 10 seconds `pair-sheet` turns to `data-step` `joined`, the QR is gone and `pair-done` reads `거실 태블릿 · 연결됨`.
- **Ended.** `연결 해제` closes the form, and the notice reads `거실 태블릿 연결 해제됨`.
- **Refused.** Open the app at `#pair=` with a code nobody made. `pair-checks` reads `확인됨`, `확인됨`, `실패`, the alert reads `쓸 수 없는 코드 · 새 QR 필요`, and the address no longer holds the code.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/pair-device/pair-device-1280.{png,aria.yml,json}` and `pair-device-390.{png,aria.yml,json}`.

## Gotchas

- Every page load starts its own scene, so a code made in one page is unknown in another. `web/tests/pair-device.spec.ts` pairs two browsers over one mocked core. The synthetic scene asks for no token, so the typed code is checked there too.
- A QR made on `localhost` or `127.0.0.1` leads another device to itself. Open the app at the address the other device can reach.
- Never leave a QR or a code of a live core in a screenshot: it is a sign-in until it is used or its time is over.

## Not goals

- No list of the paired devices; the form offers to end only the pairing it made.
