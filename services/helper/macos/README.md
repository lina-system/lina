# LINA Helper (`lina-helper`)

> Architecture: [Services](../../../docs/ARCHITECTURE.md#services)

A signed macOS companion app (`app.lina-os.helper`, installed at `/Applications/LINA Helper.app`) that holds macOS privacy grants (Accessibility, Screen Recording, and Full Disk Access for local channel stores) and performs bounded screen, accessibility, and read-only channel store actions instead of granting TCC permissions to individual tools.

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../../../docs/ARCHITECTURE.md#services) defines `lina-helper` as an owner-device companion connected directly to `lina-core` through the `permissions` domain, while whole-device macOS nodes manage their own OS permissions inside `lina-node`. Today, `lina-helper` listens only on a local Unix socket (`lina-helperctl`), and macOS `lina-node` still asks the bundled `/Applications/LINA Helper.app/Contents/Helpers/cua-driver call check_permissions` to report macOS grants. That command needs a running CuaDriver daemon and never starts one.

## Layout

| Path | Contents |
| --- | --- |
| `app/` | SwiftPM package for `LINA Helper.app`, `lina-helperctl`, `Resources/PolicyProfiles.json`, `cua-driver.pin`, and `Sources/HelperCore/excluded-apps.txt` |
| `tools/` | `sign.py`, `install.py`, `bundle_cua.py`, `smoke.sh`, and unit tests |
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
- **Sockets.** `helper.sock`, `cua.sock` and `cua-daemon.sock` live in `$(getconf DARWIN_USER_CACHE_DIR)app.lina-os.helper`, a short per-user folder with mode `0700`. With `LINA_HELPER_HOME` set they live in its `run/` folder. macOS allows 103 bytes for a socket path; the helper and `lina-helperctl` fail with a message that says so when a path is longer. `lina-helperctl cua.status` prints the paths of `cua.sock` and `cua-daemon.sock`.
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

## Bundled `cua-driver`

The app bundles `cua-driver` 0.84.1 (MIT, [trycua/cua](https://github.com/trycua/cua)), pinned by SHA-256, team and CDHash in `app/cua-driver.pin`. Upstream marks every driver release as a pre-release on GitHub; a plain `x.y.z` version is its stable release. To upgrade, change the pin and `CuaDriverPin.swift`, then compare the tool and method lists in `CuaGate.swift` with the new release.

- **Launch.** Under `operate` the helper starts the driver directly as its own child with `CUA_DRIVER_EMBEDDED=1`, never through `open` or `NSWorkspace`, so macOS charges screen and accessibility use to LINA Helper. The child gets a new environment and nothing named `CUA_DRIVER_*` from the helper's own. `CUA_DRIVER_RS_HOME` is the private `cua-driver/` folder (`0700`) in the helper's home, `CUA_DRIVER_DISABLE_UNRESTRICTED=1` locks the permission mode, and update checks and telemetry are off. The driver still reads `~/.cua-driver/config.json`, which upstream ties to `HOME`.
- **Allowed tools.** The gate on `cua.sock` forwards only the methods and tools listed in `CuaGate.swift`. A tool that an upgrade adds stays off until it is listed. Capture of a whole display, scripts, batched steps, quitting apps, driver settings, recording, the clipboard, every `browser_*` tool and `get_browser_state` are off.
- **Named target.** A call that reads or acts on an app must name it by `pid` or `window_id` (`launch_app`: by `bundle_id`). An `element_token` alone is not enough. A target that has no bundle id is refused.
- **Excluded apps.** Password managers, Keychain and Passwords, macOS authentication prompts, System Settings, and LINA's own apps are refused as a target under every policy. `screenshot` and `ax.tree` follow the same list, and a screenshot of a display leaves the windows of these apps out. The one copy of the list is `app/Sources/HelperCore/excluded-apps.txt`, compiled into the helper. The list does not cover a web page inside an allowed browser. The driver's lists of apps and windows, and its report of windows that opened during an action, still name these apps and show their window titles. `launch_app` is checked only by its `bundle_id`; its other fields reach the app unchecked.

`tools/smoke.sh BUNDLE_ID` runs manual checks (`status`, `permissions`, `screenshot`, `ax.tree`, `cua.status`) against a running helper; CI does not run it.
