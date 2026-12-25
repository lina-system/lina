# Shell utilities in process

The commands the embedded shell runs without starting a program. The [README](README.md) explains the `Host` contract
and how a host runs a command; read it before you write one. General crate rules are in the [crates guide](../AGENTS.md).

bash's own builtins (`echo`, `test`, `kill`, `printf`) are not here. They live in
`agent-runtime/crates/shell/src/bash/vm/builtins/`.

## WHERE TO LOOK

| Task | Path |
|---|---|
| Fix one command | `src/<command>.rs`, plus a folder of the same name for the large ones |
| Register a command or an alias | `src/extras.rs`, the `for_each_extra` table |
| Change argument parsing, cancellation, SIGPIPE or panic handling for all | `src/host.rs` |
| Change descriptors or stream buffering | `src/openfile.rs`, `src/stdio.rs` |
| Change the process table behind `ps`, `top`, `pgrep` and `lsof` | `src/proc_snapshot.rs`, `src/proc_match.rs` |
| Change basic regular expressions for `grep`, `sed` and `nl` | `src/bre.rs` |
| Change the refusal to walk a whole disk | `src/root_guard.rs` |
| Replace a file atomically | `src/atomic_write.rs` |
| Change `jq` language behavior | `agent-runtime/crates/vendor/`, the three `jaq` crates |

## ADDING A COMMAND

1. Write the module with a `clap` model and implement `Utility`, `AsyncUtility` or `Process`.
2. Add a `util.<name>` feature to `Cargo.toml` and list it under `utils`.
3. Declare the module in `src/lib.rs` behind that feature.
4. Add a row to the table in `src/extras.rs` with the same feature and platform condition.
5. Add the name to the expected list in `agent-runtime/crates/shell/src/shell/tests/builtins.rs`.
   The test there fails when the registry changes and checks that `NAME --help` describes that command.
6. For ported code, add the upstream notice to `LICENSE`.

## CONVENTIONS

- An option the command does not know goes to the program of that name on `PATH`. Set `DEFERS_TO_PATH = false` only when
  the command implements its full option set, as `basename` does.
- Set `RUNS_COMMANDS` only for commands that run command lines. It makes the shell fork subshells to serve them.
- A cancelled command ends with status 130. `OWNS_CANCELLATION` is for commands that report their own end, like `rsync`.
- Clippy groups are switched off for this crate in `Cargo.toml` because most of it is ported code. Compiler warnings
  still fail `check:rs`.
- `agent-runtime/rustfmt.toml` ignores this crate. Match the file you edit, and do not reformat ported code.
- Unit tests sit in the module they test. Some skip themselves with a message when a locale or a privilege is missing.

## ANTI-PATTERNS

- **Never use a path argument before `host.resolve(path)`.** The process has its own current directory, which is not the
  shell's.
- **Never read `std::env::var` or write with `println!`.** Use `host.var`, `host.stdout` and `host.stderr`. The shell's
  exported variables and redirections exist only there.
- **Never open user files with `std::fs`.** Go through `host.fs()`, or `scheme://` paths stop working.
- **Never start a user's command with `std::process`.** Use `host.run_command`, so builtins and `scheme://` paths work in
  `xargs` and `find -exec`. `host.child_env()` is for helper programs that are always external.
- **Never write a long loop without `host.is_cancelled()`.** A synchronous command runs on a
  blocking thread, which ends only when the command returns.
- **Never keep a command's state in process globals.** Pipeline stages can run the same command at the same time.

## COMMANDS

Run from `agent-runtime/`. Build one command alone to catch a missing feature dependency:

```sh
cargo nextest run -p lina-agent-runtime-builtins --no-default-features --features util.sed
cargo nextest run -p lina-agent-runtime-shell every_utility_builtin_is_registered_under_its_own_name
```

`tools/gen-charnames.py` regenerates the Unicode name table of `perl`. Its header names the input files.
