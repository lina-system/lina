# Nodes

The nodes screen lists the work machines that run LINA's work, each with whether it is connected and each tool that has broken on it. One button joins a new node: it asks for a name, shows the one command to run on the new machine, and tells when the node has joined and what it measured about the machine.

## Platforms

- `web`: shipped.
- `mac`: planned (M2).
- `iphone`: planned (M2).

## Intended behavior

- A connected node with a live report shows pressure, available memory, CPU and free GPU count under its name. Offline rows hide stale capacity.

- The screen is `#/nodes`. It is one list, `노드 상태`, with a row for each work node: its name and, under it, its state. The state says `배정 꺼짐` when the node takes no new work, then its room (`사용 가능`, `배정 대기`, `배정 중단` or `디스크 공간 확인 필요`) or whether it is connected (`연결됨`, `연결 끊김`), then each tool that fails and what failed (`탐색 로그인 필요`, `글결 시간 초과`). At its end a connected row shows `연결됨`, or the sign-in of a tool that needs one. A disconnected row says so only in its line. A node that was invited and has not joined shows `참여 대기`. How many tasks a node runs out of its limit (`작업 / 한도`) and whether it takes new work stand on its own page. With no node the screen holds `노드 없음` and the add button. The screen opens no to-do and no card for a failing tool.
- Only a checked `signed_in` reads `로그인됨`. An unchecked result reads `로그인 여부 미확인`. An active request with an ID offers `로그인 취소`. Without an ID the pending button stays disabled. Cancellation leaves the tool ready for a separate retry.
- A wide window keeps the settings menu at the left and a summary at the right: `실행 중인 작업`, `동시 작업 한도` and `연결 끊긴 노드`.
- A node row opens `#/settings/device/<name>`. A wide window shows it beside the menu, whose device list marks it as current. A phone opens a full page. Back returns to the list.
- One button, `노드 추가`, opens the join form. It is off on a device that may not change the settings. The form asks for a name. `코드 받기` asks the core for a single-use code and the form then shows the command `lina-node join <this origin> <code>`, a copy button (`복사`) and how long the code is good for (`10분 동안 유효`). The node is listed at once as `참여 대기`.
- When the machine runs the command, the core says so and the form turns to the joined state: the node's name, `참여함`, and what the node measured: the operating system, the architecture, the processors, the memory and the GPUs. The node's row now reads as a connected node. No reload is needed.
- A refusal is shown in words under the name and the form stays on the name: `이름이 올바르지 않음` (400), `이미 참여한 이름` (409, a node of that name has joined), `맡을 에이전트 없음` (409, no agent can keep the node), and `이 기기에서는 보기만 가능` (403, not the owner's device).
- On a phone use Back or the edge swipe. A desktop dialog closes with `취소`, `닫기`, Escape or a click outside. An invited node stays listed as `참여 대기`.
- A node's page shows its state on one card: the node's name, one line that joins the connection, each failing tool and the last contact (`연결됨 · 탐색 로그인 필요 · 마지막 확인 방금`), and the free memory, CPU and GPUs. On a wide window the card stands under the owner's changes, on a phone over the settings.
- `측정값` lists `운영체제`, `아키텍처`, `할당 방식`, `작업 조건` and `여유 공간`. `할당 방식` is how the node separates runs: `컨테이너 슬롯`, `계정 슬롯` or `기기 전체`, and `확인 안 됨` for a node too old to say it. `작업 조건` reads `macOS 작업만` for a node that takes only work which requires its system, else `없음`.
- `여유 공간` is what the node may still use for work, not the disk's raw free space. With 16 GB or more it reads `사용 가능`. Below that it reads `디스크 공간 확인 필요`, because the core gives the node no work. While running tasks hold the space it reads `배정 대기` instead, and `배정 중단` while the node takes no new work, also when the measurement failed. Without a reading it is `측정 안 됨`. The core gives such a node no work either, so the state card and the node list say `디스크 공간 확인 필요` and `여유 공간 측정 안 됨`, never `사용 가능`.
- An open node page, node list or device list reads the nodes again every 60 seconds while it is visible, and at once when it opens or returns to the front on a reading at least that old, because an ordinary report and a node's silence send no event.
- `앱 권한` lists `화면 기록`, `화면 제어` and `브라우저`, each `허용됨`, `거부됨` or, when nobody checked it, `확인 안 됨`, and `도구 접근` with each tool's last proof. No node measures the browser yet, so it reads `확인 안 됨`.
- A disconnected node shows its last report, also after a reload and a core restart. `도구`, `측정값` and `앱 권한` then say `마지막 값 3시간 전` with the report's own time, or `보고 없음` when the core has none, and nothing reads `사용 가능`. After a core restart that report can be up to five minutes older than the node's last contact. A last report without capacity reads `측정 안 됨`. A node that never reported reads `확인 안 됨` and `측정 안 됨`.
- A waiting node's row also opens its page. A node's page holds its owner's changes, one row each: `노드 이름` and `맡은 에이전트` with `편집`, `토큰` with `교체`, and `노드` with `제거`. They are off on a device that may not change the settings.
- `노드 이름` `편집` opens a form with the name; `저장` saves the trimmed name and the address becomes `#/settings/device/<new name>`. `맡은 에이전트` `편집` lists the agents; a tap saves.
- `교체` and `제거` open a form that reads `<name> · 토큰 교체` or `<name> · 노드 제거` and turns its button on only when the node's name is typed. A new token turns the form into the join sheet with the new command; the node reads `참여 대기` until it joins again. Removal goes back to `#/nodes` without the node.
- A refused change is shown in words in the form and the page stays: `이 기기에서는 보기만 가능` (403), `찾을 수 없음` (404), `이미 있는 이름` (409), `이름이 올바르지 않음` and `없는 에이전트` (400).
- The sidebar's footer shows Nodes next to Settings above the user (sidebar.md). The work-only install has no nodes screen.

## Sub-features

- `nodes-list` the work nodes with their connection and each failing tool
- `nodes-open` a row opens the node's page
- `nodes-facts` a node's page: its state line, measured values and permissions
- `nodes-join` the form: name, command with code and time, copy
- `nodes-joined` the joined state with what the node measured
- `nodes-refused` the route's refusals in words
- `nodes-change` a node's page: name, keeper, new token, removal, and their refusals

## How to get to it (user POV)

- The `노드` row in the sidebar's footer, on a wide window and in a phone's chat list.
- Address `/app/#/nodes`.

## Driving it with verify.mjs

Preconditions:

- `verify.mjs doctor` reports `"healthy": true` for this run.
- The page is `/app/?source=synthetic`: three work nodes, one connected with no failure, one with a tool that needs a login, one offline with a tool that timed out. The synthetic source lists an invited node at once as not joined and joins it 2.5 seconds later.

- **List.** Run `node .agents/skills/verify-lina-app/scripts/verify.mjs drive nodes`. On `#/nodes` three `node-row` rows read, with their lines, `연결됨`, `연결됨 · 탐색 로그인 필요` and `연결 끊김 · 글결 시간 초과`.
- **Sign in.** Open the connected node with no failing tools. Check the two login results, request `글결` sign-in, cancel it and verify `로그인 취소됨`. Press `로그인` again and check the pending state.
- **Open.** The first row's link opens `#/settings/device/<name>`; on a wide window `settings-menu` marks that device as current; the browser's back returns to `#/nodes`.
- **Permissions.** Open the connected node whose tool needs a login. `node-permissions` reads `허용됨` for `화면 기록`, `거부됨` for `화면 제어` and `확인 안 됨` for `브라우저`, and `node-facts` holds `기기 전체`.
- **Last values.** Open the disconnected node. `node-status` reads `연결 끊김 · 글결 시간 초과 · 마지막 확인 3시간 전`, `node-facts` holds `마지막 값 3시간 전`, `컨테이너 슬롯` and `40 GB`, `node-permissions` holds `마지막 값 3시간 전` and reads `확인 안 됨` three times, and the page never reads `사용 가능`. The page's own Back returns to `#/nodes`.
- **Refused.** `노드 추가`, a name a node already has, `코드 받기`: `write-error` reads `이미 참여한 이름`, `node-sheet` keeps `data-step` `naming` and draws no `node-command`.
- **Join.** `노드 추가`, the name `새 노드`, `코드 받기`: `node-command` reads `lina-node join http://127.0.0.1:<port> k7m2-p9x4`, `node-waiting` reads `참여 대기 · 10분 동안 유효`, and a `node-row` `새 노드` reads `참여 대기`. Within 10 seconds `node-sheet` turns to `data-step` `joined`; `node-measured` reads `리눅스 · x86_64 · 프로세서 8개 · 메모리 16 GB · GPU 0개` and the row reads `연결됨`. `window.__linaScene.devices.nodes` holds `새 노드` with `joined` true.
- **Change.** Close the joined form with `닫기` on desktop or Back on a phone. Check that `새 노드` visibly reads `연결됨`. Open that row, select `node-rename`, enter `다른 노드` and press `node-save`. The address is `#/settings/device/<다른 노드>`. `node-renew`: `node-confirm-text` reads `다른 노드 · 토큰 교체` and `node-confirm` is off until the name is typed; then `node-command` reads the join command.
- **Rejoin.** After the renewed node takes its token, its previous poll time remains visible in the record. The form stays on `참여 대기` without measurements until the first new report, then shows `참여함` and the measurements.
- **Remove.** `닫기`, `node-remove`, the name typed, `node-confirm`: the address is `#/nodes` and no row reads `다른 노드`.
- **Phone Back.** The full-page form hides the node list. Invite `대기 노드` and go Back immediately to see its row reading `참여 대기` before the node joins.
- **Footer.** The sidebar feature's footer step opens the screen from the sidebar's footer.
- **Proof.** `verify-runs/$VERIFY_RUN_ID/evidence/nodes/nodes-1280.{png,aria.yml,json}` and `nodes-390.{png,aria.yml,json}`. The last phone screenshot shows the waiting row.

## Gotchas

- The synthetic join takes 2.5 seconds after the invite; a step that reads the joined state waits for `data-step` `joined` instead of a fixed time.
- A page load starts the scene again: the invited node is gone after a reload.
- Node forms use `data-frame="page"` on a phone and a centered dialog on desktop. Wait for the transition before measuring.
- The core lists the node with `joined: false` the moment the invite is made and `joined: true` when the node takes its token. The form waits for `reported: true` because `seenAt` can belong to the previous registration.

## Not goals

- No step in the form for how the node shares its machine; a later issue adds it.
- No removing, renaming or turning off a node on the list itself; the node's page holds those.
- No file machines or the person's own devices on this screen; the settings screen lists them.
