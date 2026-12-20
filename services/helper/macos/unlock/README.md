# macOS unlock (experimental)

An experimental, unintegrated macOS screen-unlock package (`AuthorizationPlugin`, root helper, per-user GUI agent, and installer) kept under `services/helper/macos/unlock/`.

- **Status:** Not integrated into `lina-helper` or `lina-core`, and not verified against a live locked `loginwindow`. Only the portable unit tests and macOS native build/IPC checks run in CI.
- **Naming note:** Code and plists in this folder still carry `local.hermes.unlock.*` identifiers from before repository cleanup.

## Build and checks

Requires Python 3.9+ and a C compiler (plus macOS Command Line Tools for native builds):

```sh
make test          # portable grant, flow, and installer tests (runs on Linux and macOS)
make native-check  # macOS build, bundle callbacks, and IPC peer/signature checks
make native-test   # also reads current console and Accessibility state on macOS
```
