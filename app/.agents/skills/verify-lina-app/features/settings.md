# 설정

설정 shows the work settings the core keeps (`/api/lina/work/settings`) as grouped rows: the default runner and fallback model, each runner with its model and thinking depth, the routing rules, the work and file machines with their caps, the models OCX has on, and the last changes with a one-step rollback. Each control saves as it changes, against the revision the page read last, and the screen follows changes made anywhere (the CLI, another device, an edit of the file) without a reload.

## Platforms

- `web`: shipped.
- `mac`: planned.
- `iphone`: planned.

## Intended behavior

- `설정` is the row at the sidebar's foot, and on a phone a row of the menu behind `메뉴`.
- Top to bottom: the warnings, one orange line each, at most 3 then `외 n개`, naming a model the way the rows and the pickers do (`model-b`, not `anthropic/model-b`); `기본값` (`기본 실행기`, `대체 모델`); `실행기`, one row per runner titled by its model (its key, `omo` or `codex`, is never drawn) reading the effort when it has one, with a `켜기` switch; a runner with no model is a plain `없음` row that opens nothing; `에이전트`, one read-only row per agent the core lists, its name over `<모델> · <생각 깊이>` (the model named as the rows name one, the effort only when the core gives one), or `없음` when it has no model, opening nothing; `배정 규칙`, the rules in order as `<라벨> → <모델>` (with the size when set), then `그 외 → <기본 모델>`; `기기` with `작업 기기` rows `연결됨` or `연결 끊김` and a `켜기` switch, `파일 기기` rows the same and a switch, and `내 기기` rows reading `상태만 봅니다` with no control; `모델` with `켜진 모델 n개`; `기록` with the last 5 changes as `<MM-DD HH:mm> · <앱|CLI|바깥 편집|되돌리기> · <what changed>`, `모든 기록` and a red `한 단계 되돌리기`; then `설정 <rev>` small and grey.
- `<what changed>` names the first thing a revision changed, then `외 n개` for the rest: a device or runner added or removed whole (`build-a 추가`, `<모델> 추가`, and `작업 모델 삭제` for a runner the list no longer holds), a field with its new value (`모래톱 동시 작업 2`, `<모델> 모델 <모델>`), a rule added, removed or changed, named by its label (`검토 · M 규칙 추가`, `문서 → <모델>`) or `배정 규칙 순서`. A revision that writes a whole section (the first one writes `기기` and `실행기` at once) names the first device in it, never a bare section word.
- A picker pushes a list and saves on the choice. `기본 실행기` lists only runners that are on. A model picker lists only the models OCX serves, grouped by service (`Claude`, `ChatGPT`, `Gemini`, `Grok`, others as the core names them), each with `남은 양 n% · n시간 후` (`n일 후` from a day on), a red `다 씀`, or a grey `확인 못 함`. `생각 깊이` lists only the chosen model's efforts. `접근 권한` reads `읽기만`, `작업 폴더 쓰기`, `전체`. A runner's own `대체 모델` adds `기본값 따름`. A runner's page shows no command line: the runner's program is an internal name. A history row's second line is the device the change came from, never the owner's id or the CLI's `local`; the screen draws no revision (`설정 r3` is never shown).
- A work machine's page has the stepper `동시 작업` and the switches `저장소 작업` and `빠른 머신`; a file machine's has the stepper `동시 작업` only.
- `편집` on `배정 규칙` turns into `완료` and shows a delete button and up and down buttons on each rule and a `규칙 추가` row; a new rule takes a label, an optional size `S`, `M` or `L`, and a runner, and goes last. Edit mode persists across navigation inside 설정, at both widths: opening `규칙 추가`, a runner or a machine and coming back finds the rules still in edit mode. It ends with `완료`, or when the page leaves 설정 for another screen.
- `한 단계 되돌리기` asks once in a sheet (`이전 설정으로 되돌립니다. 되돌리기도 기록에 남습니다.`, `이전 설정으로 되돌리기`, `취소`): a bottom sheet on a phone, a small dialog on a wide window. The rollback becomes a new revision, so a second one undoes the first.
- Changes made while a write is on its way wait behind it and go one at a time, each against the revision it was drawn over (the page's own writes move it on). When the core refuses a change because the settings changed since the page read them, or another device's revision is read before a waiting change goes, that change and every one after it are not sent: every control goes back to the newest settings, the other device's change stays, and one toast reads `다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다`, without `되돌리기`. A change it refuses otherwise (invalid 422, too many 429, or no answer) puts that control back and shows the reason once, under its row; every change waiting behind it is not sent either (each was drawn over the refused one), and the controls go back to the settings as the core has them. A waiting change goes only once every change before it was taken.
- A settings change from anywhere else (another device's write, or OCX's new state of a model, which the core announces the same way) reads the settings, their history and the model list again, so the warnings follow the new models.
- When the core could not read OCX (the models view or the settings view carries `errors`, and the models are its last good list), one grey line at the top reads `모델 상태 읽기 실패 · <HH:mm> 기준` (the view's time). Every model row reads a grey `확인 못 함` instead of what is left. Each model warning ends with ` · <HH:mm> 기준`. This holds on the settings screen and on the model pages (`모델` and `대체 모델` pickers, the models list).
- Rows with a switch beside them (runners, work and file machines) open their page by the row but draw no `›`: the switch takes the place where the chevron would go. Rows with no switch (`기본값`, a runner's pickers, `켜진 모델 n개`, `모든 기록`) draw the `›`.
- On a device that may only read the settings, no switch shows: each state reads `켜짐` or `꺼짐` as text where the switch would be. Every other control on the screen and on every page it pushes is disabled on its own and drawn grey (text boxes, choices and buttons go to half opacity, the pointer says no), also when the page is opened by its address (`#/settings/rule-new` shows `라벨`, `S`, `M`, `L`, the runners and `추가` all disabled); only the way back stays live. `편집` on `배정 규칙` is hidden, not disabled. `한 단계 되돌리기` is gone, and rows that only open a picker (`기본 실행기`, `대체 모델`, a runner's `모델`, `생각 깊이`, `접근 권한`, `대체 모델`) show their value with no `›`. Rows that open something to read (a runner, a machine, `모든 기록`, the models) still open it. The synthetic scene is writable; only `&settings=readonly` is not.
- Settings never written show the defaults, and `한 단계 되돌리기` is disabled.

## Sub-features

- `settings-line` puts `설정` at the sidebar's foot and in a phone's menu
- `settings-warnings` lists what does not run now, in orange, at most 3 then `외 n개`
- `settings-defaults` picks the default runner and the fallback model
- `settings-runners` turns runners on and off and picks each one's model, thinking depth, access and fallback
- `settings-agents` shows each agent's model and effort, read-only
- `settings-rules` lists, reorders, deletes and adds routing rules
- `settings-devices` turns machines on and off and steps their caps; a person's device is read-only
- `settings-models` lists OCX's models by service with what is left and when it resets
- `settings-history` lists the last changes and rolls back one step after one question
- `settings-refused` handles a stale write (412) and a refused write (422)
- `settings-readonly` disables every control where the device may only read

## How to get to it (user POV)

- Choose `설정` at the sidebar's foot on a wide window, or in the menu behind `메뉴` on a phone.
- Address `/app/#/settings`. Each list it pushes has its own address:
  - `#/settings/default-runner`: the `기본 실행기` picker.
  - `#/settings/fallback`: the default `대체 모델` picker.
  - `#/settings/runner/<id>`: a runner's page (switch and its pickers), titled by that runner's model; for example `#/settings/runner/codex`.
  - `#/settings/runner/<id>/model`, `#/settings/runner/<id>/effort`, `#/settings/runner/<id>/access` and `#/settings/runner/<id>/fallback`: that runner's `모델`, `생각 깊이`, `접근 권한` and `대체 모델` pickers.
  - `#/settings/device/<id>`: a machine's page (switch, steppers, switches), or a person's device read-only.
  - `#/settings/rule-new`: a new rule, from `규칙 추가` in edit mode.
  - `#/settings/models`: the models OCX has on, from `켜진 모델 n개`.
  - `#/settings/history`: every kept revision, from `모든 기록`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`, the synthetic scene: runners `omo`, `codex` and `dsh` (drawn `model-a`, `model-c`, `model-d`); rules labelled `문서` and `급함 · S`; models `model-a` and `model-b` (Claude) and `model-c` (ChatGPT, out of quota) on, `model-d` off; machines `모래톱`, `솔방울`, `징검돌` and the person's `나침반`; three revisions. `&settings=stale` makes another device write just before the page's first write, `&settings=race` just after it lands; `&settings=readonly` makes this device read-only; `&settings=ocx-down` serves the models as the last good list, read 7 minutes before, with an `ocx` error; `&settings=many-warnings` gives `omo` and the default fallback `model-d` (off), so four models are warned about. Without a `&settings=` variant the scene is writable.
- `window.__linaScene` is a read-only copy of the scene (changing it changes nothing). Another device or OCX acts through `window.__linaSettingsElsewhere`: `write(patch)` writes a merge patch as the owner on `먹물` with the core's checks and answers `{ ok, rev }` or `{ ok: false, detail }`; `model(id, { state, left, resetAt })` changes what OCX says of one model. Both emit the `settings` change event another device's write would, and the settings view and the models view both read the changed scene.

- **Open the screen.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive settings`. From `#/`, choose `설정` at the sidebar's foot (wide) or in the menu (phone): the screen is titled `설정`.
- **Read the groups.** Two orange warnings, `model-c 모델의 쿼터가 다 찼습니다 · 다음 실행은 model-b로 갑니다` and `model-d 모델이 꺼져 있습니다 · 다음 실행은 model-b로 갑니다`, the fallback written as the `대체 모델` row writes it (`model-b`); runners `model-a` (`높음`), `model-c` (`보통`), `model-d`; agents `Pesk` (`model-a · 높음`), `Mirel` (`model-c · 보통`), `Quenna` (`없음`); rules `문서 → model-c`, `급함 · S → model-d`, `그 외 → model-a`; `모래톱` `연결됨`, `솔방울` `연결됨`, `물레방아` `연결 끊김`, `징검돌` `연결됨`, `나침반` `상태만 봅니다` with no switch; `켜진 모델 3개` and no foot line under the models; three history rows, `… · 바깥 편집 · 모래톱 동시 작업 2 외 1개`, `… · 앱 · model-c 모델 model-c`, `… · CLI · 모래톱 추가 외 9개`, none ending in a bare section word; no revision line.
- **Toggle.** Press `솔방울 켜기`: it turns off at once, the revision (`data-revision`, never drawn) moves to `r4`, the first history row reads `… · 앱 · 솔방울 끔`, and the page's copy of the settings has `솔방울` off, written with If-Match `r3`.
- **Picker.** Open `model-c · 보통`, then `모델`: the list has `Claude` (`model-a · 남은 양 72% · 3시간 후`, `model-b · 남은 양 40% · 2일 후`) and `ChatGPT` (`model-c` with a red `다 씀`), and no `model-d`. Choose `model-a`: the check moves to it, and the runner reads `model-a · 보통` back on the settings screen.
- **Stepper.** Open `모래톱`: press `동시 작업 늘리기`; the value reads `3` and the settings copy has cap 3. Press `빠른 머신`: it turns off.
- **Rule edit.** Press `편집`: it reads `완료`. Press `문서 → model-c 아래로`: the order becomes `급함 · S → model-d`, `문서 → model-c`. Delete `급함 · S → model-d`. Open `규칙 추가`, type `검토`, press `M` and `model-d`, then `추가`: back on the settings the list ends with `검토 · M → model-d`, and the rules are still in edit mode (`완료`, `검토 · M → model-d 삭제` shown). Press `완료`: it reads `편집` and the buttons go.
- **Refused write (422).** Press `model-a 켜기`: the switch comes back on and the line `worker.default_runner: runner 'omo' is off` shows under the row.
- **Refused, with a change waiting.** Tap `model-a 켜기` and `징검돌 켜기` in one go: the core refuses the first (422); the line `worker.default_runner: runner 'omo' is off` shows once, under `model-a`'s row; `징검돌` comes back on; only the refused write was sent; and the settings copy has `징검돌` on.
- **Rollback.** Press `한 단계 되돌리기`: the sheet asks `이전 설정으로 되돌립니다. 되돌리기도 기록에 남습니다.` with `이전 설정으로 되돌리기` and `취소`, and no button named `되돌리기`; `취소` closes it and writes nothing; press it again and `이전 설정으로 되돌리기`: the revision goes up by one and the first history row reads `… · 되돌리기 · …`. On a phone the sheet spans the window's width at its bottom edge.
- **Stale write (412).** Open `/app/?source=synthetic&settings=stale#/settings` and press `모래톱 켜기` once, with one raw DOM click (`element.click()` in the page): the toast reads `다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다` with no `되돌리기`, `모래톱` stays on, `솔방울` reads `연결됨`, the revision (`data-revision`) is `r4`, and the page sent exactly one write, refused with If-Match `r3`. The proof is the revision `base` in the scene's history: after r3 there is only `r4` drawn over `r3` by `먹물`, nothing by `나침반` (this page). There is no If-Match log on a live core to read.
- **Queued changes.** Open `/app/?source=synthetic&settings=race#/settings`, press `편집`, then `문서 → model-c 아래로` and `급함 · S → model-d 삭제` in one go: only the first is sent (If-Match `r3`); the toast reads `다른 곳에서 먼저 바뀌었습니다 · 새로 읽었습니다`; the rules read `급함 · S → model-d`, `문서 → model-c`, `그 외 → model-a`; `솔방울` reads `연결됨`; the revision (`data-revision`) is `r5`. The proof is the revision `base`: `r4` drawn over `r3` by `나침반` (this page), `r5` over `r4` by `먹물`, and no `r6`, so the queued delete never went.
- **Models not read.** Open `/app/?source=synthetic&settings=ocx-down#/settings`. The first line is the grey `모델 상태 읽기 실패 · <HH:mm> 기준`, with the time of the scene's last good read. Both warnings end with ` · <HH:mm> 기준`. Open `model-c · 보통`, then `모델`: the line shows again, and the models read `model-a · 확인 못 함`, `model-b · 확인 못 함`, `model-c · 확인 못 함`.
- **Warning cap.** Open `/app/?source=synthetic&settings=many-warnings#/settings`: three orange warnings, then `외 1개`.
- **Model warnings follow a change elsewhere.** Open `#/settings` (two warnings, `model-c …` and `model-d …`). Call `__linaSettingsElsewhere.write({ worker: { runners: { dsh: { model: "anthropic/model-a" } } } })`: the `model-d` warning goes and `model-c …` stays. Call `__linaSettingsElsewhere.model("model-c", { state: "ok", left: 55, resetAt: null })`: the `model-c` warning goes and the warnings group with it. The page is the same load throughout.
- **History of changes made elsewhere.** Open `#/settings` and write through `__linaSettingsElsewhere.write`, one at a time: `docs`'s runner to `dsh` in place (the whole `worker.routing` list, with only that rule changed), a work machine `build-a`, `솔방울: null`, a runner `gem`, `gem: null`. After each the first history row ends `· 앱 · 문서 → model-d`, `build-a 추가`, `솔방울 삭제`, `model-b 추가`, `작업 모델 삭제`; the rules start `문서 → model-d`, and `작업 기기` lists `build-a` and no `솔방울`.
- **Read-only.** Open `&settings=readonly`: no grey read-only sentence shows, no switch shows and `모래톱` reads `켜짐`, every button is disabled, `편집` is not there, `한 단계 되돌리기` is gone, the `기본값` rows have no link and no `›`, and nothing is written. Then open `/app/?source=synthetic&settings=readonly#/settings/rule-new` directly: no button or input on the page is enabled, and `라벨` is disabled at half opacity.
- **Writable scene.** Open `#/settings` with no variant: no read-only line, every switch and `한 단계 되돌리기` enabled, both `기본값` rows open their pickers.
- **Phone rules.** At 390 wide the screen, a machine's page, a model picker and the rollback sheet keep every hit area at least 44x44 and every text at least 13 px.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/settings/settings-1280.{png,aria.yml,json}` and `settings-390.{png,aria.yml,json}`.

## Gotchas

- Writes go to the page's copy of the scene; every step that needs the scene as it started opens the page fresh.
- In the stale-write and queued-changes steps, press with a raw DOM click in the page (`page.evaluate(() => element.click())`), once per control. The 412 reloads the settings and puts the switch back; Playwright's `.click()` on a switch that moves back under it retries and writes a second time, against the revision just read, which the core takes.
- On a live core (a read-only pass), never press `이전 설정으로 되돌리기` (README, Never press): it writes a new revision of the owner's settings. `되돌리기` is the owner-record undo; 설정 has no button by that name.
- The screenshot after the last step at 1280 is the writable scene; the read-only screen is the step before it.
- The refused-with-a-change-waiting step taps twice in one script turn, like the queued-changes step. A 429 or a dropped connection is not in the synthetic scene; the unit tests in `src/settings.test.tsx` hold them.
- The queued-changes step taps twice in one script turn: two taps by Playwright one after another let the first write and its read finish in between, and then nothing waits.
- Turning `omo` off is refused because `omo` is the default runner: choose another default runner first to turn it off.
- The models list is read at most once a minute and again after each write; a drive is too short to see the minute.
- A model the settings name that OCX has off is not in the picker: the runner's row reads its id, and a warning names it.

## Not goals

- No import button and no editing of the settings file as text.
- No turning models on or off: that is OCX's.
- No caps or switches for a person's own device: it only shows its state.
- No undo of a single change from the toast: the one way back is `한 단계 되돌리기`.
