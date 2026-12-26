# Native add-on

The N-API crate that exposes the Rust crates to the TypeScript runtime. Most modules only convert arguments, schedule the
work and convert results; the logic belongs in the crate they wrap. General crate rules are in the
[crates guide](../AGENTS.md). The JavaScript loader and its tests are in `agent-runtime/packages/natives/`.

## WHERE TO LOOK

| Task | Path |
|---|---|
| Expose or change a shell option | `src/shell.rs`, `src/shell/` |
| Change which file changes a shell run reports | `src/shell/changes.rs`, `src/shell/change_privacy.rs` |
| Pass a JavaScript filesystem to the shell | `src/shell/vfs.rs` |
| Change the edit tool's boundary | `src/edit.rs` (engine: `agent-runtime/crates/edit/`) |
| Change search or file discovery bindings | `src/grep.rs`, `src/glob.rs`, `src/fd.rs` |
| Change the project tree and `AGENTS.md` files found at startup | `src/workspace.rs` |
| Change git and Jujutsu bindings | `src/vcs.rs` |
| Schedule work, cancel it or contain a panic | `src/task.rs` |
| Count tokens for a model family | `src/tokens.rs`, `src/utok/`, vocabularies in `data/` |
| Read crash reports or change them | `src/crash_handler.rs` |
| Keep SQLite locks safe from other closes of the file | `src/held_files/` |
| Change module load or the Windows thread pools | `src/lib.rs` |

## CONVENTIONS

- The package is `lina-agent-runtime-natives`, but the library stays `pi_natives`. The shipped add-on's file name depends
  on it (`Cargo.toml`).
- Pick the scheduler in `src/task.rs` by the kind of work:
  - `blocking`: CPU work or blocking calls, on libuv's pool.
  - `filesystem` and `filesystem_future`: walks and searches. They have their own runtime, because a slow disk would
    otherwise stop every native call.
  - `future`: async work that waits.
- Long work takes a `CancelToken` and calls `heartbeat()` regularly.
- Read JavaScript strings through `src/js.rs`, which reuses buffers. `src/text.rs` works in UTF-16 to avoid conversions.
- Tests that replace the panic hook use `SilenceHook` from `src/testing.rs`, because the hook is shared by all threads.
- Tokenizer tests compare with `fixtures/`. The sources and limits of each vocabulary are in
  [the data README](data/README.md).

## ANTI-PATTERNS

- **Never start a thread while the module loads.** The loader lock is held, and on Linux it can deadlock Bun.
  The Windows runtime is installed by a separate call after load (`src/lib.rs`).
- **Never let a panic cross the N-API callback.** It aborts the whole runtime. Build tasks with the helpers in
  `src/task.rs`, not with a bare `AsyncTask`.
- **Never edit the generated bindings:** `agent-runtime/packages/natives/native/index.d.ts` and the marked block of
  `agent-runtime/packages/natives/native/index.js`. The build writes both from the `#[napi]` items. Commit them with the
  Rust change.
- **Never put the release version in Rust code.** The build stamps it into the finished file, and the loader compares it
  with `agent-runtime/packages/natives/package.json`, so an add-on from another release fails at load.
- **Never remove `libm`, `-Bsymbolic` or `src/bundled_libc.rs` as unused.** Together they keep the Linux add-on
  loadable on old glibc versions (`build.rs`).
- **Never edit the `.zst` files in `data/`.** They are generated, and some have a licence or notice file beside them.
  The generator scripts that the data README names are not in this repository.

## COMMANDS

Run from `agent-runtime/`:

```sh
bun run build:native                                  # build the add-on, index.d.ts and index.js
cargo nextest run -p lina-agent-runtime-natives       # Rust unit tests
bun --cwd=packages/natives run test                   # the add-on as JavaScript sees it; build first
```

`LINA_AGENT_RUNTIME_NATIVE_CARGO_PROFILE` selects the Cargo profile of the build. The default is `local`.
This crate is a `cdylib`, so its doc examples are never run. Write a unit test instead.
