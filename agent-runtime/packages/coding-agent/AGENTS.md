# coding-agent

The agent session and everything around it: built-in tools, subagents, MCP, settings, prompts. LINA runs it through `agent-runtime/lina/host.ts`, never as a command of its own. [README.md](README.md) and [DEVELOPMENT.md](DEVELOPMENT.md) still describe the fork's terminal app, much of which was removed: trust the code over them. Shared rules are in [agent-runtime/AGENTS.md](../../AGENTS.md).

## Structure

| Folder | Holds |
| --- | --- |
| `src/session/` | `AgentSession`, session files, compaction, retries, queued messages |
| `src/tools/`, `src/edit/` | Built-in tools, approval, output limits; edit modes |
| `src/exec/` | Shell execution, code kernels, leftover processes |
| `src/task/`, `src/registry/`, `src/irc/`, `src/async/` | Subagents, the agent registry, messages between agents, background jobs |
| `src/mcp/`, `src/extensibility/`, `src/o2ctl/` | MCP client and host, extensions and custom tools, the shell's control command |
| `src/config/` | Settings store and registry, model registry and resolver |
| `src/capability/`, `src/discovery/` | What can be found on disk, and the providers that find it |
| `src/prompts/`, `src/system-prompt.ts` | Prompt texts and the system prompt |
| `src/internal-urls/`, `src/atoms/` | `local://`, `agent://` and other schemes; references in text |
| `src/web/`, `src/exa/`, `src/markit/`, `src/downloads/` | Search and page reading, document conversion, downloads |
| `src/secrets/` | Finding and replacing secret values |
| `src/auto-*`, `src/thinking/`, `src/tiny/` | Classifiers, thinking levels, small local models |
| `src/subprocess/`, `src/worktree/`, `src/ovnfs/`, `src/utils/`, `src/lib/` | Child processes, isolated checkouts, helpers |

## Where to look

| Task | Path |
| --- | --- |
| Build a session | `src/sdk.ts` |
| Add a built-in tool | `src/tools/builtin-names.ts`, then the factory map in `src/tools/registry.ts` |
| Change what a tool tells the model | `src/prompts/tools/` |
| Change approval of a call | `src/tools/approval.ts` |
| Add a setting | The settings file of its domain, usually `src/*/settings.ts`. `src/config/all-settings.ts` imports every one; add a new file there |
| Run a subagent | `src/task/executor.ts`; the host's limits are `HostedSubagents` in `src/task/types.ts` |
| Build the program | `scripts/build-binary.ts` (its entry is `agent-runtime/lina/bin.ts`) |

## Conventions

- **Settings** are declared once with `register` next to their domain and read through the handle (`cfgBashEnabled.get(session)`). Declaration order is display order.
- **Judge questions** are one JSON file per feature in `src/prompts/judge/`, mapping a question id to `{ instructions, criteria? }`. Load it with `judgeQuestions(file)` and fill it with `renderQuestion(question, context)`, both from `@lina-agent-runtime/ai`.
- **Prompt files** are formatted by `bun run format-prompts`. Many files in `src/prompts/` belong to removed tools: check that a file is imported before you edit it.
- **`// LINA:` comments** mark where this copy differs from the fork on purpose. Read the reason before you change the line.
- **Tests that call `setAgentDir()` or `setProfile()`** save the state with `__saveDirsForTests()` and call the function it returns. [DEVELOPMENT.md](DEVELOPMENT.md#local-development) has the cases.
- **Fake timers** cover only the deadline under test. Restore real timers before a socket server starts, because Bun's mocked clock can delay its callbacks.
- **CI test buckets** are chosen by file name and content in `agent-runtime/scripts/ci-test-ts.ts`. Markers of process-wide state, such as `Settings.init(` or `setAgentDir(`, put a file in the singleton bucket, whose files share one process. The native bucket is decided first: a file that contains `bun:sqlite`, `Bun.spawn` or the word `native` goes there.

## Anti-patterns

- **Reading prompts, agents, rules or `.env` files from disk when the core started the engine.** Check `discoversFromDisk` from `@lina-agent-runtime/utils`. `src/capability/index.ts` and `src/task/discovery.ts` show how, and `agent-runtime/lina/test/worker-package.test.ts` holds it.
- **Writing a subagent's answer to a file under the core.** It would stay there unmasked with nothing to remove it (`src/task/executor.ts`).
- **Refreshing model lists on your own.** Only an explicit `online` refresh may use the network (`src/config/model-registry.ts`), because nothing may leave before the first model call.
- **Bringing back a login or auth-broker command.** `agent-runtime/lina/checks/provider-login.ts` fails.

## Commands

From this folder:

```sh
bun run check                          # lint, format and types of this package
bun test test/artifacts-keep.test.ts   # one file
bun run test                           # every bucket
bun run format-prompts
```
