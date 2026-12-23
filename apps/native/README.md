# LINA native apps

> Architecture: [Apps](../../docs/ARCHITECTURE.md#apps)

Cargo workspace for the native desktop and mobile apps.

- `client/state/` (`lina-native-state`): what an app shows, as plain data. No network, files, clock, threads or async.
- `client/` (`lina-native-client`): the client API, live sync and display cache around that state. Start at `Session`.
- `app/` (`lina-native-app`): native app binaries (`lina-proto`, `lina-proto-ios`).
- **M8 (#35)**: macOS desktop app.
- **M9**: mobile app.

The state crate stays free of I/O. Its whole dependency tree is `serde`, and it builds for the web too:

```sh
cargo tree -p lina-native-state -e normal
cargo check -p lina-native-state --target wasm32-unknown-unknown
```
