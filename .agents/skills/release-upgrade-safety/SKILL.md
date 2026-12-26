---
name: release-upgrade-safety
description: "Run the pre-release upgrade-safety audit before tagging a v<version> release: verify tag-diff migration immutability, store upgrade and rollback readiness, version and dependency pins, and release-branch discipline."
---

# Release upgrade safety

Run this audit on the exact candidate release commit before pushing its `v<version>` tag. Release versioning rules live in [docs/development/versioning.md](../../../docs/development/versioning.md)
and store migration rules live in [docs/store.md](../../../docs/store.md).

The root workspace release checks and server release are [unavailable](../../../docs/development/not-running-yet.md)
until the core, node, Telegram bridge and runtime build for every release target and the package
can initialize and upgrade a store. Keep the tag on hold until all gates below pass.

## Release gates

### 1. Migration immutability and hygiene

Use [Psyche's migration checks](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md)
at the revision the candidate ships. Compare against the migrations shipped with the previous
LINA release tag on this release line. The candidate is already on `main`, so comparing against
`origin/main` can miss the entire interval. Reject any modification, deletion or rename of a
released migration. Check numbering and data removal for every new migration in the interval.

If any released SQL file in the [migration history](https://github.com/thisisjun786/psyche/tree/995242520892a07d3242651888b3018eab69d300/storage/postgres/migrations) changed, revert it and ship a new
forward migration instead.

### 2. Schema upgrade and rollback readiness

Run the store upgrade, data-report and row-level security integration tests at the matching
Psyche revision. Exercise the upgrade with LINA's candidate core as well.

Confirm before tagging:

1. Any renamed store table or column is recorded in [Psyche's rename table](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/storage/postgres/renames.tsv) so
   `data report --before` accounts for moved rows.
2. Each `DROP` in a new migration has been reviewed and explicitly listed in `REVIEWED_DROPS`
   in Psyche's migration data check. Reject `CASCADE`, `DELETE` and `TRUNCATE` even after review.
3. PostgreSQL migrations are forward-only.
   Verify release notes call out taking a database dump before upgrading whenever schema changes
   cannot be served by the previous binary.

### 3. Version, pinned toolchains, dependencies, and public text

Verify `Cargo.toml`, `apps/package.json`, `Cargo.lock`, and `apps/package-lock.json` agree on the
release version, `changelog.d/` fragments are folded into `CHANGELOG.md` via
`scripts/release/fold_changelog.py`, toolchains stay pinned (`rust-toolchain.toml`,
`apps/native/rust-toolchain.toml`), the root workspace passes the dependency checks in `deny.toml`,
inherited-source notices are clean, and public text leaks no personal data. Run these checks
from the LINA repository root.

```sh
cargo-deny --locked check bans sources
cargo-deny --locked check advisories
python3 scripts/ci/check_old_names.py
node --input-type=module -e 'import { readBuildVersion } from "./apps/scripts/version.ts"; console.log(readBuildVersion())'
bash scripts/ci/check_rust_toolchain_pin.sh
python3 scripts/ci/check_ported_notices.py
node apps/scripts/check-personal-data.ts --files README.md CHANGELOG.md
```

### 4. Tag discipline

1. Audit the one commit the release is tagged on: if anything merges after a run, run it again on the new commit.
2. Wait until every required check on that commit is green.
3. Obtain owner approval and tag that exact commit `v<version>`. Never move or delete a published tag.

### 5. Install and upgrade on the candidate

Before the tag, on the archives of an isolated build of the candidate commit (a manual Release run or the pull
request's, never a live server):

1. Clean install: the run's `Install` jobs pass (install.sh from the archives, a first answer, a second run changes
   nothing, and `check_upgrade.sh`: the previous release upgrades, and its automatic backup is restored under it). Then join one node with `lina-node join` and see it in `GET /api/lina/nodes`.
2. Upgrade straight from the last public release (`v0.0.1-alpha.1.1` before `v0.1.0-alpha.1`): install it, write
   synthetic data (conversations, goals, a joined node), take a `data report`, upgrade to the candidate with the
   command of [docs/operations/install.md](../../../docs/operations/install.md#upgrade), which takes the backup, and compare
   `data report --before`. Then take the way back (the restore command it printed; the old release must answer again)
   and run the upgrade a second time.
3. Run 1 and 2, and the exit check of each milestone `.github/release-milestones.json` declares for the version (for an
   alpha, of each epic its notes name), which the release notes record as `Done: <evidence>`, on the same final
   candidate commit: if anything merges after a run, run it again on the new commit.

A throwaway machine in a container usually mounts `/tmp` without the right to run programs: run `data read-back`
there with `TMPDIR` set to a folder that allows it, or every agent fails with `no_hello`.

After the release is published, install once more on a clean machine by following the public README and the release
page alone.
