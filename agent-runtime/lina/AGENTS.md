# LINA entry

LINA's own layer over the forked packages: the program's entry, the frames it exchanges with the core, and the host that runs one session under the core's rules. [engine.md](../../docs/core/engine.md) describes every frame and limit. Rules for all runtime code are in [agent-runtime/AGENTS.md](../AGENTS.md).

## Where to look

| Task | Path |
| --- | --- |
| Commands of the program (`lina`, `--version`) | `bin.ts` |
| Start order, home folder, frame loop | `entry.ts` |
| Add or change a frame | `frames.ts`, `core/src/adapters/wire/frame.rs`, `docs/core/engine.md` |
| Keep the frame pipe private | `channel.ts` |
| Session settings, turns, hold, stop, usage | `host.ts` |
| Host tools, `ask`, masking, tool limits | `host-tools.ts` |
| Bound on one tool result | `result-bound.ts` |
| Tool discovery | `tool-search.ts` |
| Subagent limits, and giving a part again | `subagents.ts`, `parts.ts` |
| Kinds of a failed model request | `failure.ts` |
| MCP servers of a session | `mcp.ts` |
| Session lines sent to the core | `session-lines.ts` |
| Write lock on the session folder | `session-guard.ts` |
| State folder and its earlier names | `state.ts` |
| Drive a real engine process in a test | `test/engine-process.ts`, `test/recorder.ts` |

## Conventions

- **Turn a fork feature off by setting.** `Engine.start` in `host.ts` passes the session's switches to `Settings.isolated`. The fork's repeat guards, retries and reminders are off there: the core counts the calls of a turn and sends `retry` itself.
- **Imports.** Modules of `coding-agent` are imported by relative path, the other packages by name; `host.ts` loads `agent-runtime/packages/utils/src/ar/asar.ts` by path. Outside `agent-runtime/`, only `contracts/` may be imported: `scripts/ci/check_module_graph.py` scans this folder.
- **Reasoning efforts** come from `contracts/models/efforts.json`. Do not write a second list.
- **Text the model reads** is in the `.md` files here. `bun run gen:prompts` does not scan this folder, so a template error shows only when a test renders the file.
- **Prompt size.** `test/prompt-contract.test.ts` limits the length of `subagent-block.md` and `tool-search.md` and refuses old LINA names in them.
- **The tool list and prompt prefix keep the same bytes** through a session. A discovered tool's schema arrives in a tool result, never in the list. The same test holds this.
- **Types are not checked here.** `bun run check:ts` lints this folder but does not check its format, and type-checks only `agent-runtime/packages/*`. Run the tests that load your change.
- **Most tests** start `bin.ts` as a child process and wait for frames with `nextOfType` or `untilSettled`. The model is `lina-mock-magpie` ([mock.md](../../docs/core/mock.md)).

## Anti-patterns

| Do not | Held by |
| --- | --- |
| Change a frame on one side only | `scripts/ci/check_frame_drift.py` |
| Write frames other than with `sendFrame`, or leave the pipe open to a child | `test/send-frame.test.ts`, `test/frame-channel.test.ts` |
| Send a request before the first `say` | `test/startup-requests.test.ts` |
| Bring back a provider login or token store | `checks/provider-login.ts`, `test/no-provider-login.test.ts` |
| Save session text the core has not masked. No answer in time means it is not kept | `test/first-write.test.ts`, `test/session-files.test.ts` |
| Write to the session folder outside `SessionFolderGuard.withWrite` | `test/session-guard.test.ts` |
| Open a file other than the one the core judged | `test/judged-path.test.ts` |
| Let a tool result grow past `open.result_max` | `test/result-bound.test.ts` |
| Rename the earlier state folders in `state.ts` | `test/state.test.ts`; an upgrade moves them |

## Commands

The tests need the scripted model and the native add-on. From the repository root:

```sh
cargo build --locked -p lina-mock-magpie
```

From `agent-runtime/`:

```sh
bun run build:native
bun test lina/test/frame-channel.test.ts   # one file; `bun test lina/test` runs all
bun lina/checks/provider-login.ts
```
