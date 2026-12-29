# Versioning and releases

The server, `lina-node`, `lina-telegram` and the app share one LINA version.
[Psyche maintains the engine](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/docs/core/engine.md).
Server releases remain on hold until [the new core can run](not-running-yet.md).
The [bridge](../../crates/lina-psyche-bridge/Cargo.toml) pins Psyche to one commit. Move `rev`, `version`, `PSYCHE_VERSION`
and [`made_for`](../../agents/README.md#product-definition) together.

## Version numbers

Start at `0.0.1`. Choose the next number by the effect of the changes since the last stable release.
Use the highest applicable change and reset all lower numbers to zero.

| What changes for someone using LINA | Number to increase | Example from `0.0.1` |
| --- | --- | --- |
| The upgrade requires them to take action | First (major) | `1.0.0` |
| They can do something new | Second (minor) | `0.1.0` |
| Fixes only | Third (patch) | `0.0.2` |

Use the next intended stable number as the base for development. Builds of the same base sort
in this order under [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html).

`0.0.1-dev.123+abcdef1234` < `0.0.1-nightly.20261226` < `0.0.1-rc.1` < `0.0.1`

Numeric identifiers compare as numbers. The commit count orders development builds on `main`.
The `+<commit>` metadata does not affect ordering.

Use `Next` for work that follows the first release, `Later` for work without a target version
and `Rolling` for ongoing maintenance. None of them gates a tag. See [delivery](delivery.md#issues-without-a-target-version) for issue review.

## Builds that are not releases

Only the matching release tag on `main` produces the stable version. Keep all other builds untagged.

| Build | Example | How to make it |
| --- | --- | --- |
| Development | `0.0.1-dev.123+abcdef1234` | Use the default build with `git rev-list --count HEAD` and the short commit |
| Daily | `0.0.1-nightly.20261226` | Set `LINA_PRERELEASE=nightly.YYYYMMDD` with the UTC date |
| Candidate | `0.0.1-rc.1` | Run Release manually on `main` with `candidate: 1` to set `LINA_PRERELEASE=rc.1` |

A shallow checkout omits the unreliable count (`0.0.1-dev+abcdef1234`). Without Git the build
reports `0.0.1-dev`. Candidate numbers start at 1. Invalid prerelease settings fail the build.
Candidates are previews only. Use development builds only on development nodes.

## Branches and tags

Every change, including a fix, reaches `main` through a short-lived branch and a pull request with
[auto-merge](delivery.md#auto-merge). Keep unfinished features switched off. Tag the approved commit
on `main` as `v<version>`, for example `v0.0.1`. From `0.0.1` onward, never move or delete a
published `v*` tag. The `release tags` ruleset has no bypass.

The first release after the [switch from `dev` to `main`](ci.md#the-switch-from-dev-to-main)
waits for a passing nightly on `main` on a later day.

## From a change to the core

1. Auto-merge requires [all required checks](ci.md#required-checks-on-main), including `main green`.
   Sensitive PRs run full CI before merging.
2. Quick checks run on every push to `main`. Full CI tests the newest `main` and may cover several
   merges. `main green` refreshes asynchronously. If a run fails, pause releases and follow
   [manual recovery](delivery.md#when-main-turns-red).
3. [Nightly CI](ci.md#nightly-run) runs all standalone checks. A manual run of
   `ci.yml` on `main` can stand in. [Nightly Release](#nightly-builds) is paused.
4. Once server releases resume, follow [Making a release](#making-a-release) to audit the commit, get owner approval and tag it.
   The Release workflow checks the tag and prepares a draft for the owner to publish.
5. Back up the owner's everyday server before upgrading it to a published stable release.
   Keep development, daily and candidate builds off that server.

## What the Release workflow checks

Release checks the version and public text and builds the app. **Server release unavailable**
blocks all tags even when those checks and the following gates pass. No server archives or release
page are published during the hold.

- The tag must be `v` followed by the stable version the commit builds. The commit must be on `main`.
  Start with `v0.0.1`, then increase one number by one and reset lower numbers. Ignore historical alpha tags.
- Every release, including `0.0.1`, needs `docs/releases/<version>.md` with exactly one line beginning `Done:` followed by
  nonempty evidence of what ran and what it showed. No table is required.
- `0.0.1` also requires exactly one GitHub milestone titled `First release`, closed with zero open issues.
  Missing or unreadable milestone data blocks that release. The milestone is declared in
  [`.github/release-milestones.json`](../../.github/release-milestones.json).
  Closing the milestone does not trigger a release. Later releases have no milestone requirement.
- The latest finished nightly or manual CI run on `main` must have passed, and the tagged commit
  must have a passing nightly or manual run (`scripts/release/ci_passed.py`). Missing runs block
  the release. A red run blocks until a newer full run passes. Running `gh workflow run ci.yml --ref main`
  when the candidate is at the head of `main` can satisfy both checks.

## Making a release

Use this procedure only once server packaging, installation and upgrade checks return.
Run [Psyche's migration checks](https://github.com/thisisjun786/psyche/blob/995242520892a07d3242651888b3018eab69d300/.agents/skills/store-migration/SKILL.md)
at the exact revision the candidate ships.

1. Open a release pull request to `main` once the release scope is complete. For `0.0.1`, check
   the [first-release condition](#what-the-release-workflow-checks).
   - Run `python3 scripts/release/fold_changelog.py` from the repository root. It groups the
     [fragments](../../changelog.d/README.md) by heading in issue number order under `## [Unreleased]`
     in `CHANGELOG.md` and removes the fragment files. Insert `## [<version>] - <date>` between
     `## [Unreleased]` and the new entries.
   - Add `docs/releases/<version>.md` and a row in
     [docs/releases/README.md](../releases/README.md). The core uses stable release filenames
     to determine [node compatibility](#the-upgrade-promise). Include `Done: <evidence>` in every release's notes.
   - Set `Cargo.toml`, `Cargo.lock`, `apps/package.json` and `apps/package-lock.json` to the same version.
2. After merge, run Release manually on `main` with `candidate: K`. Run the
   [pre-release audit](../../.agents/skills/release-upgrade-safety/SKILL.md) on the archives and
   verify the evidence on that exact commit. Check full CI. Merge fixes through `main` and repeat
   the audit whenever the candidate commit changes.
3. Obtain the owner's approval. Tag that exact commit `v<version>` and push the tag. Release
   builds from the tag, attests each archive's provenance and attaches the notes, every archive
   and `SHA256SUMS` to a draft.
4. Verify each archive against `SHA256SUMS` and run
   `gh attestation verify <archive> --repo lina-system/lina` before the owner publishes the draft.
   Published assets and tags are immutable. Ship corrections in the next release.
5. Set the shared version to the next intended stable number in a pull request to `main`.

## After the alpha

The alpha releases and their four tags were withdrawn. Keep the notes and changelogs as history.
Clones may still have alpha tags, so the release order check ignores them. The legacy `0.1.0-alpha.2` sorts above
`0.0.1`. Keep the old installation intact and start a separate clean installation.
Automatic downgrade refusal with a clear explanation is recommended but still unimplemented.
There is no verified one-time migration. Such a migration would need explicit consent, a backup,
compatibility checks and a tested rollback.

## The upgrade promise

- Starting with the second stable release, test an upgrade from the immediately preceding stable
  release with a database backup and a restore under the previous binary. `0.0.1` has no previous
  stable release. Keep [legacy installations](#after-the-alpha) separate.
- Upgrade the core first, then the nodes. Nodes of the same release get new work. Nodes one stable
  release behind may finish existing work only. The core refuses other releases.
  See [Versions a core works with](../core/nodes.md#versions-a-core-works-with).
- The app and server ship together. The app checks for the same release across build variants
  and indicates which side needs updating on a mismatch. The server will advertise a minimum
  accepted app version. That integration is pending, so keep the same-release check.
- Store migrations only go forward. The [upgrade command](../operations/install.md#upgrade) must
  take a backup first, stop on backup failure and print the restore command. Verify upgrade and
  restore in the Release workflow's `Install` jobs (`scripts/release/check_upgrade.sh`).

## Nightly builds

CI still runs nightly. Scheduled Release is paused until `0.0.1`. When it resumes on `main`,
use `<next>-nightly.YYYYMMDD` with the UTC date. Build and install the archives on a clean machine
and retain `release-<version>` as a workflow artifact for seven days. Daily builds stay separate from stable distribution.
They get no tag, release page or deployment. Never publish a daily artifact as stable.
Separate installation roots and update feeds still need integration.

## Where the version lives

| Place | What it holds |
| --- | --- |
| `Cargo.toml` `[workspace.package] version` and `Cargo.lock` | The next intended stable version, inherited with `version.workspace = true` |
| `apps/package.json` `version` and `apps/package-lock.json` | The same version as the server |
| Git tag | `v` + the release version, on the commit that release is built from |
| `CHANGELOG.md` heading | `## [<version>] - <date>` |

The binaries report it through `lina-core --version`, `lina-node --version` and
`lina-telegram --version` (`core/build.rs`). `GET /api/lina/status/checks` returns `core_version`
(`contracts/openapi/platform.yaml`). The app's settings show both versions on page 고급,
group 버전 (`apps/scripts/version.ts`).
