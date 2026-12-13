# Browser task suite (`tests/browser`)

`tests/browser` is a fixed task suite and scorer for LINA's browser host (#1070, #1078). Each task starts from local fixture pages, gives an agent one instruction, and checks the end state by machine. A capability counts only when its tasks pass. The suite needs no outside site and no real account.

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
| `POST <host>/v1/tasks` | `{"id", "group", "prompt", "start"}`, where `start` is `Start` from `src/model.ts` | A `TaskRun`: `answer` (string or `null`), `steps`, `modelTokens` (`null` when no model was called, otherwise `{"input", "output"}`), `observations` (every text the tools returned to the model, or `null` when the host cannot report them), and an optional `error` |
| `POST <host>/v1/release` | `{"id"}` | Any `2xx` within 10 seconds, after the host closed what the run left. Any other answer fails the task, because the next task could see the state. |

Screenshot sizes and coordinates are in CSS pixels, as Playwright reports element boxes. A host that captures at a device scale above 1 scales its images to CSS pixels.

The suite checks the end state from the world, as it does for every target. A host that is not reachable fails every task with the reason.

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

## Self-tests

`npm test` in `tests/browser` proves that the scorer is correct.

- The `fixture-reference` target passes every task.
- It gives every task the same result when the tasks run in a shuffled order.
- It passes with another seed.
- A broken task fails itself, its group and the total, and no other task.
- A target that does nothing fails every task.
- An unreachable host fails every task with the reason, and the report still holds every task.

CI runs the type check and the self-tests in the `Browser task suite` job when `tests/browser/` changes ([ci.md](../ci.md)).
