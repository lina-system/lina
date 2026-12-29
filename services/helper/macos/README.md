# LINA Helper (`lina-helper`)

> Architecture: [Services](../../../docs/ARCHITECTURE.md#services)

A signed macOS companion app (`app.lina-os.helper`, installed at `/Applications/LINA Helper.app`) that holds macOS privacy grants (Accessibility, Screen Recording, and Full Disk Access for Messages) and performs bounded screen, accessibility, and read-only channel store actions instead of granting TCC permissions to individual tools.

> **Current implementation vs ARCHITECTURE.** [ARCHITECTURE.md](../../../docs/ARCHITECTURE.md#services) defines `lina-helper` as an owner-device companion connected directly to `lina-core` through the `permissions` domain, while whole-device macOS nodes manage their own OS permissions inside `lina-node`. Today, `lina-helper` listens only on a local Unix socket (`lina-helperctl`), and macOS `lina-node` still asks the bundled `/Applications/LINA Helper.app/Contents/Helpers/cua-driver call check_permissions` to report macOS grants. That command needs a running CuaDriver daemon and never starts one.

## Layout

| Path | Contents |
| --- | --- |
| `app/` | SwiftPM package for `LINA Helper.app`, `lina-helperctl`, `Resources/PolicyProfiles.json`, `cua-driver.pin`, and `Sources/HelperCore/excluded-apps.txt` |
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
  - `channels.read` (explicit read-only permission) lets the helper read a local copy of the macOS Messages store every 10 minutes. It sends new iMessage, RCS and SMS messages to `POST /api/lina/channels/intake`, including SMS sign-in codes even in chats where the owner never replied. Rooms the owner left out are skipped. The helper reports every pass, including empty passes and failures such as `grant_refused`. Granting `{"actions": {"channels.read": {}}}` alone leaves `screenshot`, `ax.tree` and `cua.*` disabled.
  - `channels.pull` (explicit read-only permission) answers [the Messages plugin](#messages-plugin). It is separate from `channels.read` because it returns message text to `lina-helperctl`, which any program of the same user can start.
  - `screen.next`, `screen.outline`, `screen.values`, `screen.text` (explicit permission, in no built-in profile): grants [reading the window in front](#reading-the-window-in-front). Grant all four with `{"actions": {"screen.next": {}, "screen.outline": {}, "screen.values": {}, "screen.text": {}}}`; this allows nothing else.
  - `capture.typed_text`, `capture.app_switches`, `capture.clicks`, `capture.clipboard` (explicit, one per stream): allow activity capture. Other callers can switch a stream off and use `capture.pause`; only the owner, in the menu bar item, can switch one on or end a pause. Nothing is collected until the core's capture transport is connected; see [docs/capture.md](docs/capture.md).
- **Sockets.** `helper.sock`, `cua.sock` and `cua-daemon.sock` live in `$(getconf DARWIN_USER_CACHE_DIR)app.lina-os.helper`, a short per-user folder with mode `0700`. With `LINA_HELPER_HOME` set they live in its `run/` folder. macOS allows 103 bytes for a socket path; the helper and `lina-helperctl` fail with a message that says so when a path is longer. `lina-helperctl cua.status` prints the paths of `cua.sock` and `cua-daemon.sock`.
- **Secure fields.** No helper action returns the value or the label of a field with the secure role, `ax.tree` included. The value is not read, and nothing below such a field is read. An element whose role or subrole cannot be read is treated as such a field, except the application itself. The text that names another field is left out when it is below a secure field or when that cannot be checked.
- **Machine report.** With `LINA_CORE_URL` and `LINA_CORE_TOKEN` set, the helper reports its version and missing OS permissions to `PUT /api/lina/machines/reports/{name}` at start and every 10 minutes. `LINA_HELPER_MACHINE` must be this computer's name in the [machine roster](../../../docs/core/machines.md#the-roster).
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

## Messages plugin

`lina-helperctl channel-plugin` is a [collector plugin](../../../crates/lina-channels/README.md#collector-plugins) for macOS Messages (iMessage, RCS and SMS). The core starts it for each pass, writes one request to its standard input and reads one batch. The core decides when to read, keeps the cursor and names the excluded rooms. The command relays the request to the helper app over the local socket, so only the signed app needs Full Disk Access. It needs no environment variables, and the policy `{"actions":{"channels.pull":{}}}`.

- **Cursor.** Treat it as opaque. Store it only together with the messages of its batch. The helper keeps no state for these reads.
- **Edits and unsent messages.** They come again with `edited_us`, once per change. An unsent message has an empty `body`. A change that reaches this Mac more than 7 days after it was made is missed. So is a late change when more than 256 newer ones were read since.
- **Limits.** A batch ends after about 8 MiB or 5,000 messages, and the next pass goes on from the cursor. A message that would exceed the 1 MiB of a line is cut and ends in `... [truncated]`. The request has to fit in the 64 KiB of the socket, excluded rooms included. A longer one fails and nothing is read.
- **Excluded rooms.** They are left out in the query. After a room is let in again, the messages that arrived meanwhile are not read later, except one that was edited or unsent.
- **Left out.** Reactions, votes and group events, because version 1 of the contract has no field for them.

| `status` | `code` | Reason |
| --- | --- | --- |
| `partial` | `unreadable` | A message without text the helper can decode was skipped. |
| `failed` | `grant_refused` | The policy lacks `channels.pull`, the app lacks Full Disk Access, or the app refused the command's signature. |
| `failed` | `unavailable` | The helper does not run, is busy or took over 60 s, or the store is missing or cannot be read. |
| `failed` | `bad_request` | The cursor is not one of this version, or the request is too long. |

A request that is not version 1 or names no `excluded_rooms` gets no batch, only an error on standard error and exit code 1.

## Bundled `cua-driver`

The app bundles `cua-driver` 0.84.1 (MIT, [trycua/cua](https://github.com/trycua/cua)), pinned by SHA-256, team and CDHash in `app/cua-driver.pin`. Upstream marks every driver release as a pre-release on GitHub; a plain `x.y.z` version is its stable release. To upgrade, change the pin and `CuaDriverPin.swift`, then compare the tool and method lists in `CuaGate.swift`, and how `CuaTargetGuard.swift` reads a call, with the new release.

- **Launch.** Under `operate` the helper starts the driver directly as its own child with `CUA_DRIVER_EMBEDDED=1`, never through `open` or `NSWorkspace`, so macOS charges screen and accessibility use to LINA Helper. The child gets a new environment and nothing named `CUA_DRIVER_*` from the helper's own. `CUA_DRIVER_RS_HOME` is the private `cua-driver/` folder (`0700`) in the helper's home, `CUA_DRIVER_DISABLE_UNRESTRICTED=1` locks the permission mode, and update checks and telemetry are off. The driver still reads `~/.cua-driver/config.json`, which upstream ties to `HOME`.
- **Allowed tools.** The gate on `cua.sock` forwards only the methods and tools listed in `CuaGate.swift`. A tool that an upgrade adds stays off until it is listed. Capture of a whole display, quitting apps, driver settings, recording, the clipboard, `get_browser_state` and `browser_motion_policy` are off. `run_steps` works under [the rules for input](#computer-use-and-excluded-apps), and so do the other `browser_*` tools. But apart from `browser_prepare` these need a `target_id`, and in 0.84.1 only `get_browser_state` makes one, so none of them can act on a page through the gate today.
- **Named target.** A call that reads an app must name it by `pid` or `window_id`, and `launch_app` by `bundle_id`. Input that names no target goes to the window in front, which is then checked. A target that has no bundle id is refused.
- **Excluded apps.** Password managers, Keychain and Passwords, macOS authentication prompts, System Settings, and LINA's own apps are refused as a target under every policy. `screenshot`, `ax.tree` and the `screen.*` actions follow the same list, and a screenshot of a display leaves the windows of these apps out. The one copy of the list is `app/Sources/HelperCore/excluded-apps.txt`, compiled into the helper. The list does not cover a web page inside an allowed browser. Lists of apps and windows, and the driver's report of windows that opened during an action, leave these apps out, and every app without a bundle id. `launch_app` takes only `bundle_id`, `creates_new_application_instance` and `session`, because its other fields (`urls`, launch arguments, an inspector port) would reach the app unchecked.

### Computer use and excluded apps

Under `operate`, the gate at `cua.sock` refuses input aimed at a window of an excluded app. LINA's own apps are among them, so that an agent cannot answer an approval card in the owner's place. A window belongs to an excluded app when the verified signing identifier or the bundle id of the process that owns it is on the list. Its title does not count.

| Call | Rule |
| --- | --- |
| Names a `pid` or `window_id`, at any depth | Every one is checked. One of an excluded app, or one whose owner cannot be verified, refuses the whole call. |
| Names none | The window in front is checked. A pointer or keyboard call for the whole screen (`scope: "desktop"`) and an `element_token` without a `pid` are refused. |
| Names an app or a window title instead | Refused, also beside a `pid`: only the driver knows which window it finds. |
| `drag`, as a call or as a step | Always refused, in every app and every mode. The driver does not check that a drag ends in the named window, and macOS lets a drop follow the real pointer, also when the drag was sent in the background. |
| `browser_pointer` with `action: "drag"` | Refused unless `input_route` is exactly `dom_event`. That route makes the drag of page events and starts from a `ref`. On the other route, which is the default, the driver sends mouse events without intercepting the drag, so the browser may start a system drag. The other actions work on both routes. As a step, `browser_pointer` is always refused. |
| Uses the pointer (`click`, `double_click`, `right_click`, `scroll`, `move_cursor`) | Only in the background, which is the default. `delivery_mode` and its old name `dispatch` must be absent or exactly `background`, in the call, in a step and on the batch, and `foreground_fallback` absent or `false`. This holds by element too. In the foreground the driver sends real pointer input to a point of the screen and does not check that it lies in the named window. |
| Sends text or keys with `x` and `y` in the foreground | Refused for the same reason: they click that point first. |
| Sends keys (`press_key`, `hotkey`) | `delivery_mode` must allow the background, by the same rule as for the pointer. In the foreground the driver sends keys to whatever holds the keyboard, which can be an open panel of another app. With `scope: "desktop"` or a `target` of kind `desktop` the driver does that in every mode, so such a call is refused, and so is such a `type_text`. `type_text` without a point works in the foreground too: the driver sends the text to the named app, except for Screen Sharing and the iOS Simulator. |
| Sends keys or text (`press_key`, `hotkey`, `type_text`) while the Mac is locked | Refused. The gate looks itself, because the driver looks only when a background call has a window. `locked_input`, with which the driver types on a locked Mac, is refused anywhere in a call unless it is exactly `false`. |
| `run_steps` (old name `run_actions`) | Every step is checked by the rules above before the first one runs. One step that is refused, or that the gate does not understand, refuses the whole call. A step counts as aimed only at the target it names itself or at the `pid` or `window_id` of the batch, never at that of an earlier step. So put the `pid` on the batch when steps have only an `element_token`, or a `role` or `name`. |
| `run_script`, `replay_trajectory`, and a `page` action that runs code or changes a browser setting | Always refused. |
| `browser_prepare` with a `strategy` | Attaches to a browser that runs, so it must name its `pid` or `window_id`. |
| `clipboard_write`, `launch_app`, `browser_prepare` without a target or `strategy` | Not checked by these rules: they put no input into a window. `clipboard_write` is not among the allowed tools, and `launch_app` is checked by its `bundle_id`. |

Such a refusal has `exit_code` 77 and an `error` that starts with `hands.excluded_app`. A refused read or `launch_app`, and a tool that is not allowed, have an `error` but no exit code. Reads, screenshots and the lists recognise an excluded app by its bundle id only, not by its signing identifier. A report of new windows is cut from an action's text together with whatever follows it, and a fixed note in brackets says so. The audit log gets one entry with the tool, the reason and at most `pid` and `window_id`. A request that repeats a JSON key or writes an id as `1.0`, and the stream methods `packed_mcp_stream` and `mcp_envelope_stream`, are refused without an exit code. `args` of `session_begin` are dropped.

This does not protect the excluded apps fully:

- LINA's web app in a browser is not recognised (lina#654).
- A window can change, or the Mac can lock, between the check and the input, also between two steps.
- An app, or a LINA build, that is signed with another identifier and has another bundle id is not recognised.

The cost: agents cannot drag in any app. In a web page the gate lets only a drag made of page events through (`browser_pointer` with `input_route: "dom_event"`), and only as a single call; no `browser_*` tool can act on a page today, see "Allowed tools" above. Shortcuts for the whole Mac do not work, because keys must go to an app. Agents cannot type while the Mac is locked. A click with modifier keys needs the foreground, so it does not work in any app, and neither do foreground clicks by coordinates. Keys that an app takes only in the foreground, as some browser fields do, do not reach it.

The gate also refuses input to an app that is not signed, or whose signature does not verify, such as some self-built apps: the gate cannot tell who owns their windows.

To attach to a running browser, `browser_prepare` could click for real on that browser's settings page. The driver refuses this before it touches the browser, because the helper starts it with `--permission-mode standard` and without `--grant existing-profile`. Look at this again before the helper ever passes that grant, another permission mode or an authorization host.

### Reading the window in front

The caller asks and the helper answers. The caller decides from the facts of `screen.next` whether a window may be read, before it asks for any content. The helper runs no timer that reads content.

| Action | Arguments | Returns |
| --- | --- | --- |
| `screen.next` | none | Waits up to 25 s for a settle, then facts only: `settle`, `app` (`bundle_id`, `name`), `window` (`id`, `title`, `address`, `private`), `locked`, `secure_input`, `idle_s`, `types_hard` |
| `screen.outline` | `window` (optional), `address` | `window`, `address`, `pages`, `truncated`, and the visible `nodes`: `id`, `role`, `subrole`, `label`, `frame`. No value is read except the static text that names a field. |
| `screen.values` | `ids` | `values`: `id`, `value` (up to 20,000 characters), `truncated`, `protected`. A secure field, and anything below one, gives `value: null` and `protected: true`. |
| `screen.text` | `window` (optional), `address` | `window`, `pages`, and the `text` recognised on the device (Korean and English) in a picture of that window. The picture stays in memory and is not returned. |

- `settle` is `"window"` when another window came to the front, `"input"` when input paused for 2 s, and `null` when 25 s passed without either. A change between two requests settles the second one. Requests that wait at the same time get the same settle, and a settle that could not be reported waits for the next request. Waiting, and taking a picture (`screen.text`, `screenshot`), each have their own capacity of 4 and take none from the other actions.
- `types_hard` is a key press in 8 of the last 10 seconds, seen while requests are made; several presses between two requests count as one second. Input is known only from the system's idle time and key press count. No key is seen, and no Input Monitoring grant is needed.
- `private` is `null` when it cannot be told, as in Safari, or in Chrome when the title does not end as that of a normal window. Do not take `null` for a normal window.
- `app` and `window` are `null` while the screen is locked, and while an [excluded app](#bundled-cua-driver) or an app without a bundle id is in front. `window` alone is `null` when the app has no focused window, or when it has two windows with the same frame and the focused one cannot be told.
- Pass the `id` and `address` from `screen.next` as `window` and `address`, so a window or page that came to the front since is refused. A page with an address is refused when `address` is left out. The content of a browser's window is refused when the address of its page cannot be read. Node ids are valid for the latest outline only.
- `screen.outline` takes `max_depth` (64) and `max_nodes` (2000) from the policy. `truncated` says that nodes may be missing, because of a limit or because the app did not give them.
- `pages` lists every page found in the window: its `address` (`null` when it gives no web address) and `embedded`, which is `true` for a frame inside another page. `screen.next` names one address only, so look at `pages` before you use the content: a second entry that is not `embedded` is a page beside the one you decided on. A truncated outline may lack pages. The ids for `screen.values` come from that outline, and are refused when the address of a page they are in has changed since. A page whose `address` is `null` cannot be told from another such page.
- The checks are made before and after a read, not during it. `screen.values` checks what is above a node once per request, and `screen.text` does not see a page that came and went while the picture was taken.
- The helper does not recognise payment fields, or a password field that lacks the secure role. The caller has to leave them out. Do not grant `screen.values` to a caller before a test shows that it does (lina#23, lina#49).
- Labels are content: they hold the window title and visible text of the page. A label can include the text next to a field, so the caller can recognise a password field that lacks the secure role.

A read that cannot be made fails with one of these codes, never with an empty result:

| `error.code` | Reason |
| --- | --- |
| `permission_missing` | The grant in `detail` (`accessibility` or `screen_recording`) is missing. |
| `reapproval_required` | Screen Recording is granted, but macOS declined the capture until the person approves it again. `status` estimates the date in `screen_recording.next_alert`. |
| `window_changed` | Another window or page is in front, or a page in the window changed during the outline or, for the nodes asked for, after it. Start again from `screen.next`. |
| `protected_content` | The address that names a browser's window cannot be read. For `screen.text` also: the window has a secure field, or one cannot be ruled out. |
| `not_allowed` | An excluded app, or an app without a bundle id, is in front. |
| `target_not_found` | No usable window is in front, the screen is locked, a node id is not from the latest outline, or a page or element went away during the read. Start again from `screen.next`. |
| `timeout` | The answer did not come in time. For `screen.text`, macOS may be waiting for the person to approve Screen Recording again; `status` still answers. |
| `busy` | Four requests of the same kind are still running, including pictures that macOS has not given. |
| `bad_request` | An argument is unknown or not valid. |
| `internal` | macOS or the app failed in another way. |

The limits on restarting `cua-driver` do not affect these actions. `cua.status` names the one in force as `blocked_reason`: `restart_backoff` (waiting 1 to 60 s after a crash) or `restart_required` (signature refused; waits for `cua.restart` or a profile change).

`tools/smoke.sh BUNDLE_ID` runs manual checks (`status`, `permissions`, `screenshot`, `ax.tree`, `cua.status`) against a running helper; CI does not run it.
