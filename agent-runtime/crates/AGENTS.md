# Runtime Rust crates

The Rust half of the agent runtime. It ships as one N-API add-on, built from `natives/`.
Read the [runtime guide](../AGENTS.md) first. `shell/`, `builtins/` and `natives/` have their own guides.

## STRUCTURE

| Folder | Role | Uses |
|---|---|---|
| `natives/` | N-API surface: the only crate JavaScript sees | all the others |
| `shell/` | Embedded bash and zsh engine, sessions, output minimizer | `builtins/`, `vcs/`, `vfs/` |
| `builtins/` | In-process commands (`rg`, `sed`, `jq`, `ps`) | `ast/`, `diff/`, `iso/`, `vfs/`, `xfs/` |
| `edit/` | Edit tool: parsing, matching, previews, staged writes | `ast/`, `diff/`, `xfs/` |
| `ast/` | tree-sitter languages, outlines, structural search | `vfs/`, `xfs/` |
| `xfs/` | Parallel walk, glob, grep, ignore rules, file watching | `vfs/` |
| `vfs/` | Async filesystem that a host can replace, including `scheme://` paths | none |
| `vcs/` | git (gitoxide) and Jujutsu in process | `iso/` |
| `iso/` | Copy-on-write clones and overlay work trees | `diff/` |
| `diff/` | jsdiff-compatible diff core | none |
| `web/` | Web reader and HTML to Markdown, with no network code | none |
| `vendor/` | Patched copies of crates.io crates | none |

## WHERE TO LOOK

| Task | Path |
|---|---|
| Change how a site or feed is read | `web/src/sites/`, `web/src/feed.rs`, `web/src/reader.rs` |
| Change what the model reads about the edit tool | `edit/prompts/`, `edit/grammars/` |
| Change an edit mode | `edit/src/modes/`, with fixtures in `edit/tests/fixtures/` |
| Change search, glob or ignore behavior for every tool | `xfs/src/grep/`, `xfs/src/glob.rs`, `xfs/src/ignore.rs` |
| Add a language or grammar | `ast/src/language/mod.rs` |
| Add a crate, a shared dependency or a build profile | `agent-runtime/Cargo.toml` |
| Change which tests must run alone | `agent-runtime/.config/nextest.toml` |

## CONVENTIONS

- LINA's own crates are named `lina-agent-runtime-<role>`. Vendored crates and the add-on keep their old names
  ([names that stay](../../docs/development/modules.md#compatibility-and-history)).
- List a new crate in `members` of `agent-runtime/Cargo.toml` by hand. The manifest avoids a glob because a leftover
  folder without a manifest would break the whole workspace.
- Put shared versions in `[workspace.dependencies]` and lint levels in `[workspace.lints]`.
- An `#[allow]` needs a `reason`, and an `unsafe` block needs a `SAFETY` comment. Clippy reports both.
- Unwinding stays on in release builds, because command and task boundaries turn a panic into a failure.

## ANTI-PATTERNS

- **Do not fetch inside `web/`.** The reader is a state machine that asks its caller for each URL.
- **Do not reword errors in `edit/` casually.** They match the TypeScript they replaced, and models are trained on them
  (`edit/src/lib.rs`). The parity tests in `edit/tests/` compare results with stored fixtures.
- **Do not join `scheme://` paths with `std::path`.** Use the helpers of `vfs/src/path.rs`, which keep the URL spelling.
- **Do not edit `ast/src/language/wasm_grammars.rs`.** It is a generated table of grammar files and digests.
  Its generator, `agent-runtime/scripts/gen-grammars.ts`, still writes to a folder that no longer exists; fix that path first.
- **Do not change a vendored crate silently.** Record it under "Local changes" in that crate's `README.md`.
- **Do not trust green CI as a test result.** CI runs `check:rs` (format and Clippy) and builds the add-on. Only
  TypeScript tests exercise it there. No CI job runs the Rust tests of these crates, so run them yourself.

## COMMANDS

Run from `agent-runtime/`:

```sh
bun run check:rs    # rustfmt check and Clippy with warnings denied
bun run test:rs     # nextest, then doc tests
OMP_FORCE_RUST_TASKS=1 bun run test:rs    # when only fixtures, TOML or data files changed
```

Without the variable, `agent-runtime/scripts/run-rs-task.ts` skips the run if it sees no Rust change. It sees `.rs` files and
Cargo manifests, but misses other files in these crates. Read its first output line: `Running` or `Skipping`.

The Bazel files came with the fork. This repository has no Bazel workspace file, so Cargo is the build.
