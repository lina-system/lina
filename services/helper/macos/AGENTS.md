# LINA Helper for macOS

A signed menu bar app that holds the macOS privacy grants and serves a small set of screen and message-store actions over a local socket. The [README](README.md) lists every action, policy and refusal. Read it before you change one.

## Where to look

| Task | Path |
| --- | --- |
| Start-up and wiring | `app/Sources/HelperApp/main.swift` |
| The list of actions and the grants they need | `app/Sources/HelperCore/SystemActions.swift` |
| Time limits and capacity of an action | `app/Sources/HelperCore/Actions.swift` |
| Which policy allows what | `app/Sources/HelperCore/Policy.swift`, `app/Resources/PolicyProfiles.json` |
| Who may connect | `app/Sources/HelperCore/PeerAuthorization.swift`, `app/Sources/HelperCore/Server.swift` |
| Reading the window in front | `app/Sources/HelperCore/ScreenActions.swift`, `app/Sources/HelperCore/ScreenSystem.swift` |
| Tools let through to `cua-driver` | `app/Sources/HelperCore/CuaGate.swift` |
| Which window an input may reach | `app/Sources/HelperCore/CuaTargetGuard.swift` |
| Starting and checking the driver | `app/Sources/HelperCore/CuaDriverSupervisor.swift`, `app/Sources/HelperCore/CuaProcess.swift` |
| Messages | `app/Sources/HelperCore/MessagesReader.swift` |
| Messages for the core's plugin runner, with edits | `app/Sources/HelperCore/ChannelPlugin.swift`, `app/Sources/HelperCore/MessagesPull.swift` |
| When Messages is read | `app/Sources/HelperCore/ChannelReaderScheduler.swift` |
| Activity capture | [capture.md](docs/capture.md), `app/Sources/HelperCore/Capture*.swift` |
| Signing, installing, rollback | [install.md](docs/install.md), `tools/sign.py`, `tools/install.py` |

## Conventions

- Code goes in `HelperCore`, which the tests import. `HelperApp` and `HelperCLI` only start it.
- A new action needs a handler in `SystemActions.registry` and, when it uses a macOS grant, a row in `SystemActions.permissions`. The machine report reads the same table.
- System calls come in as closures or protocols, so tests replace the screen, the clock and the driver.
- An action checks its deadline before a side effect. A handler that timed out keeps its place until it ends (`app/Sources/HelperCore/Actions.swift`).
- `unlock/` is a separate C and Objective-C experiment with its own `Makefile`. The app does not use it. Its `hermes` names are old ([README](unlock/README.md)).
- Activity capture is not connected: `app/Sources/HelperApp/main.swift` passes no decision and no sink, so the helper reads nothing for it.

## Anti-patterns

- **Reading policy, pins or the excluded apps from the app bundle at run time.** In user mode the user can write to the bundle, so these are compiled in.
- **Changing one copy of a pair.** `app/Sources/HelperCore/Policy.swift` matches `app/Resources/PolicyProfiles.json` (`PolicyProfileTests`), and `app/Sources/HelperCore/CuaDriverPin.swift` matches `app/cua-driver.pin` (`CuaDriverTests`).
- **A second list of excluded apps.** `app/Sources/HelperCore/excluded-apps.txt` is the only one. An app without a bundle id is refused too.
- **Letting a new driver tool through because an upgrade added it.** `CuaAllowList` in the gate names what is allowed. On an upgrade, compare its lists, the gate's `windowNotes` texts and how the target guard reads a call with the new release.
- **Falling back to a wider policy when the file is unsafe.** Only a missing file gives `observe`. A bad one leaves `status` and `permissions` (`PolicyProfileTests`).
- **Opening the Messages database directly.** The reader uses the private copy from `app/Sources/HelperCore/StoreSnapshotCopy.swift`.
- **Changing the plugin's lines without the core's parser.** `app/Sources/HelperCore/ChannelPlugin.swift` follows `crates/lina-channels/README.md`.
- **Reading a secure field, even to drop it later.** Check the role before the value (`app/Sources/HelperCore/AccessibilityTree.swift`).
- **Signing `cua-driver` again.** It keeps its upstream signature, which the helper checks before each start.

## Commands

From `services/helper/macos/`:

```sh
make test
make app
make -C unlock native-check
```

- On Linux, `make test` skips the Swift tests and still passes. Only a Mac proves a Swift change.
- The CI job `LINA Helper (macOS)` runs the Python tests in `tools/tests/`, `swift-test`, `native-check` and `app` for [helper inputs and full checks](../../../docs/development/ci.md#when-ci-needs-macos). Use `make test` locally.
- `make app` signs ad hoc. Such a build refuses every client unless `LINA_HELPER_DEV=1` is set.
