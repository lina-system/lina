# Settings and quiet hours

The moon beside the bell changes the shared do-not-disturb state. Settings holds the daily hours, model choices, token counts and connection status.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

The moon fills while quiet and shows an end time for a timed period. Tapping it changes the state without opening a dialog. The hours editor saves a pair of times or clears both. The goal and subagent rows allow an owner device to choose a model and effort. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status.

## Sub-features

- `quiet` checks the main control and daily hours.
- `models` checks the gateway, choices and read-only embedding name.
- `usage` checks totals and the connections group.

## How to get to it (user POV)

Open the conversation list. Use the moon beside the bell or select Settings in the footer.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Quiet.** Run `drive settings`. Tap the moon twice. Check its pressed state after each tap and verify no dialog opens.
- **Hours.** Open Settings, enter the two times and save. Confirm the values remain and the clear action appears.
- **Models and usage.** Check the goal choices, embedding name, totals and connections at both widths.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a timed change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
