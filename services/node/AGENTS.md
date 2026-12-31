# lina-node

The worker node: it polls the core, runs each task in a folder, slot or account of its own, and reports the result. Read [nodes.md](../../docs/core/nodes.md) for behaviour and [machines.md](../../docs/core/machines.md) for capacity, labels and cleanup.

Psyche's workers [replace this program](../../docs/decisions/0038-multi-server-psyche-and-shared-backend.md). Until they are connected, repair it but add no new shared backend features.

## Structure

Each folder in `src/` holds the parts of the file with the same name.

| Folder | Holds |
| --- | --- |
| `src/activity/` | masking of the activity a run sends |
| `src/capacity/` | tests only |
| `src/check/` | private network of command checks: Linux namespaces, macOS loopback ports |
| `src/disk/` | disk space reserved across processes |
| `src/outbound/` | run certificates, sends that need approval, page traffic, the node's own networks |
| `src/outbox/` | launch records that outlive a node restart |
| `src/pressure/` | load readings for Linux and macOS |
| `src/preview/` | module scripts packed into a preview page |
| `src/warm/` | prebuilt repository output and its file times |

## Where to look

| Task | Path |
| --- | --- |
| Commands, flags, saved settings, the poll loop | `src/main.rs` |
| One run from start to end report | `src/drive.rs` |
| The engine session of a run | `src/engine.rs` (a child module of `drive`, not of `main`) |
| Saving and resuming a claim | `src/resume.rs` (also a child of `drive`) |
| Safe file access, checkout, push | `src/folder.rs` |
| Starting git | `src/seal.rs` |
| Linux container slots, macOS account slots | `src/slot.rs`, `src/mac_slot.rs` |
| Labels, ledger, cleanup | `src/owner.rs`, `src/reclaim.rs` |
| What a run may send out | `src/outbound.rs` |
| Vault values, masking, leak scan | `src/secrets.rs` |
| Signed-in browser profiles | `src/browser.rs`, host in `services/browser/` |
| Tool versions and proofs, macOS grants | `src/upkeep.rs` |

## Conventions

- `scripts/ci/check_domain_boundaries.py` lists the parts of `lina_core` a node may use (`NODE_API`). `goals::contract`, `nodes`, `wire`, `http_client` and `large_files` are the main ones. The node lines in `.github/domain-boundary-allowlist.txt` are old debt: do not add one to pass.
- The `test-tools` feature adds the crash points in `src/owner.rs` and the test commands `outbound-gate` and `browser-profiles`. With it, `LINA_NODE_BUILD` makes the node report another version, for the version window tests. Release builds have none of them.
- Unit tests sit in the module they test. Tests that need a core are in `core/tests/node_suite/`.
- A change to the protocol changes `contracts/openapi/platform-node.yaml` too (`.agents/skills/api-contract/SKILL.md`). The core also accepts polls from nodes of the previous release ([version window](../../docs/core/nodes.md#versions-a-core-works-with)).
- A build for macOS compiles `src/check/loopback.c` with `xcrun`, so it needs the Xcode command line tools.

## Anti-patterns

- **Starting git outside `Seal::git`.** A run can write its checkout, so its config and hooks could run as the node's user.
- **Opening a path a run can write by name.** Go through `Dir` in `src/folder.rs`, which follows no links.
- **Creating a container, volume, account or temporary folder without a ledger entry first.** The entry is synced before the object exists. Without it, cleanup after a node kill cannot find the object. `core/tests/node_suite/owner_labels.rs` holds this.
- **Passing the node's environment to an external agent.** `agent_env` in `src/drive.rs` clears it and keeps a short list, because other variables can hold credentials.
- **Writing a vault value to a file, or sending text before it is masked.** Values go to the tool in variables only (`src/secrets.rs`).
- **A second way out of a run.** Container slots have no network and whole-device runs use the same gate. A write that no trusted operation covers is refused and reported, and the person's answer does not release it (`src/outbound/dispatch.rs`).
- **Making the shared build cache writable for a run.** Each run writes to its own layer (`src/build_cache.rs`).

## Commands

Once [the node builds against the new core](../../docs/development/not-running-yet.md), run from the repository root:

```sh
cargo test --locked -p lina-node --features test-tools
```

When restoring Linux CI, run the offline checks before loading the AppArmor profile.
On runners that restrict user namespaces, replace `/usr/local/bin/lina-node` in a copy of
`deploy/server/lina-node.apparmor` with both executable paths reported by Cargo for `lina-node`
and its unit test harness (including the hash). Load the profile, verify that user namespace
restrictions are active and the profile is loaded, then run the tests with `LINA_REQUIRE_NETNS=1`.
