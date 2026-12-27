# Permissions

Permissions govern whether a call runs, runs on a kept copy, asks on a card, or is blocked. See [permissions.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/permissions.md), [secrets.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/secrets.md), [mcp.md](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/mcp.md) and [spend.md](../../../docs/core/spend.md).

For shared policy, approval grants, snapshots, masking (`redact`), vault backends and MCP sign-ins, see the [Psyche source snapshot](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300).

## STRUCTURE

| Folder | Holds |
| --- | --- |
| `passkey/` | A stand-in passkey for tests |
| `secrets/` | The grounds for a task to use an item |

## WHERE TO LOOK

| Task | Place |
| --- | --- |
| Caller of the policy verdict on an engine tool call | `core/src/application/sessions/host.rs` |
| What the owner reads on a card or a verdict | `words.rs` |
| Outward act of a run, and its destination | `outward.rs`, `send.rs`; Goals opens the card in `core/src/goals/outward.rs` |
| Write outside a task folder | `write_grant.rs` |
| Grounds for using a secret | `secrets/grounds.rs` |

## CONVENTIONS

- **Imports.** Permissions may import no other domain. Other domains call it, and it returns a verdict or card data for them to act on. `scripts/ci/check_domain_boundaries.py` holds this.
- **A new card code** goes on exactly one policy floor list. `Code::listed` stops the build for a constant on no list. Add nothing to `PENDING`: it is being emptied.
- **A code a chat shows** also needs words in `words.rs` and a place in the `code` enum of `contracts/openapi/talk.yaml`. Tests in `words.rs` compare them, and compare the card texts with `apps/web/src/fixtures/approvals.json`.
- **A new command rule on the floor** needs a test example of a call that must stop.
- **A new allow or block path** is a variant of `AllowRule` or `BlockRule`. Its id is stored in decision rows, so never rename one.
- **A call runs only on `decision::Allowed`**, which only the code that writes a decision row can make. `Allowed::unrecorded` is for tests.
- **Tests with a vault** use `StandIn` behind the `test-tools` feature.

## ANTI-PATTERNS

- Do not treat command text as a security boundary. A variable or a script hides what runs, so the keeper copies the whole scope a command may write. When the parser misreads a word, it must keep more or ask, never less.
- Do not remove a command from the must-stop tests to make a loosened rule pass. That list is the promise that these calls stop.
- Do not add `Debug`, `Display`, `Clone` or `Serialize` to `Secret`, or `Debug` to types holding MCP OAuth credentials. Their absence keeps values out of logs and JSON.
- Do not cut a text before masking it. `redact::card` masks first, so that no part of a secret is left at the cut.
- Do not run git in the keeper except through `git_run`. It turns off hooks, filters and other programs that a repository's config can name.
- Do not fetch an OAuth endpoint without the SSRF check. For a public server it refuses private and loopback addresses.
- Do not let a brief, a summary or a yes to another question approve a floor act. Only its own card does, apart from the codes in `YES_STILL_GRANTS`.
- Do not delete a decision row. A trigger refuses it.
- Do not add a kind of revocable access without handling it during restore, or a restored backup gives it back.

## COMMANDS

Once [core tests can run again](../../../docs/development/not-running-yet.md), run from the repository root:

```sh
cargo test --locked -p lina-core --lib permissions::
cargo test --locked -p lina-core --test goals_suite <module>::
```

`goals_suite` has `decisions`, `passkeys`, `pairing`, `spend`, `mcp_oauth` and `write_grants`. `node_suite` has `kept`, `secrets` and `sends`. `goal_suite` has `outward` and needs the `engine` feature with a built `lina-agent-runtime`.
