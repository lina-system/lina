# Notes verification map
Maintained source for verifying Notes' user-facing behavior. Read this index first, then use the matching feature recipe.

## Baseline preconditions
- Launch Notes at `http://127.0.0.1:4173` with `NOTES_DATA_DIR=$TMPDIR/notes-verify-$RUN_ID`, seeded notes `Quarterly plan` and `Grocery list`, and `control-notes` + `notes` CLI on `PATH`.
- Run `control-notes doctor` verifying URL, data directory, and build revision; never drive an instance started outside this run.

## Driving conventions & Proof conventions
- Start from baseline; prefer ARIA roles/accessible names over CSS/DOM selectors; keep quoted flags/names literal; run browser via `control-notes browser` and CLI via `control-notes cli -- <command>`. Restore seeded data after mutations without deleting proof artifacts.
- Capture both user action and resulting state: UI proof needs ARIA snapshot + screenshot with app identity; CLI proof needs command, stdout, stderr, exit code; mutation proof needs a read-only second view of stored data. Record feature ID + entry point with every artifact; report unreachable paths with attempted command and unmet precondition (never substitute another path).

## Feature entry contract
Each feature file has H1 title, 1-paragraph summary, and four H2 sections in order (no implementation internals — only user paths, stable handles, state, commands, observable proof):
1. `Sub-features`: short IDs + 1-line behaviors.
2. `How to get to it (user POV)`: all user entry points.
3. `Driving it with <harness>`: `Preconditions:` + labeled bullets pairing user action, exact command, and observable result.
4. `Gotchas`: traps that waste or invalidate runs.

## Features
- [Create a note](./create-note.md) covers browser and CLI creation, cancellation, persistence, and cleanup.
- [Search notes](./search.md) covers toolbar, keyboard, and CLI search with matching, empty, and clear states.
