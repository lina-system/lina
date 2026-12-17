# Settings and quiet hours

The profile menu, opened from the owner's button at the foot of the menu, holds the switch for the shared do-not-disturb state and the choice of light or dark. Settings holds the daily hours, model choices, token counts and connection status.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

No do-not-disturb control and no light or dark control stands outside the profile menu. The menu opens with the keyboard on its `방해 금지` switch, which is on while quiet and shows `HH:MM까지` for a timed period; switching it changes the state without opening another dialog. The owner's button carries a small mark only while quiet, and its name then ends with `방해 금지 켜짐`. `화면 모드` offers `라이트` and `다크`: until one is chosen the app follows the system, and a choice is kept on this device and applied before the first paint. The hours editor saves a pair of times or clears both. The goal and subagent rows allow an owner device to choose a model and effort. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status.

## Sub-features

- `quiet` checks the switch in the profile menu, the mark on the owner's button and the daily hours.
- `scheme` checks the light and dark choice in the profile menu.
- `models` checks the gateway, choices and read-only embedding name.
- `usage` checks totals and the connections group.

## How to get to it (user POV)

Select the owner's button at the foot of the menu (the rail on a wide window, the root menu on a phone). The menu holds `알림`, `방해 금지`, `화면 모드` and `설정`. Settings also opens from its own entry beside the owner's button.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Quiet.** Run `drive settings`. Check that no do-not-disturb control shows before the profile menu opens. Open the menu: the switch has the keyboard. Use it twice. Check its state after each use, the mark on the owner's button while it is on, and that no second dialog opens.
- **Scheme.** In the same menu choose `다크`, then `라이트`. Check the page's scheme after each.
- **Hours.** Follow the menu's `설정` row, enter the two times and save. Confirm the values remain and the clear action appears.
- **Models and usage.** Check the goal choices, embedding name, totals and connections at both widths.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a timed change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
