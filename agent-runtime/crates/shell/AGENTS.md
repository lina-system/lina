# Embedded shell

A bash 5.3 engine with a zsh dialect that runs inside the runtime process, plus the host that connects it to files,
programs and the agent. General crate rules are in the [crates guide](../AGENTS.md).

## STRUCTURE

| Folder | Role |
|---|---|
| `src/bash/` | The engine: syntax, patterns, IR and VM |
| `src/sys/` | OS side of a host: spawning, process groups, native files |
| `src/shell/`, `src/host/`, `src/tools/` | The agent's shell: runs, host, commands that run other commands |
| `src/git/` | Shared-checkout guard and in-process `git worktree add` |
| `src/minimizer/` | Optional shortening of command output |
| `src/process/`, `src/bin/obash/` | The engine as a normal shell process; `obash` is its binary for tests and benchmarks |
| `src/testkit/` | Fake host, in-memory filesystem, fault injector, golden checks |

## WHERE TO LOOK

| Task | Path |
|---|---|
| Fix a bash builtin (`printf`, `read`, `trap`) | `src/bash/vm/builtins/` |
| Fix a utility such as `grep` or `sed` | `agent-runtime/crates/builtins/` |
| Change which command wins for a name | `src/extras.rs` (its header gives the full order) |
| Change `timeout`, `nohup`, `git` or `urlmap` | `src/tools/` |
| Change an engine error message | `src/bash/diag.rs` |
| Change the write limit set by the LINA core | `src/confine.rs`, tested in `src/shell/tests/confine.rs` |
| Change the command analysis behind `bash` approval | `src/approval.rs` |
| Shorten the output of one more program | `src/minimizer/defs/` (TOML) or `src/minimizer/filters/` (Rust) |
| Change persistent sessions or cancellation | `src/session.rs`, `src/cancel.rs` |

## CONVENTIONS

- The engine reaches files, programs, terminals and sockets through the traits in `src/bash/host.rs`, `src/bash/fs.rs`,
  `src/bash/term.rs` and `src/bash/socket.rs`. Add a new side effect to such a trait, then implement it in the hosts.
- Shell state lives in the `StateStore` (`src/bash/store.rs`). The engine writes each change through and keeps no copy.
- Code ported from bash and zsh keeps the single-letter names of the C sources, so the two can be compared.
- A minimizer definition carries its own `[[tests.<name>]]` cases. A unit test in `src/minimizer/engine.rs` runs them.
- `build.rs` joins the TOML definitions into one file, so a new definition needs no registration.

## ANTI-PATTERNS

- **Never block in `Fs`, `File`, `Task::poll` or `ExtProc::poll_wait`.** One thread steps every virtual process. Return
  `Pending` and wake the waker (`src/bash/fs.rs`, `src/bash/host.rs`).
- **Never run a confined shell without its Landlock ruleset.** A ruleset that cannot be applied must run nothing. The
  test `a_ruleset_that_cannot_be_applied_runs_nothing` holds this.
- **Never add an IR op without raising `IR_VERSION`** (`src/bash/ir/mod.rs`). Restore uses it to reject old frames.
- **Never go back to deriving `IntoStaticStr` or `Display` on enums that use `src/bash/packed_names.rs`.** That adds
  load-time relocations to every shell start; the file has the measurements.
- **Never let the embedded host take signals, the terminal or inherited descriptors.** They belong to the runtime
  process (`src/host.rs`). Only the process shell in `src/process/` may own them.
- **Never bless a golden file to get a green test.** Read the diff first. Completion screens may only be written from a
  real zsh; `tests/zsh_comp_pty.rs` refuses otherwise.
- **Never build a product with `alloc-stats` or `no-safepoint-check`.** Both are for measurement, and the second breaks
  cancel and pause (`Cargo.toml`).

## COMMANDS

Run from `agent-runtime/`:

```sh
cargo nextest run -p lina-agent-runtime-shell                              # this crate
cargo nextest run -p lina-agent-runtime-shell --test minimizer_fixtures    # long output must shrink to 40% or less
OBASH_BLESS=1 cargo nextest run -p lina-agent-runtime-shell --test obash events_golden    # rewrite the event golden
```

To add a minimizer fixture, put `<case>.cmd` and `<case>.raw` in a family folder under `tests/fixtures/minimizer/`.
Its harness, `tests/minimizer_fixtures.rs`, explains the optional `.exit` and `.min` files.
