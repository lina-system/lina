# Agent panel

The agent's page, at the bottom of the chat's sidebar, says how the agent is: what it is doing now, its tastes, and the routines and watches it keeps. The [sidebar](./sidebar.md) covers how the page opens, stacks and closes.

## Platforms

- web: shipped
- mac: planned
- iphone: planned

## Intended behavior

- `지금 하는 일` names the agent's running goal and opens it. An agent with no running goal shows the step of the turn that is going, else `쉬는 중`.
- `취향` holds one sentence about the agent's tastes. It is absent until the core has one, and on a device that may not read the agent's settings.
- `반복 작업과 모니터` lists the live routines and watches with their kind, state, and schedule in plain words or the condition. A schedule with no plain words shows its next run. Ended watches and one-time follow-ups are only in the full `반복 작업` list.
- `일시 중지` and `재개` on a row change the same record the full list and its detail show. A refused change says so in the row, and the state stays.
- A section without data has no heading and no placeholder.
- No number, gauge, step or mood name about the agent is shown. The relationship line of the settings screen is not on this page.

## Sub-features

- `panel-now` the running goal, or resting
- `panel-tastes` the taste sentence, only with data
- `panel-automations` the live routines and watches in plain words
- `panel-pause` one record behind the page and the full list

## How to get to it (user POV)

- In a chat, the panel button at the head's right, or the head's mark and name.
- Address `/app/#/talk/<agent>/me`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`: the first agent has a running goal, a taste sentence, one routine and one monitor. The second agent has neither tastes nor routines.

- **State.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive agent-panel`. On `#/talk/ag-1` press the panel button. `지금 하는 일` reads `릴리스 노트 정리` and `진행 중`, and `취향` reads `짧은 목록을 좋아해요.`. Neither holds a digit, and the page has no gauge and no `요즘 사이`.
- **Goal.** Press the goal under `지금 하는 일`. The address is `#/talk/ag-1/items/G1`. Go back.
- **Pause.** Press `아침 요약 일시 중지`. The row reads `일시 중지됨`. Open `반복 작업`: the same routine reads `일시 중지됨`. Open it, press `재개` and go back twice: the row offers `일시 중지` again.
- **No data.** On `#/talk/ag-2/me` there is no `취향` and no `반복 작업과 모니터`.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/agent-panel/agent-panel-1280.{png,aria.yml,json}` and `agent-panel-390.{png,aria.yml,json}` show the first agent's page.

## Gotchas

- `반복 작업과 모니터` is the section on this page; the button that starts with `반복 작업` opens the full list.
- Tastes are read once when the page opens, so they can appear a moment after the goals.

## Not goals

- The agent's day in World, a line about how things are lately with the owner, and who created a routine: the core's API returns none of them yet (docs/design/chat.md, Read model).
- Ending a routine from the app.
