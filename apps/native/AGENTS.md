# LINA native apps

A Cargo workspace of its own, apart from the root one, with its own lock file and toolchain. The [README](README.md) describes the crates, the build scripts and the start arguments.

## WHERE TO LOOK

| Task | Path |
| --- | --- |
| Change what the app knows, or when it reads again | `client/state/src/state.rs` |
| Add a field from the core | `client/state/src/item.rs` or `client/state/src/talk.rs` |
| Add an API call | `client/src/api.rs` |
| Change reconnecting or the read loop | `client/src/session.rs` |
| Change what is kept on the device | `client/src/cache.rs` and `client/src/session/cache_writes.rs` |
| Change what screens may ask for | `ConversationSource` in `app/src/source.rs` |
| Connect a screen to the live state | `app/src/live.rs` |
| Change the message field or Korean input | `app/src/draft.rs` for the rules, `app/src/field.rs` for drawing |
| Change the state of a sent message | `app/src/outbox.rs` |
| Change how an app picks its data at start | `app/src/startup.rs` |
| Give tests a new core behaviour | `client/fake-core/src/lib.rs` |

## CONVENTIONS

- **Work flows one way.** The state asks for reads, `Session` runs them and hands the answers back, and the UI takes batched changes. The top of `client/state/src/lib.rs` lists the calls.
- **Screens know only `ConversationSource`.** They never see a request, a socket or the cache.
- **The web build has no client library.** `app/src/live.rs` and `app/src/startup.rs` are left out on wasm, and so are their dependencies. Keep a new use of `lina-native-client` behind the same `cfg`.
- **An unknown value does not blank a list.** Values from a newer core read as `Other`. The state tests cover this.
- **Text is Korean and written in the Rust code.** The word tables of `apps/client/` are not used here.
- **Colours and type come from `docs/design/tokens.json`,** built in by `app/src/theme.rs`. The app draws the light palette only. Removing or renaming a value it reads breaks the app at start, not at compile time.
- **Tests run against the fake core.** It follows the real one where a client can tell. When the core's events, tickets or history change, change it too.
- **Tests wait for a signal.** The long limits in them only stop a hang. Use `until` and `settled` from the fake core instead of a sleep.

## ANTI-PATTERNS

- **No I/O, clock, thread or async in `client/state/`.** It must build for every target. The README has the two commands that show it.
- **Never fall back to invented data.** A start without a core shows `NoSource` and its reason. A test in `app/src/startup.rs` holds this.
- **Never take the token as an argument.** Other users of the machine can read the command line, so it comes from `LINA_TOKEN`. `Token` also hides itself in debug output.
- **Never build a second message to retry one.** Post the same `OutgoingMessage` again: it keeps its id, so the core takes it once. `client/tests/session.rs` checks this.
- **Never treat the cache as a record.** It holds no unsent message, and a file this build cannot use is deleted. Raise `FORMAT` in `client/src/cache.rs` when the way a snapshot is written changes.
- **Do not loosen the `=` pins of the GPUI crates.** A 0.x minor release may change their API.
- **Do not remove `dirs/` or its patch by itself.** It keeps an MPL-2.0 crate out of the builds. Cargo is silent when the patch stops applying; `dirs/tests/dirs.rs` fails instead.

## COMMANDS

Run in `apps/native/`. These are the steps of the `App native` workflow, which runs on macOS and is not a required check:

```sh
cargo build --locked
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

The workflow does not build the iPhone or web target, and a change to `docs/design/tokens.json` alone does not start it. Check those yourself.
