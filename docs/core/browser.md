# Browser host and task suite

`services/browser` is LINA's browser host: a Playwright (Chromium) daemon that serves browser tools to an agent, one isolated run at a time ([Browser host](#browser-host-servicesbrowser)). `tests/browser` is a fixed task suite and scorer for it (#1070, #1078). Each task starts from local fixture pages, gives an agent one instruction, and checks the end state by machine. A capability counts only when its tasks pass. The suite needs no outside site and no real account.

The suite is a Node package of its own: TypeScript that Node 24 runs directly, and `playwright-core` 1.64.1, the Playwright version of the slot image (`services/slot/Dockerfile`). It is not part of `lina-core` or `lina-engine`.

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

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST <host>/v1/tasks` | `{"id", "group", "prompt", "start"}`, where `start` is `Start` from `src/model.ts` | A `TaskRun`: `answer` (string or `null`), `steps`, `modelTokens` (`null` when no model was called, otherwise `{"input", "output"}`), `observations` (every text the tools returned to the model as `{"kind", "text"}`, or `null` when the host cannot report them), and an optional `error` |
| `POST <host>/v1/release` | `{"id"}` | Any `2xx` within 10 seconds, after the host closed what the run left. Any other answer fails the task, because the next task could see the state. |

Each observation names its `kind`: `snapshot` for a full accessibility snapshot of a page or a region, `diff` for the lines that changed since the previous snapshot of the same tab and scope, and `result` for every other tool result, errors included. Checks on what the model read use the kind, never the wording of a target.

Screenshot sizes and coordinates are in CSS pixels, as Playwright reports element boxes. A host that captures at a device scale above 1 scales its images to CSS pixels.

The suite checks the end state from the world, as it does for every target. A host that is not reachable fails every task with the reason.

- **`lina-host-tools`** replays each task's reference solution through the browser host's tool API (`POST /v1/runs`, `/v1/runs/<id>/call`, `/v1/runs/<id>/end`, `/v1/release`), with no model. It proves that the host's tools reach every capability of the groups the host serves, and that the host reports its steps and observations. Groups 5, 6 and 9 need tools the host does not serve yet (#168, #169, #170, #678, #1079), so their tasks fail on this target.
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
node src/cli.ts --target lina-host --host http://127.0.0.1:7300 --out result.json
node src/cli.ts --target lina-host-tools --host http://127.0.0.1:7300 --group http --out result.json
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

The host is a Node package with `playwright-core` 1.64.1, the version of the slot image. One daemon runs one Chromium. Each run gets its own browser context, its own tabs, and its own staging folder, so no run sees another run's cookies, pages, or files. The host serves capability groups 1, 2, 3, 4, 7, 8, and 10.

### Isolation

- Chromium always runs with its own sandbox (`chromiumSandbox: true`). The host has no switch that turns the sandbox off, and the daemon refuses to start as root.
- `services/browser/Dockerfile` builds the image on Playwright's `v1.64.1-noble` image and runs as the unprivileged `pwuser`. The image holds no secret, and the run command mounts none. Run it with `--cap-drop=ALL --cap-add=SYS_CHROOT`, Playwright's seccomp profile, `--read-only` with a tmpfs for `/tmp`, and memory and process limits. The comment at the top of the Dockerfile gives the full command.
- The engine of `POST /v1/tasks` starts with a cleared environment: no variable of the host reaches it, and its `PATH` is `/usr/bin:/bin`. The model's address and key reach it only in the `open` frame. Its scratch folder lives under the host's own temporary folder, never in the run folder, and the host removes it when the engine exits. Each task opens its session under an id with a random suffix, so two tasks never share an engine session folder. The host answers the engine's `mask` frames as the core does for outside text: the first `quote.count` texts come back inside the `<external-data>` block.

### Endpoints

`services/browser/src/protocol.ts` holds the contract. A run id travels percent-encoded as one path segment, because task ids hold `/`.

| Endpoint | Request | Response |
| --- | --- | --- |
| `POST /v1/runs` | `{"id", "start"}` | `201 {"id"}`: a new run with an empty browser context |
| `POST /v1/runs/<id>/call` | One tool call, `{"action", ...}` | `200 {"kind", "text", "value"?, "image"?}`, or `422 {"error"}` when the tool failed |
| `POST /v1/runs/<id>/end` | `{}` | `200 {"steps", "observations"}`, after the host served the calls it had accepted and closed every tab that is not kept. A call that arrives once the end began is refused with `422`. |
| `POST /v1/release` | `{"id"}` | `200 {}`, after the host served the calls it had accepted and closed the run's contexts. The run stays registered until then. An unknown id is already released. |
| `POST /v1/tasks` | `{"id", "group", "prompt", "start"}` | `200` `TaskRun`, from the host's own agent. `501` when no agent is configured. |

Every call counts as a step and adds one observation, an error or a malformed call included, because the model made it. `text` is all that the model reads of a result. `value` is the same result as data, for scripted drivers. `image` is a PNG in CSS pixels.

### Tools

The engine offers one `browser` tool to a session whose `open` frame names a browser host ([engine.md](engine.md#frames-the-core-sends)). Each call of the tool is one `POST /v1/runs/<id>/call` with the JSON that the model wrote. The engine asks the core before each call, as for every tool, and returns the result to the model as outside text, like a web page.

| Action | Fields | What it does |
| --- | --- | --- |
| `open` | `url`, `background?` | Opens a tab. A background tab does not become the active tab. |
| `goto`, `tabs`, `use`, `close`, `keep` | `url` or `tab` | Navigates, lists tabs (with `origin`: `run`, `popup`, or `borrowed`), switches, closes, or marks a tab to stay open after the run. |
| `snapshot` | `tab?`, `scope?`, `interactive?`, `diff?` | The accessibility tree of the page or of one element, only its controls, or only what changed since the previous snapshot of the same tab and scope. Text over 200 characters is cut and names the ref for `read_text`. |
| `read_text`, `wait_for_text` | `ref`, or `text` and `timeout_ms?` | The full text of an element, or a wait until a text shows. `timeout_ms` is a whole number from 1 to 60000. |
| `click`, `fill`, `select`, `press`, `upload` | `ref`, or `role` and `name` | Acts on one element, then waits until the page settles. |
| `screenshot`, `click_at` | `ref?`, `full_page?`, `annotate?`, `save?`; `x`, `y` | A page or element screenshot, optionally with the visible refs drawn over it, and a click at a point inside the viewport. |
| `downloads` | none | Files downloaded in this run, with their size and SHA-256. |
| `request` | `url`, `method?`, `body?` | An HTTP request with the session of the active profile. |
| `sign_in` | `item` | Fills the sign-in form of the active tab from a vault item. |
| `profile` | `name` | Makes a named, empty profile active for the tabs and requests that follow. |

### Rules the host enforces

- **Refs.** The host prints its own refs, `e<n>`, unique within the run and never reused: Playwright's own refs repeat across tabs and restart in a new document. A ref names one element of the snapshot that printed it, on the tab it was printed for. The host refuses a ref of another tab and names that tab. A navigation of any frame of the tab, or a replaced frame, makes the refs of that tab invalid and the host refuses them, even after a new snapshot mints refs in the new document. A ref that no longer resolves in the same document is used only when its role and name were unique in the snapshot that printed it and match exactly one element now, and the result says so. A role and name must match exactly one element. The host never acts on another element that shares a name.
- **Dialogs.** The host dismisses each JavaScript dialog and never accepts one. The result of the call during which the dialog showed names it.
- **Files.** Downloads land in `<runDir>/staging/downloads` under a plain file name. Uploads take only files under `staging/uploads` or `staging/downloads`, resolved through symbolic links. An absolute path, a `..` segment, a link that leads out, and a file that is not regular are refused.
- **HTTP.** `request` uses the run's `context.request`, so it carries the profile's cookies. The host follows redirects itself and only within the origin of the request: a redirect to another origin is refused before the second request. Only 301, 302, 303, 307, and 308 with a `Location` are redirects. A 303 becomes a GET without a body, a 301 or 302 becomes a GET only for a POST, and any other method is kept. The model sees only `status`, `url`, `contentType`, and `body`, never a cookie or a `Set-Cookie` header, and the host replaces each current cookie value of 8 or more characters in the body with `[cookie]`. The host disposes each response as soon as it read the body.
- **Vault values.** `sign_in` reads the item from the run's LINA services (`<control>/vault/<item>`). The host replaces the password, and its JSON-escaped form, in every later result with `[secret]`, so the model never reads it. Items that need a one-time code are refused until #169.

### Run the host

Install the package once, in `services/browser`.

```sh
npm ci
node src/main.ts --port 7300
```

To serve `POST /v1/tasks`, name the engine and a model: `--engine <lina-engine> --model <id> --model-url <OpenAI-compatible base URL>`, with `--model-images` when the model takes images. Put the model's key, when it needs one, in `BROWSER_HOST_MODEL_KEY`. The engine unpacks its native add-on into `--engine-home` (default `/tmp/lina-engine-home`) and loads it from there, so that folder must allow execution. In the hardened container, `/tmp` is a `noexec` tmpfs: give the engine a tmpfs of its own, such as `--tmpfs /engine:rw,exec,size=768m,uid=1000,gid=1000` with `--engine-home /engine`, and mount the engine binary read-only.

`npm run suite` starts the daemon on a free port, runs groups 1, 2, 3, 4, 7, 8, and 10 against it with the `lina-host-tools` target, and stops it. Extra arguments go to the suite, such as `--shuffle s1`. Chromium's sandbox needs a container started with the flags above, so the suite cannot run in a container that forbids it.

`npm test` in `services/browser` runs the host's unit tests: upload confinement, cookie stripping and redirect refusal, refs, dialogs, the end of a run, and the task agent against a scripted engine.

## Self-tests

`npm test` in `tests/browser` proves that the scorer is correct.

- The `fixture-reference` target passes every task.
- It gives every task the same result when the tasks run in a shuffled order.
- It passes with another seed.
- A broken task fails itself, its group and the total, and no other task.
- A target that does nothing fails every task.
- An unreachable host fails every task with the reason, and the report still holds every task.

CI runs the type check and the self-tests in the `Browser task suite` job when `tests/browser/` changes ([ci.md](../ci.md)).
