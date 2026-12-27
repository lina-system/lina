---
name: release-upgrade-safety
description: "Audit a stable release on main before tagging it. Verify migration immutability, store upgrade and rollback readiness, version and dependency pins, and release evidence."
---

# Release upgrade safety

Run this audit on the exact candidate release commit before pushing its `v<version>` tag. Release versioning rules live in [docs/development/versioning.md](../../../docs/development/versioning.md)
and store migration rules live in [docs/store.md](../../../docs/store.md).

The root workspace release checks and server release are [unavailable](../../../docs/development/not-running-yet.md)
until the core, node, Telegram bridge and runtime build for every release target and the package
can initialize and upgrade a store. Keep the tag on hold until all gates below pass.
CI still runs nightly. Scheduled Release is paused and `Server release unavailable` blocks tags.

## Release gates

### 1. Migration immutability and hygiene

Use [Psyche's migration checks](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md)
at the revision the candidate ships. `0.0.1` has no prior stable release. Verify the initial
schema against Psyche's migration history. For later releases compare against the migrations
shipped with the previous stable LINA tag. The candidate is already on `main`, so comparing against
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
inherited-source notices are clean, and public text leaks no personal data. Verify the exact
Psyche dependency pin once integrated. The pin and server-advertised minimum app version
are pending. Until the server advertises a minimum, check that the app requires the same release.
Run these checks from the LINA repository root.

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

1. Audit the exact commit on `main`. Repeat the audit if the candidate changes. Verify the next
   [stable number](../../../docs/development/versioning.md#version-numbers) matches the intended tag.
2. For `0.0.1` only, require exactly one milestone named `First release`, closed with zero open
   issues. Closing it never triggers a release. Later versions have no milestone requirement.
3. For every release, including `0.0.1`, verify exactly one `Done: <evidence>` line in the version's release notes
   describes the checks and observed results on the final candidate. No table is required.
4. Wait for all required checks, including a passing latest finished nightly or manual CI run on
   `main` and a passing nightly or manual CI run on this commit. Complete the install audit below.
5. Obtain owner approval and tag that exact commit `v<version>`. Never move or delete a published tag.

### 5. Install and upgrade on the candidate

Before the tag, on the archives of an isolated build of the candidate commit (a manual Release run or the pull
request's, never a live server):

1. Require the `Install` jobs to pass. Run `install.sh` from the archives, verify a first answer
   and confirm a second install changes nothing. Join one node with `lina-node join` and see it in
   `GET /api/lina/nodes`. For `0.0.1`, verify a fresh store and a backup and restore on the candidate.
   There is no previous stable release. Preserve legacy `0.1.0-alpha.2` installations separately.
   Automatic downgrade refusal and a one-time migration remain unimplemented.
2. From the second stable release onward, require `check_upgrade.sh` to upgrade the previous stable
   release and restore its automatic backup under that previous release. Also install it, write
   synthetic data (conversations, goals, a joined node), take a `data report`, upgrade to the candidate with the
   command of [docs/operations/install.md](../../../docs/operations/install.md#upgrade), which takes the backup, and compare
   `data report --before`. Then take the way back (the restore command it printed; the old release must answer again)
   and run the upgrade a second time.
3. Run the applicable install, upgrade and release exit checks on the same final candidate commit.
   Repeat them if the candidate changes.

A throwaway machine in a container usually mounts `/tmp` without the right to run programs: run `data read-back`
there with `TMPDIR` set to a folder that allows it, or every agent fails with `no_hello`.

After the release is published, install once more on a clean machine by following the public README and the release
page alone.
