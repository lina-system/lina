# Settings and quiet hours

The profile menu, opened from the owner's button at the foot of the menu, holds the switch for the shared do-not-disturb state and the choice of light or dark. Settings is an index of eight pages in three groups: `알림`, `에이전트`, `모델`, `사용량`, `연결`, `기기`, `기록` and `고급`. Each row shows its page's current value.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

No do-not-disturb control and no light or dark control stands outside the profile menu. The menu opens with the keyboard on its `방해 금지` switch, which is on while quiet and shows `HH:MM까지` for a timed period; switching it changes the state without opening another dialog. The owner's button carries a small mark only while quiet, and its name then ends with `방해 금지 켜짐`. `화면 모드` offers `라이트` and `다크`: until one is chosen the app follows the system, and a choice is kept on this device and applied before the first paint. Settings opens one page at a time in the main column. On a wide window the crumb above the title returns to the parent page; on a phone the head's back control does. `알림` holds the push switch and the hours. The push switch is always drawn: where it cannot be turned on it is disabled, with the reason in one short line. The hours editor saves a pair of times or clears both. On `모델` the goal and subagent rows allow an owner device to choose a model and effort, and one `저장` under them sends every change. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status. On `기록`, `한 단계 되돌리기` asks in its own row; `취소` or Escape leaves the settings as they are. On `고급` each assignment rule has `삭제`, every rule but the first has `위로`, and a new rule is added on the same page.

## Sub-features

- `quiet` checks the switch in the profile menu, the mark on the owner's button and the daily hours.
- `scheme` checks the light and dark choice in the profile menu.
- `models` checks the gateway, choices and read-only embedding name.
- `thinking` checks that the runner keeps its model when thinking is set to none or maximum.
- `usage` checks totals and the connections group.

## How to get to it (user POV)

Select the owner's button at the foot of the menu (the rail on a wide window, the root menu on a phone). The menu holds `알림`, `방해 금지`, `화면 모드` and `설정`. Settings also opens from its own entry beside the owner's button.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Quiet.** Run `drive settings`. Check that no do-not-disturb control shows before the profile menu opens. Open the menu: the switch has the keyboard. Use it twice. Check its state after each use, the mark on the owner's button while it is on, and that no second dialog opens.
- **Scheme.** In the same menu choose `다크`, then `라이트`. Check the page's scheme after each.
- **Hours.** Follow the menu's `설정` row, open `알림`, enter the two times and save. Confirm the values remain, the clear action appears and the index row shows the hours.
- **Models and usage.** Open `모델`, `사용량` and `연결` from the index. Check the goal choices, embedding name, totals and connections at both widths.
- **Thinking.** Open the runner's `생각 깊이` page. Choose `없음`, then `최대`. Each choice stays selected, and the runner still shows `model-a`.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a timed change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
