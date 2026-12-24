# LINA Helper (`lina-helper`)

> Architecture: [Services](../../../docs/ARCHITECTURE.md#services)

A signed macOS companion app (`app.lina-os.helper`, installed at `/Applications/LINA Helper.app`) that holds macOS privacy grants (Accessibility, Screen Recording, and Full Disk Access for local channel stores) and performs bounded screen, accessibility, and read-only channel store actions instead of granting TCC permissions to individual tools.

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../../../docs/ARCHITECTURE.md#services) defines `lina-helper` as an owner-device companion connected directly to `lina-core` through the `permissions` domain, while whole-device macOS nodes manage their own OS permissions inside `lina-node`. Today, `lina-helper` listens only on a local Unix socket (`lina-helperctl`), and macOS `lina-node` still probes `/Applications/LINA Helper.app/Contents/Helpers/cua-driver permissions status --json` to report macOS grants.

## Layout

| Path | Contents |
| --- | --- |
| `app/` | SwiftPM package for `LINA Helper.app`, `lina-helperctl`, `Resources/PolicyProfiles.json`, and `cua-driver.pin` |
| `tools/` | `sign.py`, `install.py`, `bundle_cua.py`, `smoke.sh`, and unit tests |
| `docs/capture.md` | Activity capture: streams, conditions, switches, and the contract for the core's transport |
| `docs/install.md` | Build, Developer ID signing, root/user-mode installation, upgrade, and rollback runbook |
| `unlock/` | Experimental macOS screen-unlock package (not integrated into `lina-helper` or `lina-core`) |

## Build and test

```sh
make test                    # Swift tests on macOS + portable unlock tests everywhere
make app                     # macOS: build and ad-hoc sign build/LINA Helper.app
make clean                   # remove build outputs
make -C unlock native-check  # unlock native checks (macOS)
```

In a sandbox that blocks SwiftPM sandboxing, pass `SWIFT_FLAGS=--disable-sandbox`. `make app` signs ad-hoc only; Developer ID signing and installation are in [docs/install.md](docs/install.md).

## Local socket, policy, and actions

- **Peer checks.** Team-signed builds accept only peers with the same team signature and matching UID (or root). Ad-hoc builds reject all clients unless the helper runs with `LINA_HELPER_DEV=1`.
- **Policy file.** Default path is `/Library/Application Support/LINA Helper/policy.json` (must be a regular, root-owned file without group/world write bits; invalid or unsafe files fail closed to `status` and `permissions`). Missing policy selects built-in `observe`.
  - `observe`: `status`, `permissions`, `cua.status`, `screenshot` (`timeout_s: 15`), `ax.tree` (`max_depth: 8`, `max_nodes: 2000`).
  - `operate`: adds `cua.restart`, `cua.lease`, and `cua.release` (`app/Resources/PolicyProfiles.json`) and supervises the bundled `cua-driver` child.
  - `channels.read` (explicit read-only permission): grants reading KakaoTalk and macOS Messages stores from a read-only local copy and handing only new messages to `POST /api/lina/channels/intake` every 10 minutes (KakaoTalk first, then Messages). Granting `{"actions": {"channels.read": {}}}` allows reading those stores and nothing else -- it does not enable `screenshot`, `ax.tree`, or `cua.*`. KakaoTalk SQLCipher keys are derived in memory only (PBKDF2-HMAC-SHA256, 100,000 rounds, from `IOPlatformUUID` and the account user ID), wiped after decryption, and never stored, logged, or sent to the core. Every SMS room is handed in, also one the owner never wrote in, so sign-in codes sent by SMS are too. Every pass (including empty passes and failures such as `key_mismatch` or `grant_refused`) is reported to the core.
  - `capture.typed_text`, `capture.app_switches`, `capture.clicks`, `capture.clipboard` (explicit, one per stream): allow activity capture. Other callers can switch a stream off and use `capture.pause`; only the owner, in the menu bar item, can switch one on or end a pause. Nothing is collected until the core's capture transport is connected; see [docs/capture.md](docs/capture.md).
- **CLI usage.** `lina-helperctl ACTION [--arg k=v]... [--json ARGS] [--out PATH|-] [--caller NAME]`. Responses are JSON; `--out -` writes file bytes to stdout and the JSON response to stderr.

```sh
export LINA_HELPER_HOME="$(mktemp -d -t lina-helper)"
LINA_HELPER_DEV=1 "build/LINA Helper.app/Contents/MacOS/lina-helper" &
helper_pid=$!
"build/LINA Helper.app/Contents/Helpers/lina-helperctl" status --caller local-test
"build/LINA Helper.app/Contents/Helpers/lina-helperctl" permissions
kill "$helper_pid"
```

Desktop action examples (under `operate` with Screen Recording and Accessibility grants):

```sh
lina-helperctl screenshot --arg display=main --out - > screenshot.png
lina-helperctl ax.tree --arg app=frontmost --json '{"depth":4,"max_nodes":100}'
lina-helperctl cua.status
lina-helperctl cua.lease --json '{"holder":"worker-1","ttl_s":300}'
lina-helperctl cua.release --json '{"holder":"worker-1"}'
```

`tools/smoke.sh BUNDLE_ID` runs manual checks (`status`, `permissions`, `screenshot`, `ax.tree`, `cua.status`) against a running helper; CI does not run it.
