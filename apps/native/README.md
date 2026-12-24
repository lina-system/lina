# LINA native apps

> Architecture: [Apps](../../docs/ARCHITECTURE.md#apps)

Cargo workspace for the native desktop and mobile apps.

- `client/state/` (`lina-native-state`): what an app shows, as plain data. No network, files, clock, threads or async.
- `client/` (`lina-native-client`): the client API, live sync and display cache around that state. Start at `Session`.
- `client/fake-core/` (`lina-native-fake-core`): a small core for tests. No app links it.
- `app/` (`lina-native-app`): the screens, drawn with [GPUI](https://crates.io/crates/gpui), and one small entry
  point per platform. The screens read from the `ConversationSource` trait. On macOS and iPhone `LiveSource` implements it
  over a `Session`. `SyntheticSource` holds invented data and is what the web build shows.
- `dirs/`: stands in for the crate of that name, so that `option-ext` (MPL-2.0) stays out. `[patch.crates-io]` in `Cargo.toml`
  says why and when to remove it.

The state crate stays free of I/O. Its whole dependency tree is `serde`, and it builds for the web too:

```sh
cargo tree -p lina-native-state -e normal
cargo check -p lina-native-state --target wasm32-unknown-unknown
```

## Run

Run these in `apps/native/`. Set `DEVELOPER_DIR` to Xcode for the two Apple targets.

| Target | Command |
| --- | --- |
| macOS (#35) | `app/macos/bundle.sh` builds, bundles and signs the app. The signature is ad-hoc unless `LINA_SIGN_IDENTITY` names an identity in the keychain. |
| iPhone simulator | `app/ios/build-sim.sh`, then `app/ios/run-sim.sh <device>` |
| Web | `app/web/build.sh` writes a static page to `web/dist/`. It needs `wasm-bindgen-cli` and a font file with Hangul. |

The two Apple apps take these arguments. Without `--server` or `--synthetic` they show no data and say why.

- `--server <address>` follows that core. The token of a paired device comes from the environment variable `LINA_TOKEN`
  (`SIMCTL_CHILD_LINA_TOKEN` for `run-sim.sh`).
- `--synthetic` shows invented data.
- `--conversation <id>` opens a conversation at start.

## GPUI

`gpui` and `gpui_platform` are the crates Zed publishes, pinned with `=` in `Cargo.toml`. The `runtime_shaders` feature
compiles the shaders when the app starts, so a build does not need Xcode's separate Metal toolchain.
