# LINA agent runtime

This folder contains the LINA agent runtime (forked from oh-my-pi `19.4.6` at `e8c09171198f8efaff4aefd54c8ce892a529b742`, maintained directly for LINA; modify it freely to fit LINA, see `docs/core/engine.md` at the repository root).

- LINA's own entry, build, checks, and integration tests live in `lina/`.
- The runtime has no model-provider sign-in path and stores no provider token. `lina/checks/provider-login.ts` fails CI if one comes back.
- The `~/.omp` data and cache roots and the `OMP_*` and `PI_*` variables keep their names from the fork. Do not rename them ([names that stay](../docs/development/modules.md#compatibility-and-history)).
- A headless start sends no outbound request before the first model call. `lina/test/startup-requests.test.ts` holds that.

# Development Rules

## Workspace Layout

This folder (`agent-runtime/`) contains multiple TypeScript packages and Rust crates; **`packages/coding-agent/`** and **`lina/`** hold the core agent runtime and LINA entrypoint.

### Package & Crate Structure

|Path|Description|
|---|---|
|`lina/`|LINA entrypoint (`bin.ts`), binary builder (`build.ts`), compliance checks, and integration tests|
|`packages/ai`|Multi-provider LLM client with streaming support|
|`packages/catalog`|Model catalog: bundled `models.json`, provider descriptors, model identity/classification, KDL policy rules|
|`packages/agent`|Agent runtime with tool calling and state management|
|`packages/coding-agent`|Core coding-agent session runtime and tools|
|`packages/natives`|TypeScript/N-API loader and bindings for `crates/natives`|
|`packages/omptype`|ArkType-compatible schema validation with a lazy JIT runtime|
|`packages/utils`|Shared utilities (logger, streams, temp files)|
|`packages/wire`|Types the engine packages share (rich text, tool intent, shell traces); the core protocol's frames are in `lina/frames.ts`|
|`crates/natives`|Rust N-API cdylib crate for fast text, diff, glob, grep, html-to-markdown, git/jj VCS, and tool execution|
|`crates/shell`, `crates/builtins`|Embedded Rust shell engine and builtin commands (`rg`, `fd`, etc.)|
|`crates/edit`, `crates/web`, `crates/xfs`, `crates/vcs`, `crates/vfs`, `crates/ast`, `crates/iso`, `crates/diff`, `crates/vendor`|Supporting Rust libraries for editing, web rendering, filesystems, VCS, AST, and diffing|

**Catalog import convention**: code in this repo imports catalog _values_ (bundled models, model-thinking helpers, identity, descriptors, model manager/cache) from `@lina-agent-runtime/catalog/<module>` — never via `@lina-agent-runtime/ai`. The `ai` barrel re-exports only the model/effort _types_ its own signatures use (`Model`, `Api`, `ThinkingConfig`, `Effort`, ...); type-only imports of those from `@lina-agent-runtime/ai` are fine.

## Code Quality

- No `any` unless absolutely necessary.
- **NEVER use `ReturnType<>`** — use the actual type name.
- **NEVER use inline imports** — no `await import()`, no `import("pkg").Type` in type positions, no dynamic type imports. Always top-level.
- Check `node_modules` for external API types instead of guessing.
- **Barrel exports**: prefer `export * from "./module"` over named re-exports, including `export type { ... } from`. In pure `index.ts` barrels, use star re-exports even for single-specifier cases. If stars create ambiguity, remove the redundant export path; do not keep duplicates.
- **Class privacy**: use ES `#private` fields; leave externally accessible members bare. **No `private`/`protected`/`public` keyword on fields or methods**, except on **constructor parameter properties** where TypeScript requires it.
- **Promises**: use `Promise.withResolvers()` instead of `new Promise((resolve, reject) => ...)`.
- **Prompts**: never build prompts in code (no inline strings, template literals, or concatenation). Prompts live in static `.md` files; use Handlebars/template files imported with `{ type: "text" }` — not `readFile`.
- **Judge questions**: one JSON file per feature (`src/prompts/judge/<feature>.json`) maps question ids to `{ instructions, criteria? }`. Load it with `judgeQuestions(file)` from `@lina-agent-runtime/ai`; fill instructions with `renderQuestion(question, context)`.

## Central Utilities

Before writing a helper, check whether one already exists in `packages/coding-agent/src/utils/`, `@lina-agent-runtime/utils`, or domain modules next to your callsite (VCS wrappers via `@lina-agent-runtime/natives/vcs` and `packages/coding-agent/src/utils/active-repo-context.ts`, image handling, streams, temp files, caching). Extend central helpers rather than forking logic locally.

## Bun Over Node

Use Bun APIs where they provide a cleaner alternative; fall back to `node:*` only for what Bun doesn't cover.

|Operation|Use|Not|
|---|---|---|
|File read/write|`Bun.file()`, `Bun.write()`|`readFileSync`, `writeFileSync`|
|Spawn process|`` $`cmd` ``, `Bun.spawn()`|`child_process`|
|Sleep|`Bun.sleep(ms)`|`setTimeout` promise|
|Binary lookup|`$which("git")` from `@lina-agent-runtime/utils`|`spawnSync(["which", "git"])`|
|HTTP server|`Bun.serve()`|`http.createServer()`|
|SQLite|`bun:sqlite`|`better-sqlite3`|
|Hashing|`Bun.hash()`, `Bun.password.*`, WebCrypto|`node:crypto`|
|Path resolution|`import.meta.dir`, `import.meta.path`|`fileURLToPath` dance|
|JSON5|`Bun.JSON5.parse()` / `.stringify()`|`json5` package|
|JSONL|`Bun.JSONL.parse()` / `.parseChunk()`|`text.split("\n").map(JSON.parse)`|
|String width|`Bun.stringWidth()`|`get-east-asian-width`, custom|
|Text wrapping|`Bun.wrapAnsi()`|custom ANSI-aware wrappers|

Always use namespace imports for `node:fs/promises`, `node:fs`, `node:path`, and `node:os`. Use `isEnoent` from `@lina-agent-runtime/utils` instead of check-then-read patterns.

## Model/Provider Policy Lives in KDL

**NEVER hard-code model- or provider-conditional policy in TypeScript.** No `id.includes("claude")`, no model-name regexes, no per-model lookup tables. All of it belongs in `packages/catalog/src/compat/rules/`, compiled by `bun run gen:compat` into committed `rules.json` and resolved via `resolveModelPolicy`/`buildModel`.

- Branching on model identity in TS is allowed **only** through structured facts from `classifyModel()`.
- After editing KDL rules: run `bun run gen:compat` and commit `rules.json` alongside `.kdl`.

## Shell Command Behavior Lives in the Builtins

**NEVER pattern-match bash command text in TypeScript** to detect, rewrite, or annotate what a command does. Fix shell command behavior in its Rust builtin under `crates/builtins/src/<cmd>.rs`, deriving flag facts from the utility's clap `Command`.

## Generated Files

**NEVER edit `packages/catalog/src/models.json` or `packages/catalog/src/compat/rules.json` directly.** Edit the sources in `packages/catalog/` and regenerate via `bun run gen:compat` / `bun run gen:models`.

## Logging

Code running inside the headless engine MUST NOT use `console.log`/`error`/`warn` (stdout/stderr are reserved for protocol framing and diagnostics). Use `logger` from `@lina-agent-runtime/utils`.

## Commands

- Never use `tsc`/`npx tsc` — always `bun run check:ts`.
- Never run `cargo test` directly for engine Rust tests — use `bun run test:rs` (`cargo nextest run` + doctests).
- Build `lina-agent-runtime`: `bun lina/build.ts` (or `--release`).

## Rust Build Profiles

Profiles live in `Cargo.toml` (`dev`, `release`, `local`, `profiling`, `ci`), paired with `.cargo/config.toml` (`split-debuginfo = "unpacked"` on debuginfo profiles, `embed-metadata = false`).

## Testing Guidance

Test externally observable contracts, never internal implementation details or source-grepping (`expect(src).toContain(...)` is banned). Use `spyOn` with `vi.restoreAllMocks()` instead of Bun's `mock.module()` so suites stay isolated across files.
