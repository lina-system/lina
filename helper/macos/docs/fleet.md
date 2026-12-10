# LINA Helper on every Mac

Status: design, 2026-10-26. Follows the v0 acceptance on agent-mac (`docs/acceptance.md`).

Decisions (the owner, 2026-10-26):

- LINA Helper goes on every Mac, and the agents use it.
- Every Mac uses the same setting: input allowed (`operate`) and a per-Mac audit log.
- Screen control is **one path: cua-driver**. LINA Worker (`lina-runner`) and MCP clients talk to `cua-driver`. LINA Helper is the macOS-permission shell that cua runs inside, plus helper-only actions. There is no second click path.

## 1. Layers

1. **Permissions (TCC).** On each Mac only `/Applications/LINA Helper.app` holds Accessibility and Screen & System Audio Recording (later Full Disk Access and Automation). Fixed bundle ID `app.lina-os.helper`, Developer ID team `<TEAMID>`: rebuilds and upgrades keep the grants.
2. **cua daemon.** The helper runs the bundled cua-driver 0.38.0 as an embedded child (one per Mac user) while the profile is `operate`. The child inherits the helper's grants (TCC responsibility chain); it holds none of its own. Every screen read, click and keystroke from an agent is done by this daemon.
3. **Audit gate.** Agents never reach the daemon directly. The public socket `~/Library/Application Support/LINA Helper/run/cua.sock` is the helper's gate: one audit line per request, then the request is forwarded to the private `run/cua-daemon.sock`. The gate also enforces the input lease (§4).
4. **LINA Worker.** On macOS work machines, `lina-runner` checks grants through the bundled `cua-driver` executable and schedules GUI work reported by the LINA server and LINA web app.

## 2. Machines

| Mac | Account | Role | Login after boot | sudo over SSH | Profile | Screen for capture |
|---|---|---|---|---|---|---|
| agent-mac | `agent` | the agents' own Mac | (not recorded) | (not recorded) | `operate` | virtual display (no monitor) |
| agent-hub | `owner` | agent hub: LINA server, signing | (not recorded) | (not recorded) | `operate` | external monitor |
| laptop-1 | `owner` | the owner's laptop | (not recorded) | (not recorded) | `operate` | built-in |
| laptop-2 | `owner` | the owner's laptop | (not recorded) | (not recorded) | `operate` | built-in |

Capture needs a shareable display. agent-hub and the laptops have one while they are awake; agent-mac's virtual display has stayed up across a reboot. When a laptop's lid is closed or it sleeps, capture fails. No HDMI dummy is needed for the current Macs. If capture ever reports "no shareable display" on agent-hub (its display sleeps after 10 minutes), re-check before buying one.

Secrets live outside this repository. The per-Mac audit log (§6) records it; irreversible actions are governed by each bot's SOUL rules.

## 3. Install layout

(not recorded) The installer has a user mode with no root at all. `/Applications` is `root:admin 0775`, so the bundle path is the same everywhere.

| Item | Root mode (agent-mac) | User mode (every other Mac) |
|---|---|---|
| App | `/Applications/LINA Helper.app`, `root:wheel` | `/Applications/LINA Helper.app`, owned by the user |
| LaunchAgent | `/Library/LaunchAgents/app.lina-os.helper.plist`, `gui/<uid>` of the configured user | `~/Library/LaunchAgents/app.lina-os.helper.plist`, `gui/<uid>` of the SSH user |
| CLI | `Contents/Helpers/lina-helperctl` (+ `/usr/local/bin` link) | `Contents/Helpers/lina-helperctl` |
| Policy | `/Library/Application Support/LINA Helper/policy.json`, root `0644` | same file, written once by the owner (§5) |
| State, sockets, outbox | `~/Library/Application Support/LINA Helper/` (`0700`) | same |
| Audit log | `~/Library/Logs/LINA Helper/audit-YYYYMMDD.jsonl` (`0600`, 30 days) | same |

Deployment from agent-hub: build → `tools/sign.py` → `ditto -c -k --keepParent` → `scp` with the whole `tools/` → `python3 tools/install.py install|upgrade [--mode user]` over SSH. Signing stays on agent-hub.

A user-owned bundle can be replaced by any process running as that user. That does not widen anything: TCC checks the designated requirement (bundle ID + team), so a modified bundle loses the grants; the bundled cua-driver is checked by code identity before it runs.

## 4. cua daemon, gate and lease

- **Bundle**: upstream cua-driver 0.38.0 `darwin-arm64`; tarball SHA-256 and arm64 cdhash pinned in `app/cua-driver.pin`; upstream signature kept (team `YCK386LBJ7`).
- **Spawn**: `cua-driver serve --embedded --socket <state>/run/cua-daemon.sock --no-permissions-gate --permission-mode standard --host-bundle-id app.lina-os.helper` via `posix_spawn` with `POSIX_SPAWN_START_SUSPENDED`; the suspended child's code is checked against the pinned requirement and cdhash before it is resumed. `CUA_DRIVER_EMBEDDED=1`, telemetry off.
- **Tool list**: under `operate` every cua tool is allowed (the owner's decision: free use). The boundary is the profile (`observe` runs no daemon at all) plus the audit log.
- **Supervision**: runs only while the profile is `operate`; restarted on exit (backoff 1 s → 60 s) and when a grant changes; stopped when the profile changes or the helper exits.
- **Gate** (`run/cua.sock`): peers must be the same user and be the bundled cua-driver (the MCP proxy) or team-signed code. One audit line per request (`cua.call:<tool>`; arguments redacted, strings as length + SHA-256 so typed text never appears; peer pid, executable, parent process), written before forwarding; an audit failure blocks the request. Compatibility for 0.21-era `cua-driver` MCP clients: `get_window_state` without `tree_format` gets `"both"`, and `element_index` is dropped when `element_token` is present.
- **Input lease**, so two workers never drive one Mac at once:
  - `cua.lease {holder, ttl_s ≤ 300}` grants or extends; another unexpired holder returns `busy` `"<holder> is using this Mac (Ns left)"`. `cua.release {holder}` releases it. Kept in helper memory; a helper restart clears it.
  - Input tools (click, type, keys, drag, scroll, set_value, menus, launch/bring to front, scripts, browser actions, etc.) are refused while someone else holds the lease; reads (window state, screenshots, lists) never need it.
  - The gate enforces it: an input request whose `args.session` (the caller's per-run label) is not the holder is refused without forwarding and audited. A call that carries no `session` (such as `bring_to_front` from some MCP clients) inherits the label last seen from the same MCP proxy process.
  - A worker takes the lease with its session label before its first input, renews it while acting, and releases it when finished.

## 5. Policy and person steps

`policy.json` (root-owned, written only through sudo): `{"profile":"operate"}` or `{"profile":"observe"}`; the v0 explicit `{"actions":{...}}` form still loads. No file → built-in `observe` (status, permissions, screenshot, ax.tree; no daemon). Unsafe or invalid file → status + permissions only. A team-signed helper ignores `LINA_HELPER_DEV`/`LINA_HELPER_POLICY`.

On each Mac, once (the owner): `sudo sh ~/lina-helper-operate.sh` (writes `{"profile": "operate"}` with system binaries only, opens the Accessibility pane), then switch on LINA Helper under Accessibility and Screen & System Audio Recording.

Helper actions under `operate`: `status`, `permissions`, `screenshot`, `ax.tree`, `cua.status`, `cua.restart`, `cua.lease`, `cua.release`. The helper's own click/keys/press/app-open actions are removed: input is cua only. Helper-only actions planned: `file.read` and `events.send` (#7), `unlock.*` (#6).

## 6. Audit

Each Mac keeps its own log (§3). Helper actions carry the caller and the SSH origin; cua calls carry `cua.call:<tool>` and the calling process; refusals (policy, peer, lease) are logged too; daemon restarts are `cua.lifecycle`. Every input action leaves exactly one line. Collecting the logs in one place is a later step.

## 7. LINA side

- **LINA Worker (`lina-runner`)**: on macOS, `crates/lina-core/src/bin/lina-runner/permissions.rs` probes `/Applications/LINA Helper.app/Contents/Helpers/cua-driver permissions status --json` with `CUA_DRIVER_HOST_BUNDLE_ID=app.lina-os.helper` and reports `screen_recording` and `accessibility` permissions in machine `facts` to the LINA server.
- **LINA server and LINA web app**: schedule work onto macOS workers whose reported facts satisfy a task's permission needs.
- **Direct CLI**: `lina-helperctl` talks to `run/helper.sock` for status, permissions, screenshots, accessibility trees, and lease management (`cua.lease`, `cua.release`, `cua.status`, `cua.restart`).

Tested 2026-10-26 on agent-mac from agent-hub against the embedded driver through the gate: `list_apps`, Finder capture (76 elements with element tokens and an image), background click, TextEdit New Document pressed by element, and 15 characters typed and read back; the gate logged one line per call; `cua-driver` reported `attribution: host`; no new `com.trycua.driver` TCC row was added.

## 8. Retiring the standalone cua-driver 0.21

Once all target Macs run LINA Helper with embedded `cua-driver` 0.38.0, remove any standalone 0.21.0 `cua-driver` app and its `com.trycua.driver` TCC rows (Accessibility, Screen Recording) on `agent-hub` and `agent-mac`.

## 9. Known gaps

- Clients written for `cua-driver` 0.21 may expect full-desktop capture coordinates while `click` takes window-local points; the gate bridges `tree_format` and `element_index` (§4), not coordinate spaces.
- The lease lives in helper memory; a helper restart drops it.
