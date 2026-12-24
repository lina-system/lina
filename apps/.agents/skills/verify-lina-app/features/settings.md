# Settings and notifications

The `나` tab and the owner's profile menu both offer the notices, the light, dark or system scheme and `설정`, and the notification switch. Settings lists eight pages in three groups. Each row shows its page's current value.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

On a wide window the profile menu opens with keyboard focus on `알림`. On a phone the profile opens as a page. `홈` has no notification switch. The `모든 기기 알림` switch stands after the notices, on `나` and in the menu. It is the person's one setting for every device, so both show the same `켜짐` or `꺼짐`, and using it opens no other dialog. A refused save shows its reason in red under the row and the confirmed state, in both places. A change made elsewhere clears that reason. A setting that is loading or could not be read shows neither `켜짐` nor `꺼짐`: the switch is disabled, and after a failed read `읽기 실패` and `다시 시도` stand under it. The person's button in the rail or tab bar shows a green dot while the live connection is open and a red dot for unread notices. `화면 모드` offers `밝게`, `어둡게` and `시스템` on `나` and in the menu, and both show the same choice. `밝게` and `어둡게` are kept on this device and applied before the first paint. `시스템` keeps no choice, so the app follows the system.

`나` shows the owner's card, `빠른 설정`, `화면 모드` and `더 보기` in two columns, or one where two do not fit. The card names the number of agents and opens the profile menu over its lower edge. The `알림` row shows the unread count and `노드` the node names.

Settings opens one page at a time in the main column. At both widths, Back before the title returns to the parent page. `알림` holds the push switch of this device. The push switch is always drawn. Where it cannot be turned on it is disabled, with the reason in one short line. On `모델` the goal and subagent rows allow an owner device to choose a model and effort, and one `저장` under them sends every change. The embedding row has no control. Usage shows totals and agent rows for three periods. Connections show only names and status. On `기록`, `한 단계 되돌리기` asks in its own row. `취소` or Escape leaves the settings as they are. On `고급` each assignment rule has `삭제`, every rule but the first has `위로`, and a new rule is added on the same page.

The app supports a core of its own release, whatever build of it runs. With a core of an older release a banner under the head of every screen, in the full app and the work-only build, shows `코어 업데이트 필요`, and with a newer one `앱 업데이트 필요`. On a phone, a page that opens over a screen, such as an agent's page or the post composer, covers the banner until the page closes. A core whose version is not read yet or is no LINA version shows neither.

## Sub-features

- `profile` checks where the profile menu opens and where its focus lands.
- `notifications` checks the switch in the profile menu and on `나`.
- `scheme` checks the light, dark and system choice in the profile menu, on `나` and after a reload.
- `models` checks the gateway, choices and read-only embedding name.
- `thinking` checks that the runner keeps its model when thinking is set to none or maximum.
- `usage` checks totals and the connections group.
- `core-version` checks the notice that names which side to update.

## How to get to it (user POV)

Choose `나` on the wide rail or the phone's floating tab bar, then `설정`. The owner's button on `나` also opens a profile menu with `알림`, `모든 기기 알림`, `화면 모드` and `설정`.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Profile.** Run `drive settings`. Choose `나` and open the owner's profile. On wide screens the `알림` row has keyboard focus. Escape, or Back on a phone, returns the focus to the card.
- **Notifications.** Check that `홈` has no notification switch. In the profile menu, Tab from `알림` to the switch and turn it off with Space. Check that both switches say `꺼짐`, that no second dialog opens and that Tab goes on to `화면 모드`. Close the menu and do the same on `나`, back to `켜짐`. The menu then says `켜짐` too.
- **Scheme.** In the same menu choose `어둡게`, `밝게`, then `시스템`. Check the page's scheme, the stored choice and the pressed option on `나` after each. Choose `밝게` and reload, then `어둡게` and reload: the page keeps each. Return to `시스템`.
- **Models and usage.** Follow the profile's `설정` row. Open `모델`, `사용량` and `연결` in turn, using Back to return to `설정` between pages. Check the goal choices, read-only embedding name, totals and connections at both widths.
- **Thinking.** Open `#/settings/runner/claude/effort`. Choose `없음`, then `최대`. Check each choice stays selected. Use Back before the title to return to the runner and check that it shows `model-a` and `최대`.
- **Core version.** Add `&core=0.0.1-alpha.1.1` to the query and open `#/settings/advanced`: `코어 업데이트 필요` shows. With `&core=0.99.0`, `앱 업데이트 필요` shows. With a nightly of the app's own release, or `&core=unknown`, neither shows.

## Gotchas

The synthetic scene always reads the settings, so the drive never shows the switch unread or refused. `tests/phone-frame.spec.ts` shows both, on `나` and in the profile menu, against a mocked API. Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a change from another client and a refused write on a real core. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
