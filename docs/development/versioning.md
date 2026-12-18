# Versioning and releases

The core and its binaries (`lina-core`, `lina-node`, `lina-telegram`), the engine archive and the app carry one
version. The engine (`engine/`) is maintained directly as part of LINA ([docs/core/engine.md](../core/engine.md)); a
release archive names it by the release version.

## Version numbers

LINA follows [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html). It is in its alpha up to M5: each
release closes a milestone, nobody depends on it for daily use yet, and a fix waits for the next milestone release.
The release that closes M5 is `0.1.0` and ends the alpha.

| Version | What it is |
| --- | --- |
| `0.0.3`, `0.0.4` | An alpha release: it closes milestone `0.0.3` (M2, M3, M3.5 and M3.6) or `0.0.4` (M4) |
| `0.1.0` | The release that closes milestone `0.1.0` (M5) and ends the alpha; there is no `0.0.5` |
| `0.M.0` (M of 2 or more) | The release that closes milestone `0.M.0` |
| `0.M.P` (P of 1 or more) | The P-th fix release of `0.M.0`, after the alpha only, closing milestone `0.M.P` ([After the alpha](#after-the-alpha)) |
| `<release>-rc.K` | Candidate K of the next release; never tagged |
| `<release>-nightly.YYYYMMDD` | The nightly build of `main` on that date (UTC); never tagged |
| `<release>-dev.<count>+<commit>` | Any other build: `<count>` is `git rev-list --count HEAD`, `<commit>` the short commit |

`<release>` is always the next release of the branch the build is made from.

- Each release has one milestone on GitHub, titled exactly with its version (`0.2.0`). Its work is split into epic
  issues and their sub-issues (World, Records and Glasses in `0.2.0`), never into more milestones. A milestone whose
  title is not a version (`Native mobile app (later)`) is not planned for a release yet.
- The alpha's milestones were named by stage: `MN <name>` and `MN.x <name>`, where MN.x ships with MN. Once M3.5 is
  closed they are renamed `0.0.3`, `0.0.4` and `0.1.0`; until then the Release workflow's check also accepts the old
  names, MN with every MN.x for `0.0.N` and M5 with every M5.x for `0.1.0`.
- M0 and M1 shipped as `0.0.1-alpha.1`, followed by the fix `0.0.1-alpha.1.1`. Those two tags stay as they are. M2 is
  closed and ships in `0.0.3`, the first release of this scheme: there is no `0.0.2`. M4 ships as `0.0.4` and M5 as
  `0.1.0`.
- "Alpha" is a word in the release notes, never part of the number.

Semantic Versioning orders every build of a release between the release before it and its own release:

`0.0.1-alpha.1.1` < `0.0.3-dev.4310+…` < `0.0.3-nightly.20261220` < `0.0.3-rc.1` < `0.0.3` < `0.0.4-dev.4400+…` <
`0.0.4` < `0.1.0-dev.4500+…` < `0.1.0` < `0.1.1` < `0.2.0`

Pre-release identifiers compare as text when they are words (`dev` < `nightly` < `rc`) and as numbers when they are
digits. Build metadata (`+<commit>`) never orders: the commit count does, and it grows with every commit on `main`.

## Builds that are not releases

- A build of a release tag's own commit reports the release version.
- `LINA_PRERELEASE=rc.K` or `LINA_PRERELEASE=nightly.YYYYMMDD` in the environment of a build makes it report
  `<version>-rc.K` or `<version>-nightly.YYYYMMDD`. Anything else in that variable fails the build.
- Any other build reports `<version>-dev.<count>+<commit>`, with `<version>` from `Cargo.toml`. A shallow clone, whose
  count would be wrong, reports `<version>-dev+<commit>`, and a build without Git `<version>-dev`.

The server the owner uses every day runs releases only. Development builds run on development nodes only. There is no
separate test core.

## Branches and tags

LINA is developed on one trunk, `main`:

- Every change is a short-lived branch that reaches `main` through a pull request and the merge queue
  ([delivery](delivery.md)). A feature that is not finished ships behind a switch that keeps it off, rather than
  waiting on a long-lived branch.
- A release is a tag on a commit of `main`. During the alpha there is no other branch to release from.
- A tag `v<version>` is made for a release only. Tags are never moved or deleted: the repository's `release tags`
  ruleset refuses to update or delete any `v*` tag, with no bypass. The tags `v0.0.1-alpha.1` and `v0.0.1-alpha.1.1`
  stay as the record of the first alpha.

Until the switch, the trunk is named `dev`, and the branch then named `main` is an older line that nothing merges
into. The switch comes after M3.6 closes, on a day with no release and an empty merge queue: it keeps that older line
as a tag, removes it and renames `dev` to `main`. `0.0.3` is released on a later day, once a nightly run on `main` is
green. The Release workflow and its check accept a release on either name.

## What the Release workflow checks

Before it builds anything for a tag, the Release workflow fails it (`scripts/release/milestone_closed.py`) when:

- The tag is not a release: a candidate, a nightly, a development build, an old `0.0.1-alpha` form, `0.0.1`, `0.0.2`,
  `0.0.5` or later, a fix release of the alpha (`0.0.3.1`) and `1.0.0` or later are never tagged.
- `v0.0.3`, `v0.0.4`, `v0.1.0` or `v0.M.0`: the tagged commit is not on the trunk (`main`, or `dev` before the
  switch).
- `v0.M.P` with P above 0: the tagged commit is not on `release/0.M`, or `v0.M.(P-1)` is not tagged.
- The milestone titled exactly with the version (before the renaming, MN and every MN.x, or M5 and every M5.x for
  `0.1.0`) is missing, still has open issues or is not closed, or has no row in the `## Milestones` table of
  `docs/releases/<version>.md` whose state is `Done: <evidence>`. Another milestone the table names (M2 in `0.0.3`)
  must be closed too.
- The milestones cannot be read or are not a list of milestones.

The tag must also equal the version the commit builds, and released store migrations must be unchanged
(`scripts/ci/check_release_migrations.py`).

## Making a release

Every release needs the owner's approval.

The steps for a release from the trunk; a fix release follows them on `release/0.M` ([After the alpha](#after-the-alpha)).

1. When the release's milestone is closed, open the release pull request to `main`. Run
   `python3 scripts/release/fold_changelog.py` from the repository root: it groups the
   [fragments](../../changelog.d/README.md) by heading in issue number order under `## [Unreleased]` in `CHANGELOG.md`
   and removes the fragment files. Insert `## [<version>] - <date>` between `## [Unreleased]` and the new entries. Add
   `docs/releases/<version>.md` with its `## Milestones` table (one row per milestone it closes, `Done: <evidence>`:
   where its exit check ran and what it showed) and a row in [docs/releases/README.md](../releases/README.md). The
   version in `Cargo.toml`, `Cargo.lock`, `app/package.json` and `app/package-lock.json` is already the release's.
2. After it merges, build candidate K: run the Release workflow on `main` with `candidate: K`. Run the pre-release
   audit ([.agents/skills/release-upgrade-safety/SKILL.md](../../.agents/skills/release-upgrade-safety/SKILL.md)) on
   its archives, the upgrade from the previous release included. A fix found here merges into `main` like any change,
   and the next candidate is K + 1 on the new commit.
3. With the owner's approval, tag the audited commit `v<version>` and push the tag. The workflow builds the archives from
   the tag, attests each archive's build provenance, and makes a draft release page (a pre-release for `0.0.N`) with
   the notes, every archive
   and `SHA256SUMS` already attached. The repository's releases are immutable: once published, a release's assets
   and its tag cannot change, so every asset goes onto the draft and nothing is added afterwards. Before publishing,
   check the draft: each archive verifies against `SHA256SUMS` and
   `gh attestation verify <archive> --repo lina-system/lina`. The owner then publishes it. A published release that
   turns out wrong is followed by the next release, never edited.
4. In a pull request to `main`, move the version to the next release (`0.0.4` after `0.0.3`, `0.1.0` after `0.0.4`,
   `0.(M+1).0` after `0.M.0`), so its builds head for it.

## After the alpha

The alpha ends with `0.1.0`, when M5 closes, and LINA is then in daily use. Versions are `0.M.P`: the minor M counts
releases in order (`0.1.0`, `0.2.0`, ...) and is not tied to a milestone number, and the patch P counts the fix
releases of one; each release closes the milestone titled with its version. `0.M.0` is still a tag on `main`. Only when `0.M.0` needs a fix is a branch
`release/0.M` cut from its tag; every `0.M.P` with P above 0 is built and tagged there. A fix merges into `main` first
and is picked onto `release/0.M` by a pull request; a fix that only the release line needs goes to `release/0.M` with a
matching change to `main`. `0.1.0` sorts above every `0.0.N`. `1.0.0` comes when the owner declares a stable release.
Before the first fix release, `scripts/ci/check_release_migrations.py` takes its baseline from the release line being
fixed, not from a newer release of `main`.

## The upgrade promise

- Each release is tested upgrading from the release just before it (`0.0.1-alpha.1.1` before `0.0.3`, then `0.0.3`
  before `0.0.4`), with a database backup first and the way back restored from it.
- A node works with a core of its own release or one release ahead: upgrade the core first, then the nodes.
- The app tells its user to update when the core it talks to runs a version it does not support.
- Store migrations only go forward. The way back from an upgrade is the backup taken right before the core upgrades;
  the upgrade takes it by itself (#2052), and until it does the [upgrade steps](../operations/install.md#upgrade)
  take it by hand. The release audit restores one such backup under the previous release before every release.

## Nightly builds

Every night CI runs every check on `main` ([CI](ci.md)). A nightly build reports `0.0.N-nightly.YYYYMMDD`. It is never
tagged and never deployed.

## Where the version lives

| Place | What it holds |
| --- | --- |
| `Cargo.toml` `[workspace.package] version` | The release `main` builds next; every crate takes it with `version.workspace = true` |
| `app/package.json` `version` (and `app/package-lock.json`) | The same version; the app build fails when the two differ |
| Git tag | `v` + the release version, on the commit that release is built from |
| `CHANGELOG.md` heading | `## [<version>] - <date>` |

What reports it, by the rules above:

- `lina-core --version`, `lina-node --version` and `lina-telegram --version` (`crates/lina-core/build.rs`).
- `GET /api/lina/status/checks`, field `core_version` (`docs/api/platform.yaml`).
- The app's settings, page 고급, group 버전: the app's own version and the core's (`app/scripts/version.ts`).
