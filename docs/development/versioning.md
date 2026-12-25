# Versioning and releases

The core and its binaries (`lina-core`, `lina-node`, `lina-telegram`), the engine archive and the app carry one
version. The engine (`agent-runtime/`) is maintained directly as part of LINA ([docs/core/engine.md](../core/engine.md)); a
release archive names it by the release version.

## Version numbers

LINA follows [Semantic Versioning 2.0.0](https://semver.org/spec/v2.0.0.html). Until `0.1.0` it is in its alpha:
nobody depends on it for daily use yet, each alpha follows a finished epic, and a fix waits for the next alpha.

| Version | What it is |
| --- | --- |
| `0.1.0-alpha.N` | Alpha N (N = 1, 2, 3, ...): released when an epic of `0.1.0` is closed, with the owner's approval |
| `0.1.0` | The release that closes the milestones of `0.1.0` and ends the alpha |
| `0.M.0` (M of 2 or more) | The release that closes the milestones of `0.M.0` |
| `0.M.P` (P of 1 or more) | The P-th fix release of `0.M.0`, closing the milestones of `0.M.P` ([After the alpha](#after-the-alpha)) |

A build that is not a release sorts after the last release it is built on, and below the next one:

| Build | During the alpha | After it |
| --- | --- | --- |
| Development | `0.1.0-alpha.N.dev.<count>+<commit>` | `<next>-dev.<count>+<commit>` |
| Nightly | `0.1.0-alpha.N.nightly.YYYYMMDD` | `<next>-nightly.YYYYMMDD` |
| Candidate | none | `<next>-rc.K` |

N is the last alpha released (`alpha.0` before the first), `<next>` the next release of the branch, `<count>`
`git rev-list --count HEAD` and `<commit>` the short commit. None of them is ever tagged.

- The milestones of a version are declared, all of them and in order, in
  [`.github/release-milestones.json`](../../.github/release-milestones.json). They are topics numbered from 01 and
  titled `NN. <Topic> (<version>)`, such as `10. LINA | Live World and standalone acceptance (0.1.0)`, or for a small
  release one milestone titled exactly with its version (`0.1.1`). Adding, renaming or dropping one on GitHub changes
  the declaration in the same step, through a pull request: the release fails while the two differ. A milestone whose
  title does not end in a version (`Native apps | Shared client, desktop and mobile (later)`, `Upkeep (rolling)`) is
  not planned for a release and is never declared.
- Work with no target version goes to a topic milestone titled `<Topic> (later)`, such as
  `Security: vault and post-quantum (later)`; there is no catch-all milestone. When a topic gets a target version, it
  takes a number and the version replaces `(later)`; when only some of its issues do, they move into one of that
  version's milestones. A topic milestone left empty is closed, not deleted.
- The alpha's milestones were first named by stage (`M3.5 ...`, `M4 ...`), then merged into one milestone `0.1.0`,
  whose epics the first two alphas shipped. Topics numbered from 01 replaced it. It stays closed as their record.
- M0 and M1 shipped as `0.0.1-alpha.1`, followed by the fix `0.0.1-alpha.1.1`. Those two tags stay as the record of
  the first alpha; every new version sorts above them.
- `Upkeep (rolling)` holds maintenance that never finishes as a whole. It is neither a version's milestone nor a
  topic. [Delivery](delivery.md#issues-without-a-target-version) says how to review it and the `(later)` topics.

Semantic Versioning orders them:

`0.0.1-alpha.1.1` < `0.1.0-alpha.0.dev.4310+…` < `0.1.0-alpha.1` < `0.1.0-alpha.1.dev.4400+…` <
`0.1.0-alpha.1.nightly.20261220` < `0.1.0-alpha.2` < … < `0.1.0` < `0.2.0-dev.5000+…` < `0.2.0-nightly.20270301` <
`0.2.0-rc.1` < `0.2.0` < `0.2.1`

Pre-release identifiers compare as numbers when they are digits and as text when they are words (`dev` < `nightly` <
`rc`), and a longer list of equal identifiers sorts later (`alpha.1` < `alpha.1.dev.…`). Build metadata (`+<commit>`)
never orders: the commit count does, and it grows with every commit on `main`.

## Builds that are not releases

- A build of a release tag's own commit reports the release version.
- `LINA_PRERELEASE=nightly.YYYYMMDD` in the environment of a build makes it a nightly, and `LINA_PRERELEASE=rc.K` a
  candidate after the alpha. Anything else in that variable, and a candidate during the alpha, fails the build.
- Any other build is a development build, with the version in `Cargo.toml` as its base. A shallow clone, whose count
  would be wrong, leaves the count out (`….dev+<commit>`), and a build without Git reports `….dev` (`-dev` after the
  alpha).

The server the owner uses every day runs releases only: the alphas until `0.1.0`. Development builds run on
development nodes only. There is no separate test core.

## Branches and tags

LINA is developed on one trunk, `main`:

- Every change is a short-lived branch that reaches `main` through a pull request and the merge queue
  ([delivery](delivery.md)). A feature that is not finished ships behind a switch that keeps it off, rather than
  waiting on a long-lived branch.
- A release is a tag on a commit of `main`. During the alpha there is no other branch to release from.
- A tag `v<version>` is made for a release only. Tags are never moved or deleted: the repository's `release tags`
  ruleset refuses to update or delete any `v*` tag, with no bypass.

The former trunk, `dev`, becomes `main` when its last push passes CI and the merge queue is empty. The
`legacy-import` tag preserves the older history that previously occupied `main`. The next release waits until a
nightly run on `main` passes on a later day. The Release workflow accepts trunk commits under either name to cover
tags created across the [switch](ci.md#the-switch-from-dev-to-main).

## From a change to the core

A change travels one road, and each step has a gate:

1. **Pull request.** A short-lived branch from an issue ([delivery](delivery.md)). Its CI runs the checks that
   decide whether it may be enqueued ([required checks](ci.md#required-checks-on-main)).
2. **Merge queue.** The queue tests each merge commit before it lands on the trunk, so the trunk only takes commits
   that passed ([merge queue](ci.md#merge-queue-and-main-push-split)). A push to the trunk runs the post-merge checks.
3. **Nightly run.** Every night CI runs every check on the trunk, the slow ones a pull request skips included
   ([CI](ci.md); #2014 adds the schedule, and until then a manual run of `ci.yml` on the commit stands in), and the
   Release workflow builds and installs that night's installers ([Nightly builds](#nightly-builds)). A manual run of
   `ci.yml` on the trunk runs the same checks and can stand in for the night before a release. Nothing is released
   while the trunk's last nightly or manual run is red.
4. **Release tag.** With the owner's approval, a commit whose nightly or manual CI run passed is tagged: an alpha after an epic
   closes, later a release when its milestones close ([Making a release](#making-a-release)). The Release workflow
   checks the tag ([below](#what-the-release-workflow-checks)) and makes a draft the owner publishes.
5. **The core.** The server the owner uses every day is upgraded to the published release, with a backup first
   ([the upgrade promise](#the-upgrade-promise)). Development and nightly builds never reach it.

Which check runs at which step is decided by what it costs and what it catches, and is kept in [CI](ci.md).

## What the Release workflow checks

Before it builds anything for a tag, the Release workflow fails it (`scripts/release/milestone_closed.py`) when:

- The tag is not a release: a development build, a nightly, a candidate, `0.1.0-alpha.0`, an old `0.0.1-alpha` form and
  `1.0.0` or later are never tagged.
- `v0.1.0-alpha.N`: the tagged commit is not on the trunk (`main`, or `dev` for a commit from before the switch); N is above 1 and
  `v0.1.0-alpha.(N-1)` is not tagged; or the `## Epics` table of `docs/releases/0.1.0-alpha.N.md` names no epic, or an
  epic it names is not an issue of milestone `0.1.0` or of a topic declared for `0.1.0`, is not closed, has no
  `Done: <evidence>` state or was already named by an earlier alpha's notes.
- `v0.M.0`: the tagged commit is not on the trunk. `v0.M.P` with P above 0: it is not on `release/0.M`, or
  `v0.M.(P-1)` is not tagged.
- `v0.M.P`: `.github/release-milestones.json` declares no milestones for `0.M.P`, or declares something other than one
  milestone titled `0.M.P` or topics of `0.M.P` numbered from 01 without a gap or a repeat.
- `v0.M.P`: a declared milestone is missing on GitHub, still has open issues or is not closed; or GitHub has another
  milestone whose title ends in `(0.M.P)`, open or closed.
- `v0.M.P`: the `## Milestones` table of `docs/releases/<version>.md` has no row whose state is `Done: <evidence>` for a
  declared milestone, names one twice, or lists them out of order. Another version's milestone the table names must be
  closed too, and it names no `(later)` topic or `Upkeep (rolling)`.
- The `## Epics` table (alpha) or `## Milestones` table (`0.M.P`) has a line after its header that is not a row of two
  cells, such as one whose title has a `|` that is not written `\|`.
- The milestones, their declaration or the epics cannot be read.

The tag must also equal the version the commit builds, and released store migrations must be unchanged
(`scripts/ci/check_release_migrations.py`).
It also fails any release tag while the trunk's last finished nightly or manual CI run is red or none has finished
yet, or whose commit has no nightly or manual CI run that passed (`scripts/release/ci_passed.py`,
[Nightly run](ci.md#nightly-run)). A manual run on the trunk's head (`gh workflow run ci.yml --ref <trunk>`) meets
both when that head is the commit to tag, so a release need not wait for the night; a red run blocks until a newer
nightly or manual run passes.

## Making a release

Every release needs the owner's approval. The steps for a release from the trunk; a fix release follows them on
`release/0.M` ([After the alpha](#after-the-alpha)).

1. When an epic of `0.1.0` is closed (for an alpha) or every milestone declared for the release is (for `0.M.P`), open
   the release pull request to `main`:
   - Run `python3 scripts/release/fold_changelog.py` from the repository root: it groups the
     [fragments](../../changelog.d/README.md) by heading in issue number order under `## [Unreleased]` in
     `CHANGELOG.md` and removes the fragment files. Insert `## [<version>] - <date>` between `## [Unreleased]` and the
     new entries.
   - Add `docs/releases/<version>.md` and a row in [docs/releases/README.md](../releases/README.md). An alpha's notes
     have an `## Epics` table: one row per epic it ships, `#<issue> <name>` and `Done: <evidence>` (where its exit
     check ran and what it showed). A later release's notes have a `## Milestones` table with one such row for
     each milestone `.github/release-milestones.json` declares for it, in that order and by its full title. A `|` in a
     title is written `\|`: `| 01. Icarus \| Sessions, workers and recovery (0.1.0) | Done: <evidence> |`.
     The core is built with the names of these files as its list of releases, which decides the nodes it works with
     ([the upgrade promise](#the-upgrade-promise)).
   - Set the version in `Cargo.toml`, `Cargo.lock`, `apps/package.json` and `apps/package-lock.json` to the release.
2. After it merges, audit the commit. Run the pre-release audit
   ([.agents/skills/release-upgrade-safety/SKILL.md](../../.agents/skills/release-upgrade-safety/SKILL.md)) on its
   archives (a manual run of the Release workflow on `main`), the upgrade from the previous release included, and
   check that a nightly or manual CI run on that commit passed. After the alpha, build candidate K first: run the
   Release workflow on `main` with `candidate: K`. A fix found here merges into `main` like any change and is audited
   again.
3. With the owner's approval, tag the audited commit `v<version>` and push the tag. The workflow builds the archives
   from the tag, attests each archive's build provenance, and makes a draft release page (a pre-release for an alpha)
   with the notes, every archive and `SHA256SUMS` already attached.
4. The repository's releases are immutable: once published, a release's assets and its tag cannot change, so every
   asset goes onto the draft and nothing is added afterwards. Before publishing, check the draft: each archive
   verifies against `SHA256SUMS` and `gh attestation verify <archive> --repo lina-system/lina`. The owner then
   publishes it. A published release that turns out wrong is followed by the next release, never edited.
5. After `0.M.0`, move the version in a pull request to `main` to `0.(M+1).0`, so its builds head for it. During the
   alpha the version stays at the alpha just released.

## After the alpha

The alpha ends with `0.1.0`, when its milestones close, and LINA is then in daily use. Versions are `0.M.P`: the
minor M counts releases in order (`0.1.0`, `0.2.0`, ...), and the patch P counts the fix releases of one; each release
closes the milestones declared for it. `0.M.0` is still a tag on `main`. Only when `0.M.0` needs a fix is a
branch `release/0.M` cut from its tag; every `0.M.P` with P above 0 is built and tagged there. A fix merges into `main`
first and is picked onto `release/0.M` by a pull request; a fix that only the release line needs goes to `release/0.M`
with a matching change to `main`. The notes of a fix release also go to `main` before the next `0.M.0` is tagged, so that
its core knows which release came before it. `1.0.0` comes when the owner declares a stable release. Before the first fix
release, `scripts/ci/check_release_migrations.py` takes its baseline from the release line being fixed, not from a
newer release of `main`.

## The upgrade promise

- Each release is tested upgrading from the release just before it (`0.0.1-alpha.1.1` before `0.1.0-alpha.1`, then
  `0.1.0-alpha.1` before `0.1.0-alpha.2`), with a database backup first and the way back restored from it.
- A node works with a core of its own release or one release ahead: upgrade the core first, then the nodes. With a core
  one release ahead a node finishes the work it has and gets no new work until it is upgraded. The core refuses any
  other node and says which side to upgrade ([Versions a core works with](../core/nodes.md#versions-a-core-works-with)).
  A build that is not a release counts as the last release it is built on, so every development build after
  `0.1.0-alpha.2` counts as `0.1.0-alpha.2`. Development builds and candidates of `0.1.0` made after its alphas are
  accepted by every alpha core, because they do not name the alpha they follow. The core counts the releases between the
  two versions from the files of `docs/releases` it was built with, so `0.1.0` works with the last alpha only, and `0.2.0` with the last `0.1.P` only.
- The app supports a core of its own release, whatever build of it runs: the two ship in one archive. It tells its
  user to update when the core it talks to is of another release.
- Store migrations only go forward. The way back from an upgrade is the backup taken right before the core upgrades:
  the [install command](../operations/install.md#upgrade) takes it by itself, stops when it fails, and prints the command
  that restores it. The Release workflow's `Install` jobs upgrade the previous release to every build and restore that
  backup under the previous release (`scripts/release/check_upgrade.sh`), so each release has done it once.

## Nightly builds

Every night CI runs every check on `main` ([CI](ci.md), from #2014), and at the same time the Release workflow
builds the installers: the `lina-server` archives, the macOS engine and `SHA256SUMS`, reporting
`0.1.0-alpha.N.nightly.YYYYMMDD` during the alpha and `<next>-nightly.YYYYMMDD` after it (the UTC date). It installs
them on a clean machine as it does a release's and keeps them 7 days as the run's artifact `release-<that version>`. A
nightly is never tagged, gets no release page and is never deployed.

## Where the version lives

| Place | What it holds |
| --- | --- |
| `Cargo.toml` `[workspace.package] version` | During the alpha the last alpha (`0.1.0-alpha.0` before the first), after it the release `main` builds next; every crate takes it with `version.workspace = true` |
| `apps/package.json` `version` (and `apps/package-lock.json`) | The same version; the app build fails when the two differ |
| Git tag | `v` + the release version, on the commit that release is built from |
| `CHANGELOG.md` heading | `## [<version>] - <date>` |

What reports it, by the rules above:

- `lina-core --version`, `lina-node --version` and `lina-telegram --version` (`core/build.rs`).
- `GET /api/lina/status/checks`, field `core_version` (`contracts/openapi/platform.yaml`).
- The app's settings, page 고급, group 버전: the app's own version and the core's (`apps/scripts/version.ts`).
