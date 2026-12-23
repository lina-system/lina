# LINA native apps

> Architecture: [Apps](../../docs/ARCHITECTURE.md#apps)

Cargo workspace for the native desktop and mobile apps.

- `client/state/` (`lina-native-state`): what an app shows, as plain data. No network, files, clock, threads or async.
- `client/` (`lina-native-client`): the client API, live sync and display cache around that state. Start at `Session`.
- `app/` (`lina-native-app`): the screens, drawn with [GPUI](https://crates.io/crates/gpui), and one small entry
  point per platform. The screens read from the `ConversationSource` trait. Until the client crate implements it, every
  entry point starts with `SyntheticSource`, which holds invented data.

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

The two Apple apps open a conversation at start with `--conversation <id>`.

## GPUI

`gpui` and `gpui_platform` are the crates Zed publishes, pinned with `=` in `Cargo.toml`. The `runtime_shaders` feature
compiles the shaders when the app starts, so a build does not need Xcode's separate Metal toolchain.
