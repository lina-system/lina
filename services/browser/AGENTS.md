# LINA browser host

`lina-browser-host`: a Node daemon that drives Chromium, and a Linux desktop when a task needs one, for worker runs. [browser.md](../../docs/core/browser.md#browser-host-servicesbrowser) holds the full behaviour, the endpoints and how to run it.

## Where to look

| Task | Path |
| --- | --- |
| Start flags, start checks, shutdown | `src/main.ts` |
| The HTTP routes | `src/server.ts` |
| Actions and how a call is parsed | `src/protocol.ts` |
| Tabs, profiles and calls of one run | `src/run.ts` |
| The way out through the node's gate | `src/egress.ts`, node side in `services/node/src/outbound/page.rs` |
| Signed-in runs on a leased profile | `src/lease.ts`, node side in `services/node/src/browser.rs` |
| Actions that always ask the person | `src/guard.ts` |
| Vault values in results, pages and addresses | `src/secrets.ts`, `src/contain.ts` |
| Painted-over fields in screenshots | `src/visual.ts`, `src/fields.ts` |
| Uploads and downloads | `src/files.ts` |
| Desktop ids and the input lock | `src/desktop.ts` |
| The real Linux desktop | `src/linux/desktop.ts`, `src/linux/atspi-bridge.py` |
| The host's own agent and its prompt | `src/agent.ts`, `src/agent.md` |

## Conventions

- Node 24 runs the `.ts` files directly, with no build step. `tsconfig.json` sets `erasableSyntaxOnly`, so enums and constructor parameter properties fail the type check. Imports name the `.ts` file.
- Input is parsed at the edge, in `src/protocol.ts` and `src/server.ts`. Code behind it trusts the types.
- Throw `ToolError` for something the model can correct (answer 422). Any other error is a fault of the host (answer 500).
- A new action goes into `Call`, `ACTIONS` and `parseCall` in `src/protocol.ts`, and into the agent runtime's `BROWSER_ACTIONS` list in [Psyche](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300). No test compares the two lists.
- The Playwright version is pinned in four places: `services/browser/package.json`, `services/browser/Dockerfile`, `tests/browser/package.json` and `deploy/slot/Dockerfile`. Move them together. `scripts/desktop-node.sh` names it as well.
- The tests import helpers from `tests/browser/src/`, so that folder must be present. The host's own code does not import it.

## Anti-patterns

- **A direct way to the network.** The daemon exits without `HTTP_PROXY`, and starts Chromium only after the gate refused a loopback address. `test/egress.test.ts` holds this.
- **Turning off Chromium's sandbox, or running as root.** `src/main.ts` refuses root, and there is no switch for the sandbox.
- **Killing the Chromium of a signed-in run.** Only a clean close writes the last cookies to the profile (`src/lease.ts`).
- **Naming the profile folder or the debugging port to the run.** The node alone knows them (`src/lease.ts`).
- **Returning an image whose sensitive areas could not be read.** Withhold it. `test/masking.test.ts` holds this.
- **Printing Playwright's raw refs.** They repeat across tabs and documents, so an old ref could name a new element (`src/refs.ts`).
- **A time limit on each page call only.** A slow page can use up every one of them. Share one `Deadline` (`src/deadline.ts`).

## Commands

From `services/browser/`, after `npm ci`:

```sh
npm run check
npm test
npm run suite
```

**No CI job runs these.** The `Browser task suite` job covers `tests/browser/` only, so run them yourself and give the result in the pull request.

`npm run test:gate` checks the host behind the real node gate. It needs `LINA_NODE` set to a `lina-node` built with `--features test-tools`, and a hosts entry ([Run the host](../../docs/core/browser.md#run-the-host)).

The real desktop apps run from the repository root on Linux with Docker:

```sh
services/browser/scripts/desktop-node.sh run scripts/desktop-real.ts /opt/desktop-apps/bin
```
