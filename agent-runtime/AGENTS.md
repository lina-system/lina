# LINA agent runtime

The LINA agent runtime: LINA's own entry in `lina/`, a Bun workspace (`packages/*`) and a Cargo workspace (`crates/*`) that build one headless program. It was forked from oh-my-pi `19.4.6` at `e8c09171198f8efaff4aefd54c8ce892a529b742` and is maintained directly for LINA: modify it freely to fit LINA. Read [README.md](README.md) for the build and [engine.md](../docs/core/engine.md) for behaviour and the protocol.

## Structure

Read the `AGENTS.md` of the folder you change, where it has one.

| Folder | Holds |
| --- | --- |
| `lina/` | LINA's entry, wire frames, session host, build, checks and integration tests |
| `packages/coding-agent/` | Agent session, built-in tools, subagents, MCP, settings |
| `packages/agent/` | Agent loop, tool dispatch, compaction (`@lina-agent-runtime/agent-core`) |
| `packages/ai/` | Streaming model client |
| `packages/catalog/` | Model data and the KDL policy rules |
| `packages/utils/` | Shared helpers: logger, streams, processes, prompts, temp files |
| `packages/natives/` | TypeScript loader and bindings for `crates/natives/` |
| `packages/omptype/` | Schema validation, imported as `@lina-agent-runtime/schema` |
| `packages/wire/` | Types the packages share. The core protocol is in `lina/frames.ts`, not here |
| `crates/` | Rust: the N-API add-on, the embedded shell and its commands, supporting libraries |
| `scripts/` | Test runner, Rust task runner, prompt and grammar generators |

## Conventions

- **Names from the fork stay.** Do not rename the `~/.omp` data and cache roots or the `OMP_*` and `PI_*` variables ([names that stay](../docs/development/modules.md#compatibility-and-history)).
- **Look for a helper before you write one:** `packages/utils/`, `packages/coding-agent/src/utils/`, `@lina-agent-runtime/natives/vcs` and `packages/coding-agent/src/utils/active-repo-context.ts` for git and jj, and the modules next to your call. Extend the central helper instead of forking its logic.
- **Catalog imports.** Import catalog values (bundled models, thinking helpers, identity, descriptors) from `@lina-agent-runtime/catalog/<module>`, never through `@lina-agent-runtime/ai`. `ai` re-exports the catalog's `effort` and `types` modules for its own signatures, values included; do not import them from there.
- **Types.** No `any` unless it cannot be avoided. Write the type's name, never `ReturnType<>`. Read `node_modules` for the types of an external API instead of guessing.
- **Barrels.** Use `export * from "./module"`, also for a single name or a type. If two stars clash, remove the redundant path; do not keep duplicates.
- **Classes.** Use `#private` fields and leave public members bare. The `private`, `protected` and `public` keywords are only for constructor parameter properties.
- **Promises.** Use `Promise.withResolvers()`, not `new Promise((resolve, reject) => ...)`.
- **Prompts.** Prompt text lives in `.md` files imported with `{ type: "text" }` and rendered with `prompt.render`. The syntax is the Jinja subset in `packages/utils/src/template.ts`.
- **Node modules.** Import `node:fs`, `node:fs/promises`, `node:path` and `node:os` as namespaces. Try the operation and test the error with `isEnoent` from `@lina-agent-runtime/utils`; do not check first and read after.
- **Rust build profiles** (`dev`, `release`, `local`, `profiling`, `ci`) are in `Cargo.toml`, with their debug-info settings. `.cargo/config.toml` pairs with them and sets `embed-metadata = false`.
- **Tests.** Test what a caller can observe. Use `spyOn` with `vi.restoreAllMocks()`.

Use the Bun API where one exists, and `node:*` only for the rest:

| For | Use | Not |
| --- | --- | --- |
| Files | `Bun.file()`, `Bun.write()` | `readFileSync`, `writeFileSync` |
| Processes, sleep | `` $`cmd` ``, `Bun.spawn()`, `Bun.sleep(ms)` | `child_process`, a `setTimeout` promise |
| Finding a program | `$which("git")` from `@lina-agent-runtime/utils` | spawning `which` |
| HTTP server, SQLite | `Bun.serve()`, `bun:sqlite` | `http.createServer()`, `better-sqlite3` |
| Hashing | `Bun.hash()`, `Bun.password.*`, WebCrypto | `node:crypto` |
| Own path | `import.meta.dir`, `import.meta.path` | `fileURLToPath` |
| JSON5, JSONL | `Bun.JSON5`, `Bun.JSONL.parse()`, `Bun.JSONL.parseChunk()` | `json5`, splitting on newlines |
| Text width, wrapping | `Bun.stringWidth()`, `Bun.wrapAnsi()` | `get-east-asian-width`, own wrappers |

## Anti-patterns

- **A model-provider sign-in or a stored provider token.** `lina/checks/provider-login.ts` fails CI.
- **A request before the first model call.** `lina/test/startup-requests.test.ts` holds this.
- **`console.log`, `console.error` or `console.warn` in engine code.** The engine's output streams are for frames and diagnostics. Use `logger` from `@lina-agent-runtime/utils`.
- **Model or provider names in TypeScript conditions.** No `id.includes("claude")`, name patterns or per-model tables. The policy belongs in KDL ([catalog guide](packages/catalog/AGENTS.md)).
- **Matching the text of a shell command in TypeScript** to detect, rewrite or annotate it. Fix the command itself in `crates/builtins/src/`, and take flag facts from its clap `Command`.
- **Inline imports:** `await import()`, or `import("pkg").Type` in a type. Import at the top. The lazy loads that exist, such as the `anthropic` and `openai-responses` adapters in `packages/ai/src/providers/register-builtins.ts`, delay a heavy module on purpose.
- **Prompts built in code** from strings, template literals or concatenation, or loaded with `readFile`.
- **`mock.module()` in a test.** It leaks into other files; `scripts/ci/check_anti_slop.py` warns about it under `lina/test/`. Reading source text in a test (`expect(src).toContain(...)`) is banned too.
- **`tsc` or `cargo test` run directly.** Use the scripts below.

## Commands

From `agent-runtime/`, after `bun install`:

```sh
bun run check:ts      # lint, prompt declarations; format and types skip lina/
bun run test:ts       # TypeScript tests of packages/* (not lina/)
bun run test:rs       # cargo nextest and doctests
bun lina/build.ts     # development binary; --release for a release build
```
