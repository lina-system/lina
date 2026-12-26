# Masking of secrets

The crate `psyche-masking` hides passwords, keys, and card, account and national ID numbers in a text before it is shown, stored or sent to a model. It names no product and uses no other part of this repository.

**Unstable.** Any name here may change.

## Who uses it

- The core, under the name `permissions::redact`, and the node, directly.
- The macOS helper cannot run Rust in its capture path. It keeps a copy of the rules in Swift (`services/helper/macos/app/Sources/HelperCore/CaptureMask.swift`).

## One set of inputs for both copies

`inputs.json` holds texts with invented secrets. `tests/inputs.rs` runs them through `captured`, and `MaskInputTests.swift` runs them through the Swift copy, so a rule changed on one side alone fails a test.

- A plain string stays.
- `secret` is hidden. It is written in parts, because the push check refuses a finished key.
- `either` may be hidden or stay.

## Verification

- `cargo test --locked -p psyche-masking`
- The Swift side runs only on a Mac: `make test` in `services/helper/macos`.
