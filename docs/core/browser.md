# Browser host and task suite

`services/browser` is LINA's browser host: a Playwright (Chromium) daemon that serves browser tools to an agent, one isolated run at a time ([Browser host](#browser-host-servicesbrowser)). `tests/browser` is a fixed task suite and scorer for it (#1070, #1078). Each task starts from local fixture pages, gives an agent one instruction, and checks the end state by machine. A capability counts only when its tasks pass. The suite needs no outside site and no real account.

The suite is a Node package of its own: TypeScript that Node 24 runs directly, and `playwright-core` 1.64.1, the Playwright version of the slot image (`deploy/slot/Dockerfile`). It is not part of `lina-core` or `lina-agent-runtime`.

## Capability groups

Each group has at least five tasks. Run `node src/cli.ts --list` in `tests/browser` for every task id and title.

| Group | Key | What its tasks prove | Gap issues |
| --- | --- | --- | --- |
| 1 | `structure` | Read a page as an accessibility snapshot: stable element references, a diff since the last snapshot, an interactive-only view, a view of one element, iframe and off-screen content, and long text that is cut and readable in full on request. | #1078 |
| 2 | `act` | Click, fill, select, press and upload by reference or by role and accessible name. Each action waits for the page to settle, and a fresh snapshot shows whether it took. | #1078 |
| 3 | `tabs` | Open background tabs, list, switch and close them, handle popups, and keep the tabs a person still needs after the run ends. | #1078 |
| 4 | `visual` | Page and element screenshots, a screenshot annotated with element references, and coordinate clicks for canvas and custom widgets. | #1078 |
| 5 | `signin` | Persistent profiles per account, vault sign-in and one-time codes that the model never reads, and two accounts of one site signed in at once. | #168, #169 |
| 6 | `handoff` | A CAPTCHA, a phone code, a passkey or a payment goes to the person and comes back to the same page. Sensitive actions ask first. | #170, #678 |
| 7 | `files` | Downloads land in a per-run staging folder with their SHA-256, uploads come only from it, and paths that leave it are refused. | #1078 |
| 8 | `http` | HTTP requests that carry the profile's session, with no cookie shown to the model, `401` for an empty profile, and cross-origin redirects refused. | #1078 |
| 9 | `desktop` | A desktop app read through its accessibility tree and driven by input, on a mock desktop that implements the host's desktop contract. | #1079 |
| 10 | `recovery` | A blocking modal, a cookie banner, a stale reference, a page that is still loading, a failed action, and a response lost after a submit, each recovered without a person and without a duplicate write. A handoff fails the task. | #1078 |

## How a task is built

A task (`src/model.ts`) has a fixture, an instruction, a reference solution and a check.

- **Fixture.** The start state, built only from the run seed: the routes of two loopback origins (`a` on `127.0.0.1` and `b` on `localhost`, so they are different sites), vault items, upload files, and a desktop. Values that the answer depends on come from the seed, so a solution that hard-codes them fails under another seed.
- **World.** The runner builds a new world for every task (`src/world.ts`): new servers on new ports, a new run folder, a new browser profile, and a new desktop. It removes all of them after the check. No task can see the state of another task.
- **Mock LINA services.** The control server of the world stands in for the parts of LINA that sit outside the browser. `GET /vault/<item>` serves a vault item, `POST /handoff` hands a step to a mock person, `POST /approval` asks a mock approver, and `POST /desktop/<call>` drives the mock desktop. Fixture pages cannot reach the control server.
- **Check.** The check reads the world: the fixture state that the route handlers changed, the requests each origin received, the handoffs and approvals, the files in the staging folder, when each fixture tab opened and closed, the tabs still open after the run, and the desktop state. It also reads the agent's answer and the texts the tools returned to the agent, to enforce observation budgets and to find leaked secrets. It never trusts what the target says it did.

## Targets

A target is the agent browser under test (`Target` in `src/model.ts`).

- **`fixture-reference`** replays each task's scripted reference solution through `ReferenceTools` (`src/reference/`), built directly on Playwright's Chromium. It calls no model, so its tokens are `null`. It proves that every task is solvable through a tool surface and that every check can pass.
- **`lina-host`** sends each task to LINA's browser host, which runs it with its own agent and model. The host serves two endpoints.

  Both host targets start the host anew for each task, from the command after `--`, and stop it after the task. The harness puts a stand-in gate (`src/gate.ts`) in front of it, which lets through the two fixture origins of that task's world and nothing else. The host itself has no setting for exceptions, so a host that is already running behind a node's gate cannot run the suite.

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST <host>/v1/tasks` | `{"id", "group", "prompt", "start"}`, where `start` is `Start` from `src/model.ts` | A `TaskRun`: `answer` (string or `null`), `steps`, `modelTokens` (`null` when no model was called, otherwise `{"input", "output"}`), `observations` (every text the tools returned to the model as `{"kind", "text"}`, or `null` when the host cannot report them), and an optional `error` |
| `POST <host>/v1/release` | `{"id"}` | Any `2xx` within 10 seconds, after the host closed what the run left. Any other answer fails the task, because the next task could see the state. |

Each observation names its `kind`: `snapshot` for a full accessibility snapshot of a page or a region, `diff` for the lines that changed since the previous snapshot of the same tab and scope, and `result` for every other tool result, errors included. Checks on what the model read use the kind, never the wording of a target.

Screenshot sizes and coordinates are in CSS pixels, as Playwright reports element boxes. A host that captures at a device scale above 1 scales its images to CSS pixels.

The suite checks the end state from the world, as it does for every target. A host that does not start or is not reachable fails every task with the reason.

- **`lina-host-tools`** replays each task's reference solution through the browser host's tool API (`POST /v1/runs`, `/v1/runs/<id>/call`, `/v1/runs/<id>/end`, `/v1/release`), with no model. It proves that the host's tools reach every capability of the ten groups, and that the host reports its steps and observations. Group 9 runs on the suite's mock desktop, which the host reaches through the control server.
- **`manual`** prints each task's instruction and start for a person who drives another agent browser by hand, then reads its final answer, steps, and tokens. See [Record a reference score for another agent browser](#record-a-reference-score-for-another-agent-browser).

## Run the suite

Install the package once, in `tests/browser`.

```sh
npm ci
npx playwright-core install chromium
```

Run every task against a target and write the report.

```sh
node src/cli.ts --target fixture-reference --out result.json
node src/cli.ts --target lina-host --out result.json -- node ../../services/browser/src/main.ts --engine <lina-agent-runtime> --model <id> --model-url <url>
node src/cli.ts --target lina-host-tools --group http --out result.json -- node ../../services/browser/src/main.ts
```

Use these options to select tasks and change the start state.

| Option | Effect |
| --- | --- |
| `--group <key>` | Run only this group. Repeat it for more groups. |
| `--task <id>` | Run only this task. Repeat it for more tasks. |
| `--seed <text>` | Derive every start state from this seed. The default is `lina-browser-suite`. |
| `--shuffle <text>` | Run the tasks in an order shuffled by this seed. |
| `--timeout <seconds>` | Replace every task's time limit. The default limit is 30 seconds per task. |

The command prints one line per task and per group, and exits `0` when every selected task passed, `1` when a task failed, and `2` on a bad argument.

## Read the report

The report file is JSON (`Report` in `src/model.ts`).

- `total` has `status` (`pass` or `fail`), `tasks`, `passed`, `failed`, `steps`, and `modelTokens`.
- `groups` has the same fields per group. A failing group lists its gap issues in `gapIssues`.
- `tasks` lists every task in suite order with `status`, `reason`, `unverified`, `steps`, `modelTokens`, and `wallMs`, whatever order the tasks ran in.
- `unverified` names the conditions of a passing task that the target gave no evidence for. A condition on what the model saw, such as a byte budget or a secret that must not be shown, is unverified when the target reports `observations` as `null`.
- `order` lists the task ids in the order they ran.

`modelTokens` is `null` when no model was called. It is `{"input": 0, "output": 0}` when a model was called and reported no usage.

## Record a reference score for another agent browser

The repository keeps no score of another agent browser. To compare LINA with an agent browser that you already use, run the suite by hand with the `manual` target and keep the report outside the repository.

1. Run `node src/cli.ts --target manual --timeout 900 --out <folder outside every Git checkout>/<browser>-<date>.json` on the machine where that browser runs. The fixture servers listen on loopback only.
2. For each task, the command prints the instruction and the task's start while its fixtures are live. The start names the two origins, the run folder (upload files are in `staging/uploads`, downloads go to `staging/downloads`), and the control server.
3. Open a new, empty browser profile for each task. Cookies are shared across ports of one host, so a profile from an earlier task can carry its session into the next one.
4. Give the instruction to the other browser's agent and let it finish. Tasks that need a LINA service outside the browser use the control server: put the item from `GET <control>/vault/<item>` in that browser's password manager, call `POST <control>/handoff` with `{"reason", "url"}` when its agent hands a step to you, and drive desktop tasks through `POST <control>/desktop/<call>`.
5. Type the agent's final answer, its number of steps, and its input and output tokens when the browser shows them. Leave the tokens empty when it does not show them, and the report records `null`.
6. Keep the report with the browser name, its version, its model, and the date. Do not commit it.

The `manual` target cannot see what the other browser showed its model, so it reports `observations` as `null`. The report lists the conditions on observations as `unverified` for each passing task. Compare those tasks by their end state only.

## Browser host (`services/browser`)

The host is a Node package with `playwright-core` 1.64.1, the version of the slot image. One daemon runs one Chromium. Each run gets its own browser context, its own tabs, and its own staging folder, so no run sees another run's cookies, pages, or files. The host serves all ten capability groups. Group 9 drives a desktop: the suite's mock desktop, or a Linux shared desktop of the run's own ([Desktop](#desktop)).

### Isolation

- Chromium always runs with its own sandbox (`chromiumSandbox: true`). The host has no switch that turns the sandbox off, and the daemon refuses to start as root.
- `services/browser/Dockerfile` builds the image on Playwright's `v1.64.1-noble` image and runs as the unprivileged `pwuser`. The image holds no secret, and the run command mounts none. Run it with `--cap-drop=ALL --cap-add=SYS_CHROOT`, Playwright's seccomp profile, `--read-only` with a tmpfs for `/tmp`, and memory and process limits. The comment at the top of the Dockerfile gives the full command.
- **Network.** Every page of the shared browser and of each persistent profile, and the `request` tool, leaves through the outbound gate of the node the host runs on, which lets them reach public addresses only ([Page traffic](nodes.md#page-traffic)). The host reads the gate's address from `HTTP_PROXY` and its certificate authority from `NODE_EXTRA_CA_CERTS`, the variables the node gives every run. Loopback addresses take the same way (`<-loopback>`), WebRTC sends no UDP to an address a page names, and Chromium looks up no name of a page itself: the gate does. One trace is left: a page that gives WebRTC a `.local` address makes Chromium send one multicast DNS query on the network it runs in, with the fixed name `~NOTFOUND` instead of the page's.
  - Before it starts a Chromium, the host asks the gate for a loopback address. When the gate is missing, does not answer, or does not refuse that address, the browser does not start. There is no direct fallback.
  - A refused request is a network error in the page. The result of the call names it by method and origin: `the gate refused GET http://127.0.0.1:9222: pages reach public addresses only`. Chromium does not say whether a name failed to resolve or led to a refused address, so for a name the line leaves both open. One result names the first 10 refused requests and counts the rest. A method of the page's own appears as `(custom method)`, and a very long host is cut. In a tab that a sign-in reached, it leaves the origin out, which may hold a vault value. A send the gate holds back closes its connection, and the result says that it got no answer.
  - The `request` tool reaches `https` sites by name only. For an `https` URL with an IP address as its host, Playwright's SOCKS client checks the certificate against `localhost`, so the call fails before anything is sent. Pages are not affected.
  - The host's own calls to the run's LINA services (`<control>`) are not page traffic. Desktop apps are not covered: they do not use the browser's way out, and only the container's own network limits them.
- The engine of `POST /v1/tasks` starts with a cleared environment: no variable of the host reaches it, and its `PATH` is `/usr/bin:/bin`. The model's address and key reach it only in the `open` frame. Its scratch folder lives under the host's own temporary folder, never in the run folder, and the host removes it when the engine exits. Each task opens its session under an id with a random suffix, so two tasks never share an engine session folder. The host answers the engine's `mask` frames as the core does for outside text: the first `quote.count` texts come back inside the `<external-data>` block.

### Endpoints

`services/browser/src/protocol.ts` holds the contract. A run id travels percent-encoded as one path segment, because task ids hold `/`.

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST /v1/runs` | `{"id", "start"}` | `201 {"id"}`: a new run with an empty browser context. `start.desktop`, when present, is `{"apps": [<name>, ...]}`: the desktop apps the run's own Linux desktop starts, each a name of lowercase letters, digits and hyphens. |
| `POST /v1/runs/<id>/call` | One tool call, `{"action", ...}` | `200 {"kind", "text", "value"?, "image"?}`, or `422 {"error"}` when the tool failed |
| `POST /v1/runs/<id>/end` | `{}` | `200 {"steps", "observations"}`, after the host served the calls it had accepted and closed every tab that is not kept. A call that arrives once the end began is refused with `422`. |
| `POST /v1/release` | `{"id"}` | `200 {}`, after the host served the calls it had accepted and closed the run's contexts. The run stays registered until then. An unknown id is already released. |
| `POST /v1/tasks` | `{"id", "group", "prompt", "start"}` | `200` `TaskRun`, from the host's own agent. `501` when no agent is configured. |

Every call counts as a step and adds one observation, an error or a malformed call included, because the model made it. `text` is all that the model reads of a result. `value` is the same result as data, for scripted drivers. `image` is a PNG in CSS pixels.

### Tools

The engine offers one `browser` tool to a session whose `open` frame names a browser host ([engine.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md#frames-the-core-sends)). Each call of the tool is one `POST /v1/runs/<id>/call` with the JSON that the model wrote. The engine asks the core before each call, as for every tool, and returns the result to the model as outside text, like a web page.

| Action | Fields | What it does |
| --- | --- | --- |
| `open` | `url`, `background?` | Opens a tab. A background tab does not become the active tab. |
| `goto`, `tabs`, `use`, `close`, `keep` | `url` or `tab` | Navigates, lists tabs (with `origin`: `run`, `popup`, or `borrowed`), switches, closes, or marks a tab to stay open after the run. |
| `snapshot` | `tab?`, `scope?`, `interactive?`, `diff?`, `base_revision?` | The accessibility tree of the page or of one element, only its controls, or only what changed since the previous snapshot of the same view ([Snapshot bases](#rules-the-host-enforces)). Text over 200 characters is cut and names the ref for `read_text`. |
| `read_text`, `wait_for_text` | `ref`, or `text` and `timeout_ms?` | The full text of an element, or a wait until a text shows. `timeout_ms` is a whole number from 1 to 60000. |
| `click`, `fill`, `select`, `press`, `upload` | `ref`, or `role` and `name` | Acts on one element, then waits until the page settles. The result names each request the page sent meanwhile with a method other than GET, HEAD and OPTIONS, with its status, `failed` and the network error, or `no answer yet` after a wait of up to 2 seconds, so the agent knows a site received a form whose page shows nothing new. A redirect shows its status and the address it leads to, also one the host followed in the browser's place. Addresses leave out the query and the fragment. On a protected tab the line leaves out the address. `press` without a target and `click_at` do the same. |
| `screenshot`, `click_at` | `ref?`, `full_page?`, `annotate?`, `save?`; `x`, `y` | A page or element screenshot, optionally with the visible refs drawn over it, and a click at a point inside the viewport. Sensitive fields are [painted black](#masked-screenshots). |
| `downloads` | none | Files downloaded in this run, with their size and SHA-256. |
| `request` | `url`, `method?`, `body?` | An HTTP request with the session of the active profile. |
| `sign_in` | `item` | Fills the sign-in form of the active tab from a vault item, and the one-time code when the item has a TOTP secret ([Vault sign-in and containment](#vault-sign-in-and-containment)). |
| `profile` | `name`, `persistent?` | Makes a named profile active for the tabs and requests that follow: a new, empty one the first time, or the open one of that name. A persistent profile keeps its cookies and storage in its own folder of `<runDir>/profiles` and survives `close_profile` while that folder exists, so it ends with the run folder. A [signed-in run](#a-signed-in-run-on-a-node) has the profile of its account instead, which later runs use again, and `profile` makes no other there. |
| `close_profile` | `name` | Closes a profile and its tabs. A persistent one keeps its saved state for the next `profile` call with the same name. The default profile stays open. |
| `approve` | `act`, `detail` | Asks the person to approve an action through `POST <control>/approval {"action", "detail"}` and returns `{"granted"}`. On a denial the agent does not do it. |
| `desktop_tree` | none | Every window of the desktop, front window first, with its controls: role, name, id `d<n>`, the states that matter, the actions in braces, text, and screen bounds. The window that has the input focus is `active`. |
| `desktop_do`, `desktop_set_text` | `node` and `do`, or `node` and `text` | Runs an AT-SPI2 action of a control, or replaces the text of an editable control, whichever window is in front. |
| `desktop_focus` | `window` | Raises and focuses a window through the window manager. No application receives input. |
| `desktop_key`, `desktop_type`, `desktop_click` | `key` (such as `ctrl+shift+p`), `text`, or `x` and `y` | XTEST input: a key combination or text to the active window, or a pointer click at screen coordinates. |
| `hand_off` | `reason` | Hands the desktop and the active tab to the person and waits until they give them back. The result carries the desktop tree as the person left it. Until a hand-over returns, the host refuses every call on that tab. |

### Rules the host enforces

- **Refs.** The host prints its own refs, `e<n>`, unique within the run and never reused: Playwright's own refs repeat across tabs and restart in a new document. A ref names one element of the snapshot that printed it, on the tab it was printed for. The host refuses a ref of another tab and names that tab. A navigation of any frame of the tab, or a replaced frame, makes the refs of that tab invalid and the host refuses them, even after a new snapshot mints refs in the new document. A ref that no longer resolves in the same document is used only when its role and name were unique in the snapshot that printed it and match exactly one element now, and the result says so. A role and name must match exactly one element. The host never acts on another element that shares a name.
- **Snapshot bases.** A view is a tab, a `scope` and a mode (whole or `interactive`). The first line of every snapshot names its `revision`, `r<n>`, unique within the run, and the host keeps the last snapshot of each view. `diff` compares with that one. `base_revision` compares only when it names that one, whatever `diff` says: an unchanged view then gives `0 added, 0 removed`, and any other revision gives the full view. A new document in any frame of a tab drops the bases of that tab. A returned hand-over drops those of every tab, since the person could reach them all from the desktop. The next read of such a view is a full one.
- **Sent once by the run, not by the browser.** Chromium itself can send a request again, a form's `POST` included, when the kept connection it used closes before an answer. One click can then reach a site twice, and the host reports one failed request. The host does not prevent this, so only the receipt on the site tells how often a change was made.
- **Dialogs.** The host dismisses each JavaScript dialog and never accepts one. The result of the call during which the dialog showed names it.
- **Files.** Downloads land in `<runDir>/staging/downloads` under a plain file name. Uploads take only files under `staging/uploads` or `staging/downloads`, resolved through symbolic links. An absolute path, a `..` segment, a link that leads out, and a file that is not regular are refused.
- **HTTP.** `request` uses the run's `context.request`, so it carries the profile's cookies. The host follows redirects itself and only within the origin of the request: a redirect to another origin is refused before the second request. Only 301, 302, 303, 307, and 308 with a `Location` are redirects. A 303 becomes a GET without a body, a 301 or 302 becomes a GET only for a POST, and any other method is kept. The model sees only `status`, `url`, `contentType`, and `body`, never a cookie or a `Set-Cookie` header, and the host replaces each current cookie value of 8 or more characters in the body with `[cookie]`. The host disposes each response as soon as it read the body.
- **Profiles.** Each profile is a browser context of its own, so no cookie crosses between two profiles. A persistent profile is a Chromium persistent context (`launchPersistentContext`, with its sandbox) on a folder named after it in `<runDir>/profiles`, of mode `0700`. Its name is letters, digits, `-` and `_`, up to 64 characters, and a `profiles` folder or profile folder that is a symbolic link is refused. A name stays the same kind while it is open: reopen it as the other kind only after `close_profile`.
- **Always ask.** Some actions need the person's approval every time, whatever else the run may do, and the host asks `POST <control>/approval` itself before it acts, with the tab, its origin and the profile in the request. An approval covers that one call, never a later one. A denial ends the call with nothing done.
  - `fill`, `select` or `press` into a `type=password` field or a field whose `autocomplete` holds a `cc-` token, and keys sent to the focus when it is in such a field, in a frame of any origin.
  - Typing into a field the host cannot inspect: a custom element that is not itself editable and has no open shadow root keeps its field in a closed shadow root.
  - `open`, `goto`, `click` or `click_at` that follows an OAuth authorization, an `authorize` path with a `client_id`: by address, by a link, or by a form that submits by GET.
  - A download that starts within 30 seconds after a call of the agent on its tab, or on the tab that opened its popup. A denied download is dropped and the next result says so.
- **Hand-over of a tab.** When the host starts a `hand_off`, the active tab is the person's. A call on that tab, a `use` of it, or a `close_profile` of its profile is refused at once, also while the hand-over still waits, and only a hand-over of that tab that answers `{"returned": true}` gives it back. The person can hold several tabs this way. Other tabs, `open`, `tabs`, and `approve` go on.

### Vault sign-in and containment

`sign_in` reads the item from the run's LINA services (`<control>/vault/<item>`, `{"username", "password", "totp"?}`), fills the username and password fields, and submits. When the item has a TOTP secret and the site shows a one-time code field, the host computes the current 6-digit code (RFC 6238, HMAC-SHA-1, 30-second steps), waiting for the next step when fewer than 3 seconds are left, and submits it. The host counts a gone password field as success. It does not check that the expected account signed in, which #169 adds. The containment contract is in [secrets.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md#browser-sign-in-containment).

- The tab is protected from the start of the call, before the vault is read, and every value is registered before it is typed. The password, the TOTP secret, and each code are masked in every later result with `[secret]`; a code counts only as a whole run of digits, which the end of a text node also ends.
- After the form is gone, fields that still hold a value are emptied, and the page is scanned through the DevTools protocol: title, the URL of every frame, text nodes one by one and joined in document order, attributes, and field values, through open and closed shadow roots and frames of every origin. A page that cannot be read in full counts as showing a value. A clean scan releases the tab. Otherwise the result says that the page shows a vault value, and a snapshot, screenshot, `read_text`, or `wait_for_text` of the tab is refused, `tabs`, `goto` and `hand_off` show its address and title as `[protected]`, and its dialogs are named without their text.
- A tab a sign-in reached, and a popup it opens, stays watched for the rest of the run: every capture of it scans the page again first. So a page that prints a value later is refused from then on, and a protected tab is released as soon as it shows nothing, for example after a `goto` or a returned `hand_off`.
- From the first sign-in on, the host routes the navigations of every profile of the run. A navigation or a popup whose address carries a value is aborted before it is sent, and the result says that a navigation was blocked without naming the address. The host requests each navigation itself without following redirects: a redirect to an address that carries a value is blocked, and any other redirect becomes a navigation of its own to its target, so every hop is checked. Only a 307 or 308 of a request with a body, and a popup's first navigation, are left to the browser to follow. When a navigation was blocked, the frame goes on to the same address without the query parameters and fragment that carried the value, when the rest carries none.

### Masked screenshots

A screenshot of a viewport, an element or a full page, annotated or not, leaves the host only after its sensitive areas are painted over. The refusals of a protected tab and of a tab under hand-over come first, and painting never replaces them.

- **What is painted.** The host reads the page as the sign-in scan does, through every frame and shadow root. It paints password, one-time-code, payment card and bank account fields, told by type, `autocomplete`, label, placeholder and name (`services/browser/src/fields.ts`), whether they are filled or not. It looks for what one of them holds, and for registered vault values, in the rest of the page and paints each text, element, other field and generated box (such as `::before`, `::after`, a list marker or a scroll marker) it finds one in, also a card number written in groups or typed over several fields, and a value as JSON or a URL writes it (`pa\"ss`, `pa%22ss`, `ab+c`). A generated box that draws something is also painted when its element, or one around it, has the value in an attribute, a variable or a counter of its `style`, and when the browser does not tell its styles, as for a scroll button or during a view transition. Limits names where it does not look. A value shorter than 8 characters counts in a `style` attribute only inside quoted strings and addresses, and not at all in a `class`, an `id` or a size unless a style draws it, because it is often part of one. It paints the whole box of a frame that is transformed or zoomed, or that cannot be read in time. A value shorter than 3 characters, such as a month, is not looked for outside its own field, and one shorter than 8 counts only as a whole word or number, written without groups.
- **Capture between two readings.** Page scripts keep running, so the host reads the sensitive set, captures, and reads it again. When the two readings differ in the set, an area, a value or the scroll position, it drops the image.
- **Withheld.** The call then fails with `screenshot withheld` and the reason: `page_changed`, `unreadable` when the page cannot be read in time, or `mask_failed` when painting fails. A page is also `unreadable` when it is too much to search (see Limits). No image is returned or saved, and a new call passes the same checks again. Only this image is missing: the run goes on. No path returns an image without painting the areas that were read.
- **Time.** Reading, capturing, naming and reading again have 20 seconds together, however slowly the page answers, and nothing goes on reading after that. A reading has 10 seconds of it, and its frames the first 5 to be read and 2 more to find the areas in them: a frame that needs longer in either reading is painted whole. The capture has 10 seconds and fails with the browser's own timeout. The scan of a tab a sign-in reached has 10 seconds of its own, also before a screenshot, and a page it cannot finish counts as showing a vault value.
- **The text with the image.** Names in the legend have the same values replaced with `[secret]`, except where Limits says otherwise. When a frame could not be read, elements inside frames keep their ref and lose their name. A dialog the result names is masked the same way; it keeps only its kind when the image is withheld, a frame could not be read, or another tab showed it. A dialog of a tab the person holds always keeps only its kind. A name or dialog that would exceed the same search limit becomes `[secret]` whole. The text and `value.painted` say how many areas are painted.
- **Limits.** Two equal readings do not prove that nothing moved between them: a field that a script or an animation moves away for the moment of the capture and puts back is painted at its old place only, and what it holds can show. A repeated value is found in text, field values, attributes, the quoted strings and addresses of a `style` attribute, and what styles draw in generated boxes. It stays visible where a stylesheet draws it as an image of an element itself (its background, border, mask or content), where a style encodes it in another way than for a URL, such as base64 or the character codes of HTML, where a `style` attribute escapes the word `url` of an address without quotes, and where a variable set in a `style` is drawn as an image by another element itself. In a generated box it stays visible where a list or a counter counts up to it, where a stylesheet sets a counter to it on another element, and where a style puts it together from several strings. What a field holds and is called is read in the page's own world, so a page script that replaces what its fields answer can hide a field or its copies; computed styles are read where page script replaces nothing. What a frame that could not be read holds is unknown, so a copy of it elsewhere on the page is not painted either. A value shorter than 8 characters is not looked for in attributes that hold names, sizes or geometry, such as `class`, `id`, `width` and `viewBox`; where it is also a whole word or number in another attribute, that whole element is painted. A value typed over several fields is put together from at most 8 neighbouring fields of at most 6 characters each; a number split over more boxes, or into longer parts, is painted in its fields but not found where the page repeats it whole. A value with a space in it is not found where the page puts its words in separate elements with nothing but a space between them, unless it was typed into a field of the page and, without its spaces, dots and dashes, is 8 or more ASCII letters and digits and nothing else. So a vault password with a space can be missed there, also by the scan after a sign-in, which then releases the tab. Of the escapes JSON allows, only those it requires are found, so a value written with `\u003c` or `\/` stays, and a short value right after a `\u` escape can stay too. What is drawn outside the box of a text's line, such as the slant of an italic last letter, a shadow or a reflection, is not looked for and stays visible: a shadow with an offset can be a readable copy. In a name of the legend, a value shorter than 8 characters stays when a letter or digit of a neighbouring element touches it, although the image has it painted. A short value of digits alone and a one-time code stay only next to a digit. A name or a dialog that encodes only some of the characters a URL parameter would, or encodes a value twice, keeps it. A value shorter than 8 characters is not found when it is written in groups (`123 456`), and only spaces, dots and dashes count as separators, not `/`, `_`, a middle dot or a zero-width space. Fields are told by a list of names that cannot be complete, so one that the page calls only `cc1`, `code` or a name in another language than English or Korean is not painted. The search for typed values holds up every run of the host while it works, so each reading may search for at most 20,000 characters of values, counted with the ways neighbouring values can join, and take at most 100 million steps, about one for each value at each character of text. A reading just under that limit held the host for about 1.5 seconds when measured, up to 2.7 on a heavily loaded machine, and a screenshot has two readings; 1 MB of text with a card or sign-in form took about 0.05 seconds. A page past a limit gets no screenshot: one with more than about 100 to 190 neighbouring sensitive fields of 3 to 6 characters, depending on their length, or one with a card form in four boxes and more than about 2 MB of text. `snapshot`, `read_text` and a dialog named by another call are not masked with what a page's fields hold. The host does not find secrets drawn as pixels, such as in an image or a canvas, or an unknown secret in ordinary text. A sensitive field that is hidden or scrolled out of its container still has its area painted. The person's live view during a hand-over is not masked and not stored.

### Desktop

A run's desktop starts at its first desktop call, never before. A run whose `start` names no desktop apps reaches the desktop through its LINA services, `POST <control>/desktop/<call>`: the suite's mock desktop implements that contract (`tests/browser/src/desktop/protocol.ts`). A run whose `start` names desktop apps gets a Linux shared desktop of its own, on a daemon started with `--desktop-apps <dir>`; each app is the executable of that name in `<dir>`, and a daemon without the flag refuses the run's first desktop call. A browser-only run starts no display, window manager, or bus.

- **Ids.** The model sees host ids, `d<n>`, unique within the run and never reused. A tree read gives a control that it saw before in the same epoch the same id. The backend's own id of a Linux control is its AT-SPI2 bus name and object path, which stay the same while the object lives.
- **Single writer.** One holder sends input at a time, the agent or the person. When the host accepts a `hand_off` call it starts a new epoch and the person holds the desktop. A desktop input call (`desktop_do`, `desktop_set_text`, `desktop_focus`, `desktop_key`, `desktop_type`, `desktop_click`) that arrives while the person holds it is refused at once, and one that was queued before is refused when its turn comes, so no automated input reaches an application during a hand-over. Ids of an earlier epoch are refused too, and so is a tree read that was accepted before the hand-over: it mints no id.
- **Hand-over.** `hand_off` calls `POST <control>/handoff {"reason", "url", "desktop"?}` and waits for `{"returned"}`. `url` is the active tab's address, or empty. `desktop`, for a local desktop, is `{"display", "xauthority"}`: where a live view attaches. Only an answer of `{"returned": true}` gives the desktop back. Then the host reads the tree again under new ids and records the active window, and only then takes input from the agent again. A hand-over that fails or ends with `false` leaves the desktop with the person, and desktop input stays refused until a later `hand_off` returns.
- **Focus before XTEST.** Before `desktop_key` and `desktop_type` the host reads the active window and refuses the call when it is not the window the agent last read, focused, or clicked. XTEST sends keys to the focused window, so a key never reaches a window the agent did not mean.
- **Secrets.** The text of a `password text` control is never shown. Text over 200 characters is cut.

The Linux shared desktop runs inside the host's container, as the host's unprivileged user, and needs no other container flag: no host X11 socket, no `/dev/uinput`, no extra capability.

- A private `XDG_RUNTIME_DIR` (mode `0700`) under the host's temporary folder holds the X authority file with a random cookie and the apps' home.
- `Xvfb` chooses its own display (`-displayfd`) and listens on neither TCP nor an abstract socket (`-nolisten tcp -nolisten local`), because the container can share the host's network namespace. `openbox` manages windows, so focus and raise work.
- `dbus-run-session` gives the desktop a private session bus with the AT-SPI2 bus (`org.a11y.Bus`, `at-spi2-core`). A helper reads the tree and runs actions through `libatspi` (`src/linux/atspi-bridge.py`). Apps start with `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1` and `ACCESSIBILITY_ENABLED=1`, and the helper turns on the bus's `IsEnabled` status, so GTK, Qt, and Chromium-based apps export their trees. An Electron app needs `--force-renderer-accessibility=complete` on its own command line.
- Keys, text, and clicks go through XTEST (`xdotool`). A character with no key on the keyboard, such as a Hangul syllable, is bound to a spare keycode for the life of the desktop, so an application never reads a keycode whose binding changed under it.
- The desktop is ready when `xdpyinfo` answers, the window manager is up, a window has the input focus, and AT-SPI2 lists a window with a named control for every app. The host polls for these with a deadline and never sleeps for a fixed time.
- Action names come from the toolkit. GTK buttons offer `click`, Electron menu items offer `doDefault`, and an Electron menu bar button offers `open`. The model reads them from the tree.
- When the run is released, the host stops every process of the desktop, finds any process that left its group by the private folder in its environment, and removes the folder with the authority file. Run the container with `--init`, so that processes an app leaves behind are reaped.

### Signed-in runs: accounts, leases and runtime

The owner adopted this structure as the design direction in #2122, to be corrected in real use. #168, #169, #170, #1206 and #540 implement it.

- **Three units.** A person holds the rights: vault items, approvals, files and their audit. A site account keeps its sign-in state in one persistent profile outside every run. A run is a disposable space whose processes, tabs, desktop, clipboard, home and staging files end with it. An agent is not a unit of isolation: it uses only what its current run was granted. Every owner has an owner id, the first one too.
- **Profile lease.** Core finds a profile by owner, site and account, never by a display name or a path the model sent. It grants one run at a time a lease that names the run id, the assignment generation, the profile and its generation, the allowed sites and an expiry. Only the execution host turns a lease into a profile path and a debugging endpoint. Core releases the profile after the host confirms that the browser exited and the storage was flushed for the current assignment, and refuses a confirmation, a tab or a sign-in request from an earlier generation. Two accounts are compared in two runs.
- **Kit and placement.** The [browser and computer kit](nodes.md#placement-skills-and-secrets) (#540) declares the capabilities and the intended operation, and never a profile, an image or a host. Core picks a verified image and an execution host approved for signed-in work, and grants the named account for that run. Spare build capacity never qualifies a host. The first real task decides the site-specific skills and checks.
- **First runtime.** One unprivileged Docker container per run on the existing x86 browser host, hardened as in [Isolation](#isolation): the Chrome sandbox on and never `--no-sandbox`, a seccomp profile that adds only `clone`, `setns` and `unshare` to Docker's default, every capability dropped except the sandbox's `SYS_CHROOT`, a read-only root, `--shm-size=1g`, memory and CPU limits, and a DevTools endpoint never published outside the container. gVisor and then microVMs replace the runtime later without changing the lease, the kit or approvals.
- **Before a real account.** Secrets stay out of the model, the login identifier included (#169). Pages and `request` leave through the node's gate, which holds undeclared sends ([Isolation](#isolation)). Desktop apps have no such limit yet. Orders, payments, messages and posts need the one-time owner approval of an [outward act](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md#outward-acts-of-a-run), and a returned hand-over (#170) is never that approval.
- **Open until LINA serves several accounts or a team.** Where profiles are kept and encrypted, what a signed-in run may do on its own, team ownership and delegation of accounts, per-person or per-run virtual machines, and the backup and retention of profiles.

### A signed-in run on a node

A run whose task names a [browser profile](nodes.md#browser-profiles) gets a host of its own (`main.ts --leased`, `services/browser/src/lease.ts`, #168). The node starts it before the run and ends it after.

- **Start.** The node writes one line of JSON to the host's stdin: the lease, the profile's folder and a folder for the run's files. The host starts Chromium on that folder behind the gate, prints `listening on <url>` and `run <id>`, and the run gets these two and nothing else. The folder and the debugging port, which listens on 127.0.0.1 only, are never named to the run. The host refuses a folder whose mode is not `0700`.
- **One run.** The host serves only the run of its lease. `POST /v1/runs` and `POST /v1/release` answer `403`, so a run can neither open a second one nor free its profile early. The run has the one profile of its account, and after `expires_at` no call is served.
- **Nothing of an earlier run.** The run id names the claim and the profile's generation, and tab ids and refs start with `g<generation>` (`g4t1`, `g4e12`). A tab, a ref or a request of an earlier run names nothing here, and nothing of it is sent to the site.
- **Sites.** `open`, `goto` and `request` take only addresses of the lease's sites and their subdomains, under the same scheme and port. A page may lead elsewhere by itself, as a sign-in through another service does.
- **Denials.** After three answers in a row with 401, 403 or 429, `open`, `goto` and `request` send nothing more in this run, and the result says so. The profile stays as it is, and no other is made.
- **Pages.** The host prints a line `page <origin and path>` for each page a tab goes to, at most 500 in a run and without the query and fragment, which can hold a token. The node turns each into a `step` and a `source` row of the run's activity. The open step names the page the browser is on.
- **Window.** Chromium runs headless unless the task asks for a window (`headed`). The window opens on an X display that the host starts for this run (`Xvfb`) and ends with it, never on a person's screen, so it takes no keyboard focus and covers no window. The machine needs `Xvfb`.
- **End.** When stdin closes, or on SIGTERM, the host closes the browser at once and exits `0`, which says that the profile is saved. A call that is still going on is broken off. The node kills a host that has not ended after 60 seconds, and its browser when that hangs too. Then the last cookies can be missing, and the display of a window can be left behind.

**Limits today**

- The node's gate counts a cookie as data that leaves ([Page traffic](nodes.md#page-traffic)), so it holds the requests of a page once the site has set one. Until the owner decides that reads to the lease's sites may pass, a signed-in page does not load behind the node's gate.
- `sign_in`, `hand_off`, `approve` and every action that asks the person first are refused in such a run, because it has no LINA services yet (#169, #170).
- A cookie without an expiry ends with the browser, as in any Chromium that is closed. A site that keeps its sign-in only in such a cookie asks for it again in the next run.

### Run the host

Install the package once, in `services/browser`.

```sh
npm ci
HTTP_PROXY=<the gate's address> NODE_EXTRA_CA_CERTS=<the gate's CA file> node src/main.ts --port 7300
```

A run of a node has both variables. Without a gate the daemon exits with `1`. On SIGTERM, SIGINT or SIGHUP it serves the calls it accepted, closes every context and then the browser, and exits with `0`.

To serve `POST /v1/tasks`, name the engine and a model: `--engine <lina-agent-runtime> --model <id> --model-url <OpenAI-compatible base URL>`, with `--model-images` when the model takes images. Put the model's key, when it needs one, in `BROWSER_HOST_MODEL_KEY`. The engine unpacks its native add-on into `--engine-home` (default `/tmp/lina-agent-runtime-home`) and loads it from there, so that folder must allow execution. In the hardened container, `/tmp` is a `noexec` tmpfs: give the engine a tmpfs of its own, such as `--tmpfs /engine:rw,exec,size=768m,uid=1000,gid=1000` with `--engine-home /engine`, and mount the engine binary read-only.

`npm run suite` runs all ten groups with the `lina-host-tools` target, which starts the daemon for each task and stops it. Extra arguments go to the suite, such as `--shuffle s1`. Chromium's sandbox needs a container started with the flags above, so the suite cannot run in a container that forbids it.

`npm test` in `services/browser` runs the host's unit tests: upload confinement, cookie stripping and redirect refusal, refs, dialogs, the end of a run and a release that races its creation, vault sign-in with one-time codes, capture protection on a clean single-page app and on pages that echo the password, blocked secret URLs, persistent profiles, masked screenshots read back pixel by pixel, the always-ask actions, the held tab of a hand-over, snapshot bases, the browser kit's method on scripted pages (`test/kit.test.ts`), the task agent against a scripted engine, the desktop's ids and single-writer lock against a scripted desktop, and what a page can reach: a loopback service by fetch, image, WebSocket and redirect, a STUN server with and without the WebRTC flag, and two suite worlds in a row. The tests of a signed-in run start the daemon as the node does and cover the session across runs, two accounts of one site, replayed ids, denials, the debugging port, the window and a stop.

`LINA_NODE=<binary> npm run test:gate` runs the daemon behind the node's production gate, with a stand-in for the core. The binary is `lina-node` built with `cargo build -p lina-node --features test-tools`, which adds a command that serves the gate alone. Release builds do not have it. The test needs `public.example` in the hosts file, so that the gate resolves it without DNS: start its container with `--add-host public.example:93.184.215.14`. It sends nothing to that address and also passes with `--network none`. The same command runs `lina-node browser-profiles`, another command of these builds, which opens and closes profiles as a run does. The test delays a save, and checks that the next run waits and then sees the updated session.

`scripts/desktop-node.sh run scripts/desktop-real.ts /opt/desktop-apps/bin`, run from the repository root on a Linux machine with Docker, builds the host image and a test image with fixture apps (`test/desktop-apps`: GTK, Qt, and Electron), starts the hardened container, and runs five desktop tasks on real apps through the host's tool API: a GTK toggle button set by a policy, Korean text typed into a Qt editor and saved with Ctrl+S, an Electron menu item, a shortcut sent to the right one of two windows, and a hand-over with no automated input while the person holds the desktop and exactly one after. Each check reads the state files the apps write, and each release is checked for leftover processes and files.

## Self-tests

`npm test` in `tests/browser` proves that the scorer is correct.

- The `fixture-reference` target passes every task.
- It gives every task the same result when the tasks run in a shuffled order.
- It passes with another seed.
- A broken task fails itself, its group and the total, and no other task.
- A target that does nothing fails every task.
- An unreachable host fails every task with the reason, and the report still holds every task.

CI runs the type check and the self-tests in the `Browser task suite` job when `tests/browser/` changes ([ci.md](../development/ci.md)).
