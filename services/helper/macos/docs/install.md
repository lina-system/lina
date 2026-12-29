# Installing LINA Helper

Build and sign on a macOS build host with your Developer ID certificate, then install on the target Mac in root mode (`sudo`) or user mode (`--mode user`). `tools/sign.py` and `tools/install.py` require only the Python 3 standard library (`/usr/bin/python3`).

## 1. Build and sign

```sh
make app
python3 tools/sign.py --identity 'Developer ID Application: <Your Name> (<TEAMID>)' \
    --team <TEAMID> --app 'build/LINA Helper.app'
```

- `make app` bundles pinned upstream `cua-driver` (version and SHA-256/CDHash pinned in `app/cua-driver.pin` and `CuaDriverPin.swift`; pass `CUA_DRIVER_TARBALL=/path/to/tarball` for offline builds). `Contents/Helpers/cua-driver` keeps its upstream signature (`YCK386LBJ7`) and is never re-signed.
- `sign.py` signs `Contents/Helpers/lina-helperctl` (`app.lina-os.helper.ctl`) and then `LINA Helper.app` (`app.lina-os.helper`) with `--options runtime --timestamp`, and verifies both with `codesign --verify --strict --deep`.

## 2. Copy to the target Mac

Package the signed bundle with `ditto` (not `scp -r`) so symlinks and signatures stay intact, and include `tools/` plus `app/Resources/PolicyProfiles.json`:

```sh
ditto -c -k --keepParent 'build/LINA Helper.app' build/LINA-Helper.zip
ssh <user>@<mac-host> mkdir -p lina-helper-install/app/Resources
scp build/LINA-Helper.zip <user>@<mac-host>:lina-helper-install/
scp -r tools <user>@<mac-host>:lina-helper-install/
scp app/Resources/PolicyProfiles.json <user>@<mac-host>:lina-helper-install/app/Resources/
```

## 3. Install

### Root mode (default)

```sh
cd ~/lina-helper-install
ditto -x -k LINA-Helper.zip .
sudo /usr/bin/python3 tools/install.py install --user <user> --team <TEAMID> --app 'LINA Helper.app'
sudo /usr/bin/python3 tools/install.py status --user <user>
```

Root install verifies the bundle signature and `--team`, swaps it into `/Applications/LINA Helper.app`, writes `/Library/Application Support/LINA Helper/policy.json` (if absent), installs `/Library/LaunchAgents/app.lina-os.helper.plist` and `/usr/local/bin/lina-helperctl`, bootstraps `gui/<uid>`, and records managed paths in `/var/db/lina-helper/state.json` (`0600`).

### User mode (`--mode user`, no sudo)

The target admin account must already be logged into a macOS GUI session (`gui/<uid>`) and have write access to `/Applications`. Pass `--mode user` on every command:

```sh
cd ~/lina-helper-install
ditto -x -k LINA-Helper.zip .
python3 tools/install.py install --mode user --team <TEAMID> --app 'LINA Helper.app'
python3 tools/install.py status --mode user
'/Applications/LINA Helper.app/Contents/Helpers/lina-helperctl' policy
```

User mode writes `~/Library/LaunchAgents/app.lina-os.helper.plist` and its receipt at `~/Library/Application Support/LINA Helper/install/state.json` (`0600`), without creating `/usr/local/bin/lina-helperctl` or a root policy file. To enable `operate` in user mode, a root-owned `/Library/Application Support/LINA Helper/policy.json` containing `{"profile":"operate"}` must be written separately as root; never execute a user-owned bundle as root.

## 4. Grant macOS privacy permissions (once)

In macOS System Settings -> Privacy & Security on the target Mac, enable `/Applications/LINA Helper.app` under:
- **Accessibility**
- **Screen & System Audio Recording**
- **Full Disk Access** (optional; required only when `channels.read` or `channels.pull` is enabled to read macOS Messages)
- **Input Monitoring** (optional; required only for the `capture.typed_text` and `capture.clicks` streams)

Grants persist across upgrades and reboots while the bundle ID (`app.lina-os.helper`) and team ID remain unchanged. Re-run `install.py status` to confirm grants report `true`. `lina-helperctl permissions --arg open=full_disk_access` opens the Full Disk Access pane directly.

## 5. Policy profiles

Policy defaults live in `app/Resources/PolicyProfiles.json`:
- **`observe` (default when `policy.json` is absent):** `status`, `permissions`, `cua.status`, `screenshot` (`timeout_s: 15`), `ax.tree` (`max_depth: 8`, `max_nodes: 2000`). Does not launch `cua-driver`.
- **`operate` (`{"profile":"operate"}`):** adds `cua.restart`, `cua.lease`, and `cua.release` and starts the bundled `cua-driver` child.
- **`channels.read` (`{"actions":{"channels.read":{}}}`):** The helper reads macOS Messages every 10 minutes. Screen and CUA actions require separate grants.
- **`channels.pull` (`{"actions":{"channels.pull":{}}}`):** The core reads macOS Messages through [the Messages plugin](../README.md#messages-plugin). Programs of the same user can read them the same way.
- **`screen.*` (`{"actions":{"screen.next":{},"screen.outline":{},"screen.values":{},"screen.text":{}}}`):** standalone permission for [reading the window in front](../README.md#reading-the-window-in-front); in no built-in profile. Needs Accessibility, and Screen Recording for `screen.text`.
- **`capture.*`:** one permission per activity stream; see [capture.md](capture.md). `observe` and `operate` include none of them.
- **`restricted`:** fallback (`status` and `permissions` only) whenever `policy.json` is not a regular root-owned file without group/world write bits, exceeds 1 MiB, or has invalid JSON.

Policies are re-read on every request. Team-signed helpers ignore `LINA_HELPER_DEV` and `LINA_HELPER_POLICY`.

## 6. Upgrade, rollback, and remove

Root mode (add `--mode user` and omit `sudo` / `--user` for user mode):

```sh
sudo /usr/bin/python3 tools/install.py upgrade --user <user> --app 'LINA Helper.app'
sudo /usr/bin/python3 tools/install.py rollback --user <user>
sudo /usr/bin/python3 tools/install.py remove --user <user>
```

`upgrade` checks that the candidate's designated requirement matches the installed bundle, keeps the previous bundle for `rollback`, and compares `permissions` before and after (pass `--skip-grant-check` to opt out). `remove` deletes only paths recorded in `state.json` and leaves TCC entries and pre-existing `policy.json` untouched.

## Tests

```sh
python3 -m unittest discover -s tools/tests -v
```
