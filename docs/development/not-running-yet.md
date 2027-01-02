# What does not run yet

LINA is moving its conversations, goals, app API and device services to a new core built on
[Psyche](https://github.com/thisisjun786/psyche). [`lina-core up`](../../apps/lina-core/README.md) already holds a conversation
on it, with messenger search, approved mail, research on the web, public pages in a browser and Telegram ([on one Mac](../operations/one-mac.md)). The web and native apps still expect the server of the root workspace,
which does not build. A green app check says nothing about a conversation with a real server.

The [replacement workspace](../../crates/Cargo.toml) builds separately from the root workspace.
From `crates/`, run `cargo check --locked` and `cargo test --locked`. These cover the eleven libraries
and the two entry points under `apps/lina-*`. [`lina-telegram`](../../apps/lina-telegram/README.md) works with
`lina-core up`. A [worker](../../apps/lina-core/README.md#workers) on this or another computer takes work from both `up` and the demo below, but
`up` opens no goal that needs one yet. The new core also
has no tools for files or commands and no recall by meaning yet ([#3110](https://github.com/lina-system/lina/issues/3110)).
The table below describes the original sources and tests.

`lina-core --local-demo` is not a server for anyone. It runs the
app API over a scripted runtime: no model answers, an exit loses everything and an approved
message goes nowhere. Talk to it from a second terminal:

```sh
cargo run --manifest-path crates/Cargo.toml -p lina-core -- --local-demo
cargo run --manifest-path crates/Cargo.toml -p lina-core -- chat --server http://127.0.0.1:7420
```

`wait` keeps the demo replying until you stop it, and `send <text>` opens a goal that needs your
approval. `work <text>` gives the text to a worker as a job for the tool `demo`. `report` repeats the latest
report of such work, `research <text>` opens a goal as if a page had been read, and `find <words>` answers from the messenger messages below. At each start the demo writes
an invitation for one worker beside its own token file, with the ending `.worker`. Join once, then start the worker:

```sh
cargo run --manifest-path crates/Cargo.toml -p lina-core -- \
  worker join https://127.0.0.1:7421 --invitation-file ~/.lina/local-demo.token.worker
cargo run --manifest-path crates/Cargo.toml -p lina-core -- worker run /absolute/path/to/program
```

`lina-core --local-demo --config FILE` runs the demo together with the Telegram bridge and messenger collectors
([settings](../../apps/lina-core/README.md#the-local-demo)). To start the bridge by hand instead:
`lina-telegram` connects with `--core http://127.0.0.1:7420/api/lina` and the demo's own token file.
Then replies to Telegram messages, approval requests and finished work go to Telegram. They are in the
conversation as well, which `/history` shows in the terminal.
The demo also takes messenger messages, in one of the [formats of a collector](../../crates/lina-channels/README.md),
and keeps them until it stops. `/rooms`, `/search`, `/context` and `/exclude` in the terminal and in Telegram use them:

```sh
curl --data-binary @crates/lina-channels/tests/fixtures/imessage.jsonl \
  --header "X-Lina-Token: $(cat ~/.lina/local-demo.token)" \
  'http://127.0.0.1:7420/api/lina/channels/batches?source=imessage/owner&format=imessage'
```

[A test](../../apps/lina-core/tests/apps.rs) runs the programs together.

[`lina-mail`](../../crates/lina-mail/README.md) sends an approved mail and checks it in the folder of sent mail.
The demo sends real mail only with a config that [allows a trial](../../apps/lina-core/README.md#the-local-demo).

The [bridge](../../crates/lina-psyche-bridge/src/lib.rs) connects Psyche by implementing the traits in
[lina-api](../../crates/lina-api/src/backend.rs): the stores on PostgreSQL 18, the alerts to Telegram in Psyche's delivery ledger, the attempts at approved mails in its recovery ledger, and the
agent on Psyche's runtime.
[Five scenes](../../apps/lina-core/tests/real/scenes.rs) test `up` with the real programs on one computer. They play the model,
Telegram and the mail provider, so no paid model, real bot, mail account or macOS permission has been tested with it.
[A test](../../tests/ci/test_core_api_contract.py) compares the demo's answers with `contracts/openapi/`.

This list follows the dependencies in `5075d9bb5`, before the split. When a check runs again,
restore it in CI and remove its entry here in the same pull request.

## What this means for a change

- Keep the tests of the core and node, and write new ones for a [design card](../../.design-map/POLICY.md) that asks for them. Record them as [`NOT RUN`](delivery.md#verification) with the reason.
- A card whose criteria need one of these tests cannot become `verified` before that test has passed.
- A `cargo` command for the root workspace in a guide or README describes the check to restore. It does not run today.
- The Python and shell checks in `scripts/ci/`, the app checks, `apps/native/`, the macOS helper and the standalone browser tests run without the core.

## Jobs that need the new core

Restore the nightly `release.yml` schedule with LINA 0.0.1. CI continues nightly. Release still checks selected pull requests, manual runs and tags, and blocks publication until the server checks below return.

| What | Why | When it comes back |
| --- | --- | --- |
| Root Cargo workspace on Linux and macOS, including Clippy and tests | Both members still use modules moved to Psyche. CI checks the remaining files' formatting individually. | When the new core defines its dependencies and supplies those modules. `apps/native/` has its own workspace. |
| `lina-core` | The source expects cognition, storage and masking crates that moved. `core/build.rs` reads workflows, scenarios and migrations from Psyche. `core/src/lib.rs` still declares `memory`, `store` and `world`. | When the new core connects LINA's code to Psyche and supplies the build inputs. |
| `lina-node` | It depends on `lina-core`, which re-exports the HTTP client and large-file support from `lina-storage`. It also uses Psyche's masking crate. | When it builds against the new core and can use Psyche's masking rules. |
| Core tests, including goals and conversations | The mock gateway, runtime and MCP fixture moved. The remaining MCP tests still expect the `mcp-fixture` executable. | When the test server can start with these dependencies from Psyche. |
| Core talk in a browser, including the smoke test | `apps/web/tests/core-talk.spec.ts` uses a real server. `scripts/mock-core.sh` needs the core, runtime, mock gateway and PostgreSQL setup from `storage/`. | When the script can serve a conversation from a fresh database. |
| The core build in `.lina/warm.json` | A prebuild stops at the first command that fails, so the recipe only installs the app's packages for now. | When `lina-core` builds again. Put `cargo build --locked -p lina-core --tests` back in the recipe. |
| Weekly Cargo updates for the root workspace | Nothing can compile or test a new dependency version, so `.github/dependabot.yml` opens no version updates. Security updates still open. | When the root workspace builds and its tests run in CI. Remove `open-pull-requests-limit: 0`. |
| Server release, install and upgrade checks | The release packages the core, node, Telegram bridge and runtime together. Its crate notices read only the root `Cargo.lock`, and the bridge is in `crates/Cargo.lock`. | When all four binaries are available for each release target and the package can initialize and upgrade a store. |

Runtime builds and tests, migration checks and library script tests belong with `agent-runtime/`,
`storage/` and `toolbox/` in Psyche.

The browser host's `npm run test:gate` also needs `LINA_NODE` pointing to a `lina-node` built
with `test-tools`. The separate browser task suite in `tests/browser/` does not exercise that gate.
