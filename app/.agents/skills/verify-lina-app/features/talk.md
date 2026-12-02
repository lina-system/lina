# 대화

On a goal or to-do page the owner talks with the agent that owns it. The message goes to that agent's app conversation, the reply streams in on the page, and the agent keeps the exchange in its own chat.

## Platforms

- `web`: shipped.
- `mac`: planned (M1).
- `iphone`: planned (M1).

## Intended behavior

- A box `대화` sits under `댓글` on every goal and to-do page (`#/goals/<id>`, `#/items/<id>`), and on a goal opened from an agent's card under the `대화` tab on a phone (`#/talk/<agent>?goal=<id>`, see talk-tab.md). On a wide window that goal stands beside the agent's own window, which talks with the same agent, and has no `대화` box of its own: one place to talk to the agent (lina-app#153, item-detail.md). On a fresh page it holds only the field `메시지` and `보내기`: no earlier turns, because the core has no route to read the conversation back.
- `보내기` is a round icon button (its name `보내기`), dim while the field is empty or a turn is going, in the accent once there is something to send; on a phone it and the field are at least 44 px tall. The field grows with its lines up to 5, then scrolls.
- Enter or `보내기` sends; Shift+Enter breaks a line. An Enter that ends a Hangul composition only finishes the syllable; it does not send.
- After sending: the field empties, the owner's message shows on the right in an accent bubble, and the agent's reply streams in on the left under the agent's mark and name, three typing dots in its bubble while it streams, its markdown drawn as in talk-tab.md. Messages group, carry their time and scroll as talk-tab.md says (lina-app#187). With `prefers-reduced-motion` the dots hold still.
- When the reply ends the dots go and one line under it reads `<agent> 대화에 남음`: the core carries the exchange into the agent's next direct-message turn. The line shows under the latest reply only and goes when the next message is sent.
- In the record nothing changes: a talk is not a comment, and the item's comments stay as they were (`POST /api/lina/work/items/<id>/talk` answers `text/event-stream`).
- While a turn is going and the field is empty, `보내기` is dim and a short grey word beside it on the field's row says why, in the words `댓글` and `답` use (lina-app#158, #200): `보내는 중` while the message goes out, `답하는 중` while the reply streams. An empty field says nothing else: the owner took `글 입력 대기` out of the chat (11-15). It is in the field's bar, never among the turns, and the bar keeps its height. Typing while the reply streams enables `보내기`; that message is shown as sent and steers the running turn. No error line shows (lina-app#286).
- `이 다음에` is one quiet word on the field's row, the same grey and size as the reason line, only while a reply streams and the field has text. Unpressed, the message steers. Pressed, it waits and is answered after the running turn.
- `중단` is a round button the same size as `보내기`, in the field fill, while a turn is in flight. It ends that turn through the core. The owner's message stays, with `중단됨` under it, the typing dots go, and a partial reply already drawn stays. It does not read `답을 받지 못함`. The next message starts a new turn. Leaving the page still does not cancel.
- A refused turn shows one red line under the field and the message stays in it. The line reads the body's error code first (lina-app#158): `맡은 에이전트 없음` (409 `no_owning_agent`), `에이전트가 바쁨` (429, and any other 409), `에이전트 연결 안 됨` (503). A reply that breaks off reads `답을 받지 못함`. A gateway that is busy is not a turn of this conversation: `&talk=busy` still reads `에이전트가 바쁨` and puts the text back.

## Sub-features

- `talk-send` sends with Enter or 보내기, and not on a Hangul composition's Enter
- `talk-stream` shows the reply as it streams with typing dots
- `talk-carried` says once, under the latest reply, that the agent keeps the exchange
- `talk-refused` shows one line per refusal and keeps the message in the field
- `talk-steer` shows a message sent during a reply and lets it steer the turn
- `talk-after` waits for the running turn when `이 다음에` is pressed
- `talk-stop` ends the running turn through the core and starts the next as a new one

## How to get to it (user POV)

- Open a to-do (from a goal page, a 마감일 row or a 수신함 decision) and scroll to `대화`.
- Open a goal (from 목표, an agent's goals, or the agent's card in the `대화` tab) and scroll to `대화`.
- Address `/app/#/items/<id>`, `/app/#/goals/<id>` or `/app/#/talk/<agent>?goal=<id>`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`; the synthetic agent answers every message with the same reply in four pieces, one frame every 400 ms. `&talk=busy`, `&talk=down` and `&talk=none` make every turn answer 429, 503 and 409.

- **Open it.** On `결제 화면 개편`, choose `카드 입력 폼 다듬기`. Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive talk`. The last two boxes are `댓글`, `대화`; no turns; `보내기` grey.
- **Send.** Type `입력 폼 간격 봐 주세요` into `메시지` and press Enter. The field empties, the message sits on the right, the typing dots show, and `네, 확인했어요.` shows on the left in a group with the agent's mark before the reply ends; no `글 입력 대기`, `보내는 중` or `답하는 중` among the turns, and the field's bar reads `답하는 중`; `보내기` is disabled.
- **Reply.** Within 10 s the reply reads `네, 확인했어요. 입력 폼 간격부터 맞추고 오늘 안에 다시 알려 드릴게요.`, the dots are gone and `<agent> 대화에 남음` shows under it. The synthetic record's comments on `T4` are as many as before.
- **Next message.** Type `고마워요`, choose `보내기`: the carried line goes at once and comes back under the new reply only.
- **Reduced motion.** With `prefers-reduced-motion: reduce` each typing dot's animation is `none`.
- **Refusals (a fresh load each).** On `#/items/T4` with `&talk=busy`, `&talk=down`, `&talk=none`, send `오늘 어디까지 했어요?`: the line reads `에이전트가 바쁨`, `에이전트 연결 안 됨`, `맡은 에이전트 없음`, the field still holds the message, no turn shows and `보내기` is enabled.
- **Steer (a fresh load).** On `#/items/T3`, send `먼저` and, while the reply streams and the field is empty, `보내기` stays dim with `답하는 중`. Type `이어서`: `보내기` can send and `이 다음에` is there, unpressed. Send it. Both messages show, no error line, and the first reply is still streaming.
- **After this (a fresh load).** On `#/items/T3`, send `먼저`, type `나중`, press `이 다음에`, and send. The message shows at once and no second reply shows until the first reply ends; then the second reply streams.
- **Stop (a fresh load).** On `#/items/T3`, send `멈춰 주세요` and choose `중단` while the reply streams. The message reads `중단됨`, the dots go, and the line is not `답을 받지 못함`. Send `다시`: a new reply streams.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/talk/talk-1280.{png,aria.yml,json}` and `talk-390.{png,aria.yml,json}`.

## Gotchas

- `댓글` has its own `보내기`; find the talk's inside `getByTestId("talk")`.
- The turns live in the page only: a reload or leaving the page clears them, on a live core too.
- On a live core a talk runs a real turn on the agent's gateway; a read-only pass never sends one.

## Not goals

- No history of earlier app conversations (the core has no read route for it).
- No talking from a work card or a run; only goals and to-dos.
- No approval prompts and no tool progress on screen.
