# Settings and quiet hours

The `나` tab and the owner's profile menu both offer the shared do-not-disturb switch, the light or dark choice and `설정`. Settings lists eight pages in three groups. Each row shows its page's current value.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

`홈` has no do-not-disturb switch. On a wide window the profile menu opens with keyboard focus on `방해 금지`. On a phone the profile opens as a page. The switch is on while quiet and shows `HH:MM까지` for a timed period. Switching it changes the state without opening another dialog. The person's button in the rail or tab bar shows a green dot while the live connection is open, a small mark in its place while quiet, and a red dot for unread notices. The owner's button on `나` shows the quiet mark and the red dot but no green one, and while quiet its name ends with `방해 금지 켜짐`. `화면 모드` offers `라이트` and `다크`. Until one is chosen the app follows the system, and a choice is kept on this device and applied before the first paint.

Settings opens one page at a time in the main column. At both widths, Back before the title returns to the parent page. `알림` holds the push switch and the hours. The push switch is always drawn. Where it cannot be turned on it is disabled, with the reason in one short line. The hours editor saves a pair of times or clears both. On `모델` the goal and subagent rows allow an owner device to choose a model and effort, and one `저장` under them sends every change. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status. On `기록`, `한 단계 되돌리기` asks in its own row. `취소` or Escape leaves the settings as they are. On `고급` each assignment rule has `삭제`, every rule but the first has `위로`, and a new rule is added on the same page.

The app supports a core of its own release, whatever build of it runs. With a core of an older release a banner under the head of every screen, in the full app and the work-only build, shows `코어 업데이트 필요`, and with a newer one `앱 업데이트 필요`. On a phone, a page that opens over a screen, such as an agent's page or the post composer, covers the banner until the page closes. A core whose version is not read yet or is no LINA version shows neither.

## Sub-features

- `quiet` checks the switch in the profile menu, the mark on the owner's button and the daily hours.
- `scheme` checks the light and dark choice in the profile menu.
- `models` checks the gateway, choices and read-only embedding name.
- `thinking` checks that the runner keeps its model when thinking is set to none or maximum.
- `usage` checks totals and the connections group.
- `core-version` checks the notice that names which side to update.

## How to get to it (user POV)

Choose `나` on the wide rail or the phone's floating tab bar, then `설정`. The owner's button on `나` also opens a profile menu with `알림`, `방해 금지`, `화면 모드` and `설정`.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Quiet.** Run `drive settings`. Check that `홈` has no do-not-disturb control. Choose `나`, check that the switch appears and open the owner's profile. On wide screens the switch has keyboard focus. Use it twice. Check its state after each use, the mark on the owner's button while it is on, and that no second dialog opens.
- **Scheme.** In the same menu choose `다크`, then `라이트`. Check the page's scheme after each.
- **Hours.** Follow the profile's `설정` row, open `알림`, enter `22:15` and `07:10` and save. Confirm the values remain and `시간 삭제` appears. Use Back before the title to return to `설정` and check that the `알림` row shows `22:15~07:10`.
- **Models and usage.** Open `모델`, `사용량` and `연결` in turn, using Back to return to `설정` between pages. Check the goal choices, read-only embedding name, totals and connections at both widths.
- **Thinking.** Open `#/settings/runner/claude/effort`. Choose `없음`, then `최대`. Check each choice stays selected. Use Back before the title to return to the runner and check that it shows `model-a` and `최대`.
- **Core version.** Add `&core=0.0.1-alpha.1.1` to the query and open `#/settings/advanced`: `코어 업데이트 필요` shows. With `&core=0.99.0`, `앱 업데이트 필요` shows. With a nightly of the app's own release, or `&core=unknown`, neither shows.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a timed change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
