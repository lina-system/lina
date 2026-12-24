# Settings and notifications

The `나` tab and the owner's profile menu both offer the light or dark choice and `설정`; the menu also holds the notification switch. Settings lists eight pages in three groups. Each row shows its page's current value.

## Platforms

- `web` offered in the full app.
- `mac` planned.
- `iphone` planned.

## Intended behavior

`홈` and `나` have no notification switch. On a wide window the profile menu opens with keyboard focus on `모든 기기 알림`. On a phone the profile opens as a page. The switch is the person's one setting for every device, shows `켜짐` or `꺼짐` and changes without opening another dialog. A refused save shows its reason in red under the row and the confirmed state. A change made elsewhere clears that reason. A setting that is loading or could not be read shows neither `켜짐` nor `꺼짐`: the switch is disabled, and after a failed read `읽기 실패` and `다시 시도` stand under it. The person's button in the rail or tab bar shows a green dot while the live connection is open, and a dot in the accent colour for unread notices. The owner's button on `나` shows the unread dot but no green one. `화면 모드` offers `라이트` and `다크`. Until one is chosen the app follows the system, and a choice is kept on this device and applied before the first paint.

On a wide window Settings keeps `설정 메뉴` at the left, with `설정 검색` over its groups, and changes one page at its right. The menu and the page each have their own header, and the menu's Back leads to `나`. The open page's item is current, and `기기 목록` stands under `기기` while a device is open. On a phone the index carries the same search and each page opens alone. Search matches a setting's other names, such as `커넥터` for `연결` or `매일` for an agent's schedule. A result shows its path and scope. Accounts, agents and devices are found only when the core returned them. A read that failed or was refused is named under the results with `다시 시도`, and only a finished search without a match says `결과 없음`. Down and Up move through the results. Escape clears the search first and leaves the page as it is. When another window saved first, `다른 곳에서 먼저 바뀜` lists the saved value beside this window's value, and nothing applies until `내 값으로 저장`.

Settings opens one page at a time. On a phone, Back before the title returns to the parent page. A wide window shows it, with the path over the page, only on a page under another one, such as a device or `기본 실행 도구`. `알림` holds the push switch of this device. The push switch is always drawn. Where it cannot be turned on it is disabled, with the reason in one short line. When the core's push key could not be read the control claims neither on nor off: it is a disabled button with its knob between the two sides and `알림 설정을 읽지 못함`, and the row on `설정` says the same. The key is read once at each start of the app. No page chooses a model, and none shows which one an agent uses. The former addresses `#/settings/models`, `#/settings/fallback`, and a runner's `/model` and `/fallback`, also of a runner whose key holds a slash, open `설정`, and Back does not return to them. A runner's `생각 깊이` keeps the model saved for it, also when another window saved a new one first. Usage shows the totals of three periods, then `항목별 사용량` for the chosen one, `이번 달` at first: a row per use with its share, its tokens, and any `미집계` or `실패` calls, most tokens first. A period without a call reads `쓴 토큰 없음`. The agents stand below with all three periods. `연결` shows only names and status, the model gateway's among them, or `연결된 서비스 없음`. On `기록`, `한 단계 되돌리기` asks in a dialog on a wide window and in its own row on a phone, and names each value that would go back. `취소` or Escape leaves the settings as they are. `기본 실행 도구`, the choice of the runner that takes new work, is a list of radio cards. A runner goes by its tool, such as `Claude Code`, or by its key when the app does not know the tool; two of one tool carry their keys as well. No history line, no value under it, no question before an undo and no kept change names a model, its address or a command: each says only that it changed, such as `Codex 모델 바뀜`, `quick 별칭 바뀜` or `Codex 명령 바뀜`. A thinking level that alone changed shows both levels. Every runner has its switch, the built-in one and one without a saved model included. A saved model that no run reads, of a runner, a mode or the fallback, raises no warning and puts no amount and no state beside the runner; the notice on `설정` holds only what the settings read itself reports. A runner that is off cannot become the default. A device that is not in the list shows `찾을 수 없음` with `다시 시도` and `기기 목록`. On a read-only device a lock marks each index row whose page has controls it may not use, which is every page but `알림`, `구독 계정` and `사용량`. The page still opens, with its sign-in form and `노드 추가` off. A runner that could not be switched off names the default tool as the reason only when the core does. An offline device says `새 작업을 받지 못함`, above its settings on a phone. When an edited field of an agent changed elsewhere, the first `저장` names the saved value and only a second one replaces it. On `고급` each assignment rule has `삭제`, every rule but the first has `위로`, and a new rule is added on the same page. `기본값` there leads to `기본 실행 도구`. `구독 계정` only shows: its `남은 양` has one line per service, from `GET /quota`, and names no model, no account id, no plan and no limit. The account with the most left speaks for the service, each account counted by its own lowest limit, and of several limits the lowest is shown as `가장 적은 한도`, with its own reset. Below stands one line, `계정 2`, for each account that is used up (`다 씀`), paused (`일시 중지됨`), signed out (`로그인 필요`) or unknown (`확인 못 함`). The only account of a service has a line just when it is paused or signed out, since the service's line says the rest. A used-up account names the last reset of its used-up limits, or none when one of them is not known, and of several the one that is free first speaks. Paused and signed-out accounts never speak for the service; when no other is left it says `쓸 수 있는 계정 없음`. An amount the core does not know, and every amount after a failed read, says `확인 못 함` without a number. When every model of a service is out in `GET /settings/models`, which alone counts five-hour limits, its line says `다 씀` alone, without a reset, a number or a bar, unless `GET /quota` itself reports the used-up limit, an account behind it is not known or its used-up limits have reset since the reading (`확인 못 함`), or every account is paused or signed out (`쓸 수 있는 계정 없음`). An account the core calls `ok` is given no word for it. A known service without an account is listed, as `확인 못 함`, only when a model of it is. When the core could not read the gateway it lists no service, so the page and its row on `설정` say `읽기 실패`; `없음` stands only for a finished read without a service.

The app supports a core of its own release, whatever build of it runs. With a core of an older release a banner under the head of every screen, in the full app and the work-only build, shows `코어 업데이트 필요`, and with a newer one `앱 업데이트 필요`. On a phone, a page that opens over a screen, such as an agent's page or the post composer, covers the banner until the page closes. A core whose version is not read yet or is no LINA version shows neither.

## Sub-features

- `find` checks a synonym, the path and scope of a result, the empty result and Escape.
- `notifications` checks the switch in the profile menu.
- `scheme` checks the light and dark choice in the profile menu.
- `gateway` checks the model gateway's status on `연결`.
- `quotas` checks the line of each service on `구독 계정` and those of its accounts.
- `gateway-down` checks that an unread gateway is a failed read on `구독 계정` and on its row, never an empty list.
- `history-values` checks that a changed alias and command show no value in the history and before an undo.
- `former-models` checks that the removed pages' addresses open `설정` and that their names find nothing.
- `thinking` checks that the runner keeps its model when thinking is set to none or maximum.
- `usage` checks the totals, the rows by use in two periods and the agents, and the connections group.
- `core-version` checks the notice that names which side to update.

## How to get to it (user POV)

Choose `나` on the wide rail or the phone's floating tab bar, then `설정`. The owner's button on `나` also opens a profile menu with `알림`, `모든 기기 알림`, `화면 모드` and `설정`.

## Driving it with verify.mjs

Preconditions: disposable synthetic instance, full app.

- **Notifications.** Run `drive settings`. Check that `홈` has no notification switch. Choose `나` and open the owner's profile. On wide screens the switch has keyboard focus. Use it twice. Check its state and its word after each use, and that no second dialog opens.
- **Scheme.** In the same menu choose `다크`, then `라이트`. Check the page's scheme after each.
- **Notices.** Follow the profile's `설정` row and open `알림`. Check that the push switch is drawn. On a phone use Back before the title to return to `설정`.
- **Find.** On `설정` type `커넥터` into `설정 검색`. Check that a result opens `#/settings/connections` and reads its path. Type a word nothing matches and check `settings-none`. Press Escape and check that the field is empty and the page is still `설정`.
- **Usage and connections.** Open `사용량` and `연결` in turn, from the menu on a wide window and with Back to `설정` between pages on a phone. Check the totals, the connections and `모델 게이트웨이` with `연결됨` at both widths.
- **Usage by use.** Open `#/settings/usage` with `&usage=demo`. Check seven rows, the first `목표 작업` with `미집계 3건`, `54%` and `892,400 토큰`. Choose `오늘` and check `53%` and `40,000 토큰`.
- **No model state beside a tool.** Open `설정`, then `#/settings/runner/codex` and `#/settings/runner/dsh`. Check that no notice stands on any of them, although the saved models of both tools are unusable, and that neither page nor `기본 실행 도구`, `#/settings/default-runner`, reads `꺼짐`, `다 씀` or `남은 양`. Check that `dsh` can be chosen there, and that `구독 계정` still says `다 씀` for `ChatGPT`.
- **Quotas.** On `설정` type `한도` into `설정 검색` and open `구독 계정`, `#/settings/accounts`. Check that `남은 양` has one line for `ChatGPT`, `다 씀` with its reset, and one for `Claude`, `가장 적은 한도 · 남은 양 40%` with its reset, and that no line names a model. Open the page with `&settings=accounts` and check that `ChatGPT` says `쓸 수 있는 계정 없음` over a paused and a signed-out account, that `Claude` keeps its amount over account 1, used up, account 3, signed out, and account 4, `확인 못 함 · 9시간 전 측정 · 남은 양 90%`. Check that `Grok` says `확인 못 함 · 7시간 전 측정 · 가장 적은 한도 · 남은 양 40%`, that `Cursor` says `확인 못 함 · 측정 시각 모름 · 남은 양 55%`, that `Gemini`, without a measurement, and `Antigravity`, whose limits started again unread, say only `확인 못 함`, and that only `Claude` has a bar.
- **Gateway down.** Open `#/settings/accounts` with `&settings=models-down`. Check that `남은 양` reads `읽기 실패` and lists no service. Open `설정` with the same query and check that the row `구독 계정` reads `읽기 실패`.
- **Values in the history.** Change an alias's model and a runner's command from another client. Open `기록` and choose `되돌리기`. Check that the changed values and the question read `quick 별칭 바뀜` and `Codex 명령 바뀜` and that neither new value is on the page. Choose `취소`.
- **Former model pages.** Open `#/settings/models`, `#/settings/fallback`, `#/settings/runner/codex/model` and `#/settings/runner/a%2Fb/model` in turn. Check each time that `설정` opens, the address reads `#/settings` and no row or menu item leads to a models page. Type `용도별 모델` and then `대체 모델` into `설정 검색` and check `settings-none`.
- **Thinking.** Open `#/settings/runner/claude/effort`. Choose `없음`, then `최대`. Check each choice stays selected. Use Back before the title to return to the runner and check that it shows `Claude Code` and `최대`.
- **Core version.** Add `&core=0.0.1-alpha.1.1` to the query and open `#/settings/advanced`: `코어 업데이트 필요` shows. With `&core=0.99.0`, `앱 업데이트 필요` shows. With a nightly of the app's own release, or `&core=unknown`, neither shows.

## Gotchas

Only the disposable core test `tests/core-settings.spec.ts` exercises persistence across reload, a change from another client and a refused write. The synthetic page resets when reloaded. Never run writes on personal settings.

## Not goals

These checks do not issue a chat command, send a notification or connect an account.
