# LINA Helper

One signed macOS app that holds the privacy permissions (Accessibility, Screen Recording, later Full Disk Access and Automation) on an agent Mac. LINA Worker (`lina-runner`), local tools, and scripts ask it to perform bounded actions (take a screenshot, read the accessibility tree, or drive the screen through the bundled `cua-driver`) over a local socket instead of each tool getting its own grant.

- Bundle ID `app.lina-os.helper`, installed at `/Applications/LINA Helper.app`, signed by the team Developer ID. Same bundle ID and same team signature keep grants across updates and reboots.
- Requests: newline-delimited JSON over a Unix socket in the user's Application Support folder; peer UID and code signature checked; actions limited by a root-owned policy file; every request in an audit log.
- On macOS work machines, LINA Worker (`lina-runner`) queries `/Applications/LINA Helper.app/Contents/Helpers/cua-driver permissions status --json` to report macOS `screen_recording` and `accessibility` grants back to the LINA server and LINA web app. Local callers and SSH scripts invoke `lina-helperctl`. See [docs/install.md](docs/install.md) for installation and upgrades.
- No MDM, no generic command execution, no edits to the TCC database.

Full design: [docs/design.md](docs/design.md).

## Layout

| Path | What |
|---|---|
| `docs/design.md` | design: identity, permissions, API, audit, updates, unlock absorption, client |
| `app/` | LINA Helper app and `lina-helperctl` (Swift) |
| `unlock/` | imported macOS unlock package (`AuthorizationPlugin`, root helper, GUI agent, installer); planned for v1 absorption |

## Build and test

```sh
make test          # everything that runs without a Mac GUI session (also on Linux; CI runs it through tests/helper/)
make app           # macOS: build and ad-hoc sign build/LINA Helper.app
make clean         # remove app and unlock build products
make -C unlock native-check   # unlock package native checks (macOS)
```

The app uses SwiftPM under `app/` and only Apple frameworks. `make test` runs Swift
tests on macOS and the existing unlock tests everywhere. `make swift-test` runs
only the Swift tests. In an enclosing sandbox that prevents SwiftPM from creating
its own sandbox, pass `SWIFT_FLAGS=--disable-sandbox` to make. Tests that require a
named Unix listener explicitly skip if the environment forbids `bind`; socketpair
transport and connection-handler tests still run.

`make app` signs only ad-hoc, with no signing identity or keychain access. It does
not install or launch anything. Developer ID signing and installation are separate
future work.

## Local development

Ad-hoc helpers reject all clients unless **the helper process** has
`LINA_HELPER_DEV=1`. With a team signature, valid peer code must have the same team,
even in development mode. All modes also require the peer UID to be the helper's
UID or root. For an isolated manual run on macOS:

```sh
export LINA_HELPER_HOME="$(mktemp -d -t lina-helper)"
LINA_HELPER_DEV=1 "build/LINA Helper.app/Contents/MacOS/lina-helper" &
helper_pid=$!
"build/LINA Helper.app/Contents/Helpers/lina-helperctl" status --caller local-test
"build/LINA Helper.app/Contents/Helpers/lina-helperctl" permissions
kill "$helper_pid"
```

The override is the helper's state directory: the socket is `run/helper.sock` and
test audit logs are in `logs/` below it. Without an override, state and logs use
the locations in the design. Logs redact string arguments to UTF-8 byte length
and SHA-256; content arrays/objects use their canonical JSON byte length and hash.
The screen-recording `next_alert` field is an estimate from the first observed
grant, or `null` when unavailable; no privacy databases are read or modified.

The CLI accepts `ACTION [--arg k=v]... [--json ARGS] [--out PATH|-] [--caller NAME]`.
`--arg` values are strings; use `--json` for typed values. Later options replace
earlier keys. Requests include caller, parent PID and `SSH_CLIENT` attribution.
Responses are JSON and the exit status is zero only on success. For an action
returning a file, `--out PATH` copies it without overwriting an existing file;
`--out -` streams bytes to stdout and prints the JSON response to stderr.

The policy schema is `{"actions":{"action.name":{"limit_name":123}}}`. The
default file is `/Library/Application Support/LINA Helper/policy.json`. Only a
regular, root-owned file without group/world write bits is accepted; symlinks,
invalid JSON and unreadable files fail closed to `status` and `permissions`.
A missing policy selects built-in `observe` (`status`, `permissions`, `cua.status`,
`screenshot` and `ax.tree`). A safe file can also select `{"profile":"observe"}` or
`{"profile":"operate"}`; operate adds `cua.restart`, `cua.lease`, `cua.release`,
and starts the bundled `cua-driver` daemon.
`status` reports the active policy and `lina-helperctl policy` prints just that
metadata. `LINA_HELPER_POLICY` overrides the path only in ad-hoc builds when
`LINA_HELPER_DEV=1`; team-signed helpers ignore both variables. Ownership checks
still apply. Action implementations receive their policy limits and a
deadline through `ActionContext`. The helper serves `status`, `permissions`,
`screenshot`, `ax.tree`, `cua.status`, `cua.restart`, `cua.lease`, and
`cua.release` through `ActionDispatcher`.

See [docs/install.md](docs/install.md) for root and admin-user installation over SSH.

## Status

v0 accepted on `agent-mac` ([docs/acceptance.md](docs/acceptance.md)), with embedded `cua-driver` 0.38.0 and gate enforcement. Unlock integration (`unlock/`) and Full Disk Access/Automation actions (`file.read`, `events.send`) remain planned work.

## Desktop actions

Enable actions with a profile or policy object, for example:

```json
{"profile":"operate"}
```

Screenshot requires Screen Recording; `ax.tree` and `cua-driver` input actions
require Accessibility. Missing grants return `permission_missing` with
`screen_recording` or `accessibility`. Every action rejects unknown argument keys.
Numeric arguments require `--json`; `--arg` supplies strings.

```sh
lina-helperctl screenshot --arg display=main --out - > screenshot.png
lina-helperctl screenshot --json '{"window":123}' --out window.png
lina-helperctl ax.tree --arg app=frontmost --json '{"depth":4,"max_nodes":100}'
lina-helperctl cua.status
lina-helperctl cua.lease --json '{"holder":"lina-worker-1","ttl_s":300}'
lina-helperctl cua.release --json '{"holder":"lina-worker-1"}'
```

Screenshot defaults to the main display and accepts a numeric display ID or window
ID, exclusively. It uses SCScreenshotManager (macOS 14+) and returns PNG `path`,
`width`, and `height`. Outbox directories are `0700`, files `0600`; files older
than ten minutes are removed on startup, each authenticated decoded request, and
hourly. `--out -` writes only file bytes to stdout and the JSON response as the
last line of stderr.

`ax.tree` returns `elements`, including the app root at path `0`; each suffix is
a zero-based child index (`0/3/1`). Depth zero includes just the root. Each element
has `path`, `role`, `subrole`, `title`, `value`, `frame` (`x`, `y`, `width`, `height`
in global points), and `enabled`; unavailable attributes are `null`. Strings are
truncated to 512 characters. Depth and node budgets default to the policy limits
(8 and 2000 when absent). Requests above those limits are rejected. Defensive
ceilings are depth 64 and 10,000 nodes.

Policy `timeout_s` can shorten the built-in deadline (15 seconds for screenshots,
10 seconds otherwise). AX responses have a separate 128 MiB transport ceiling;
requests retain their 64 KiB limit.

For manual checks against a running helper with grants and enabled policy, use
`tools/smoke.sh BUNDLE_ID`. Set `LINA_HELPERCTL` if the CLI is not on PATH. The
script checks `status`, `permissions`, `screenshot`, `ax.tree` on the supplied
bundle ID, and `cua.status`. This is not run by CI.
