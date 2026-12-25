# utils

Helpers every runtime package uses. The [README](README.md) lists the main modules. Shared rules are in [agent-runtime/AGENTS.md](../../AGENTS.md).

## Structure

Each folder in `src/` holds the parts of the file or export with the same name.

| Folder | Holds |
| --- | --- |
| `src/ar/` | Reading and writing archives (zip, tar, 7z, rar and others) |
| `src/docx/`, `src/dom/`, `src/marked/`, `src/turndown/` | Word files, HTML trees, Markdown to HTML, HTML to Markdown |
| `src/logger/` | The rotating log file |
| `src/regex/` | A `RegExp` that cannot backtrack without limit |

## Where to look

| Task | Path |
| --- | --- |
| Paths under the home, state and log folders | `src/dirs.ts` |
| Environment variables, start-up mode | `src/env.ts` |
| Prompt rendering and its template syntax | `src/prompt.ts`, `src/template.ts` |
| Child processes and killing their trees | `src/ptree.ts` |
| Which shell runs a command | `src/procmgr.ts` |
| Cleanup on exit, signals and crashes | `src/postmortem.ts` |
| Opening SQLite, busy and damaged databases | `src/sqlite.ts` |
| Partial JSON while it streams, JSON lines | `src/json-parse.ts`, `src/json.ts` |
| Errno tests such as `isEnoent` | `src/fs-error.ts` |
| HTTP retry and retry hints | `src/fetch-retry.ts` |
| Temporary folders, file locks | `src/temp.ts`, `src/file-lock.ts` |
| Finding a program | `src/which.ts` |

## Conventions

- **Two ways to import.** The root barrel loads the native add-on through some modules. Code that must start fast or run without the add-on imports a subpath, such as `@lina-agent-runtime/utils/dirs`.
- **Few dependencies.** This package depends only on `schema` and `natives`. `src/lru.ts`, `src/marked.ts`, `src/turndown.ts` and `src/xml.ts` replace npm packages and cover only what the runtime uses: extend them instead of adding the package back.
- **Started by the core or not.** `launchedHome()` reads `LINA_AGENT_RUNTIME_HOME`, then its earlier name. `discoversFromDisk` is false when it is set, and `.env` files are then not read. It is fixed when `src/env.ts` loads.
- **Templates are strict.** Printing or looping over a missing value throws a `TemplateError`. The renderer decides blank lines, not the author.
- **JSON lines** are written with `stringifyJsonLine`, which also escapes the Unicode line separators.
- **Test-only functions** start with two underscores (`__saveDirsForTests`). Do not call them from product code.

## Anti-patterns

- **A new import at the top of `src/logger.ts`.** Beyond `node:fs` and its own log file writer it imports only types, and loads the rest on use. `test/logger-runtime-closure.test.ts` fails if an outside logging library comes back.
- **`delete process.env[name]` to hide a variable from children.** The native shell still sees it. Use `unsetEnv` from `src/unset-env.ts`, and pass `env: Bun.env` to `Bun.spawn`.
- **Building a path under `~/.omp` by hand.** `src/dirs.ts` knows the profile, the XDG folders and the agent folder set at start.
- **Removing the earlier name of `LINA_AGENT_RUNTIME_HOME`, or renaming `.omp`, `OMP_*` or `PI_*` here.** Launchers from before the rename still set the earlier name, and the others stay on purpose ([names that stay](../../../docs/development/modules.md#compatibility-and-history)).
- **Spelling a `local://<N>.log` address yourself.** Only `src/spill-url.ts` builds and reads it.

## Commands

From this folder:

```sh
bun run check                       # lint, format and types of this package
bun test test/template.test.ts      # one file; `bun run test` runs all
```
