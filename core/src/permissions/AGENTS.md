# Permissions

Decides whether a call runs, runs on a kept copy, asks on a card, or is blocked. It also owns approvals, decision rows, secrets, redaction, passkeys, pairings and MCP sign-ins. The masking itself is the crate [contracts/masking](../../../contracts/masking/README.md), named `redact` here. Behavior is described in [permissions.md](../../../docs/core/permissions.md), [secrets.md](../../../docs/core/secrets.md), [mcp.md](../../../docs/core/mcp.md) and [spend.md](../../../docs/core/spend.md).

## STRUCTURE

| Folder | Holds |
| --- | --- |
| `ask/` | One-shot approval grants, and card keys and data |
| `keep/` | Snapshot archive, the copies a node keeps, snapshot tests |
| `mcp_oauth/` | Grant store, loopback proxy, sign-in relay, renewal, sign-out and revocation |
| `passkey/` | A stand-in passkey for tests |
| `policy/` | Read and write rules; `policy/command/` reads shell text |
| `secrets/` | The `op` backend, and the grounds for a task to use an item |

## WHERE TO LOOK

| Task | Place |
| --- | --- |
| Verdict on an engine tool call | `policy.rs` (`rule`, `served`), called by `core/src/application/sessions/host.rs` |
| A dangerous command pattern | `policy/command/patterns.rs`; option tables in `policy/command/options.rs` |
| Which acts always ask | `floor.rs` |
| What the owner reads on a card or a verdict | `words.rs` |
| Snapshot before a command, and its undo | `keep.rs`, `decision.rs` (`undo`, `sweep`) |
| Outward act of a run, and its destination | `outward.rs`, `send.rs`; Goals opens the card in `core/src/goals/outward.rs` |
| Write outside a task folder | `write_grant.rs` |
| Access to take back after a restore | `withdrawn.rs`, called by `core/src/application/upkeep/withdrawals.rs` |

## CONVENTIONS

- **Imports.** Permissions may import no other domain. Other domains call it, and it returns a verdict or card data for them to act on. `scripts/ci/check_domain_boundaries.py` holds this.
- **A new card code** goes on exactly one list of `floor.rs`. `Code::listed` stops the build for a constant on no list, and a test there compares the lists with every rule and card maker. Add nothing to `PENDING`: it is being emptied.
- **A code a chat shows** also needs words in `words.rs` and a place in the `code` enum of `contracts/openapi/talk.yaml`. Tests in `words.rs` compare them, and compare the card texts with `apps/web/src/fixtures/approvals.json`.
- **A new command rule on the floor** needs an example in `policy/must_stop.rs`, or its test fails.
- **A new allow or block path** is a variant of `AllowRule` or `BlockRule` in `policy.rs`. Its id is stored in decision rows, so never rename one.
- **A call runs only on `decision::Allowed`**, which only the code that writes a decision row can make. `Allowed::unrecorded` is for tests.
- **Tests with a vault** use `StandIn` from `secrets.rs`, behind the `test-tools` feature.

## ANTI-PATTERNS

- Do not treat command text as a security boundary. A variable or a script hides what runs, so `keep.rs` copies the whole scope a command may write, not the targets it names. When `policy/command/scope.rs` misreads a word, it must keep more or ask, never less.
- Do not remove a command from `policy/must_stop.rs` to make a loosened rule pass. That list is the promise that these calls stop.
- Do not add `Debug`, `Display`, `Clone` or `Serialize` to `Secret`, or `Debug` to the types in `mcp_oauth/held.rs`. Their absence keeps values out of logs and JSON.
- Do not cut a text before masking it. `redact::card` masks first, so that no part of a secret is left at the cut.
- Do not run git in the keeper except through `git_run` in `keep.rs`. It turns off hooks, filters and other programs that a repository's config can name.
- Do not fetch an OAuth endpoint without `mcp_oauth/ssrf.rs`. For a public server it refuses private and loopback addresses.
- Do not let a brief, a summary or a yes to another question approve a floor act. Only its own card does, apart from the codes in `YES_STILL_GRANTS`.
- Do not delete a decision row. A trigger refuses it, and `core/tests/store_rules/withdrawn.rs` tests that.
- Do not add a kind of revocable access without adding it to `withdrawn.rs`, or a restored backup gives it back.

## COMMANDS

Run from the repository root.

```sh
cargo test --locked -p lina-core --lib permissions::
cargo test --locked -p lina-core --test goals_suite <module>::
```

`goals_suite` has `decisions`, `passkeys`, `pairing`, `spend`, `mcp_oauth` and `write_grants`. `node_suite` has `kept`, `secrets` and `sends`. `goal_suite` has `outward` and needs the `engine` feature with a built `lina-agent-runtime`.
