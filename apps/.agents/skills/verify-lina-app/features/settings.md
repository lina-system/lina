# Settings and notifications

The `나` tab and the owner's profile menu both offer the light or dark choice and `설정`; the menu also holds the notification switch. Settings lists eight pages in three groups. Each row shows its page's current value.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

`홈` and `나` have no notification switch. On a wide window the profile menu opens with keyboard focus on `모든 기기 알림`. On a phone the profile opens as a page. The switch is the person's one setting for every device, shows `켜짐` or `꺼짐` and changes without opening another dialog. A refused save shows its reason in red under the row and the confirmed state. A change made elsewhere clears that reason. A setting that is loading or could not be read shows neither `켜짐` nor `꺼짐`: the switch is disabled, and after a failed read `읽기 실패` and `다시 시도` stand under it. The person's button in the rail or tab bar shows a green dot while the live connection is open, and a dot in the accent colour for unread notices. The owner's button on `나` shows the unread dot but no green one. `화면 모드` offers `라이트` and `다크`. Until one is chosen the app follows the system, and a choice is kept on this device and applied before the first paint.

Settings opens one page at a time in the main column. At both widths, Back before the title returns to the parent page. `알림` holds the push switch of this device. The push switch is always drawn. Where it cannot be turned on it is disabled, with the reason in one short line. On `모델` the goal and subagent rows allow an owner device to choose a model and effort, and one `저장` under them sends every change. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status. On `기록`, `한 단계 되돌리기` asks in its own row. `취소` or Escape leaves the settings as they are. On `고급` each assignment rule has `삭제`, every rule but the first has `위로`, and a new rule is added on the same page.

The app supports a core of its own release, whatever build of it runs. With a core of an older release a banner under the head of every screen, in the full app and the work-only build, shows `코어 업데이트 필요`, and with a newer one `앱 업데이트 필요`. On a phone, a page that opens over a screen, such as an agent's page or the post composer, covers the banner until the page closes. A core whose version is not read yet or is no LINA version shows neither.

## Sub-features

- `notifications` checks the switch in the profile menu.
- `scheme` checks the light and dark choice in the profile menu.
- `models` checks the gateway, choices and read-only embedding name.
- `thinking` checks that the runner keeps its model when thinking is set to none or maximum.
- `usage` checks totals and the connections group.
- `core-version` checks the notice that names which side to update.

## How to get to it (user POV)

Choose `나` on the wide rail or the phone's floating tab bar, then `설정`. The owner's button on `나` also opens a profile menu with `알림`, `모든 기기 알림`, `화면 모드` and `설정`.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Notifications.** Run `drive settings`. Check that `홈` has no notification switch. Choose `나` and open the owner's profile. On wide screens the switch has keyboard focus. Use it twice. Check its state and its word after each use, and that no second dialog opens.
- **Scheme.** In the same menu choose `다크`, then `라이트`. Check the page's scheme after each.
- **Models and usage.** Follow the profile's `설정` row. Open `모델`, `사용량` and `연결` in turn, using Back to return to `설정` between pages. Check the goal choices, read-only embedding name, totals and connections at both widths.
- **Thinking.** Open `#/settings/runner/claude/effort`. Choose `없음`, then `최대`. Check each choice stays selected. Use Back before the title to return to the runner and check that it shows `model-a` and `최대`.
- **Core version.** Add `&core=0.0.1-alpha.1.1` to the query and open `#/settings/advanced`: `코어 업데이트 필요` shows. With `&core=0.99.0`, `앱 업데이트 필요` shows. With a nightly of the app's own release, or `&core=unknown`, neither shows.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
