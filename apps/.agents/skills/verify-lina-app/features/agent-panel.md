# Agent panel

The agent's page, at the bottom of the chat's sidebar, says how the agent is: its card with what it is doing now, and its tastes. `반복 작업` above it lists the routines and watches the agent keeps. The [sidebar](./sidebar.md) covers how the page opens, stacks and closes.

## Platforms

- web: shipped
- mac: planned
- iphone: planned

## Intended behavior

- The card holds the face, the name and the role, and says what the agent does now: the running goal, which it opens. An agent with no running goal shows the step of the turn that is going, else `쉬는 중`. The status is absent until the goals and the chat's history are read. `메시지` closes the page and puts the cursor in the composer.
- `취향` holds one sentence about the agent's tastes. It is absent until the core has one, and on a device that may not read the agent's settings.
- `반복 작업` groups the routines and watches by kind, each with its state, its next run, a switch, and its schedule in plain words or its condition. A schedule with no plain words shows only its next run. One that is neither on nor paused has no switch.
- The switch changes the same record the routine's own page shows. A refused change says so in the row, and the switch stays.
- A section without data has no heading and no placeholder.
- No number, gauge, step or mood name about the agent is shown. The relationship line of the settings screen is not on this page.

## Sub-features

- `panel-now` the card with the running goal, or resting
- `panel-tastes` the taste sentence, only with data
- `panel-automations` the routines and watches in plain words
- `panel-pause` one record behind the list, the routine's page and the count on the agent's page

## How to get to it (user POV)

- In a chat, the panel button at the head's right, or the head's mark and name.
- Address `/app/#/talk/<agent>/me`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`: the first agent has a running goal, a taste sentence, one routine and one monitor. The second agent has neither tastes nor routines.

- **State.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive agent-panel`. On `#/talk/ag-1` press the panel button. The card reads `진행 중 · 릴리스 노트 정리`, and `취향` reads `짧은 목록을 좋아해요.`. Neither holds a digit, and the page has no gauge and no `요즘 사이`.
- **Goal.** Press the status in the card. The address is `#/talk/ag-1/items/G1`. Go back.
- **Pause.** Open `반복 작업` and turn `아침 요약` off. The row reads `일시 중지됨`. Open it, press `재개` and go back: the switch is on again.
- **No data.** On `#/talk/ag-2/me` there is no `취향`, and `반복 작업` reads `없음`.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/agent-panel/agent-panel-1280.{png,aria.yml,json}` and `agent-panel-390.{png,aria.yml,json}` show the first agent's page.

## Gotchas

- The switch is named `아침 요약 사용 중`; the button that opens the routine starts with `아침 요약`.
- Tastes are read apart from the goals, so they can appear a moment after them. A read that failed is made again with the next change.

## Not goals

- The agent's day in World, a line about how things are lately with the owner, and who created a routine: the core's API returns none of them yet (docs/design/chat.md, Read model).
- Ending a routine from the app.
