# Storage, backups, and consistency checks

> Architecture: [Storage (Mnemosyne)](../ARCHITECTURE.md#storage-mnemosyne) · [Authority and recovery](../ARCHITECTURE.md#authority-and-recovery)

`lina-core` owns placement across three stores ([ARCHITECTURE.md](../ARCHITECTURE.md#storage-mnemosyne)): the PostgreSQL database ([docs/store.md](../store.md)), the Forge, and the large-file store. Local `LINA_HOME` folders (`artifacts/`, `desk/inbox/`, `forge/`, `scratch/`, `tool-results/`, `work/`) are caches and staging only, never source of truth. The one exception is `large-files/`, which holds the built-in large-file store.

## Addresses at startup

`lina-core serve` reads the database address from its environment and the other two addresses from command-line flags. Moving a store changes its address. Pointers and run records stay the same.

| Store | Setting | What `serve` reports today if omitted |
| --- | --- | --- |
| PostgreSQL | `LINA_STORE_DSN` | `LINA_STORE_DSN must be set`. Startup stops. |
| Forge | `--forge <git url with {repo}>` | `no --forge: the files of runs stay staged and the Desk answers 502 forge_error`. Startup continues. |
| Large files | `--large-files <S3 endpoint>/<bucket>` | `no --large-files: large files are kept in <LINA_HOME>/large-files`. Startup continues with the built-in store. |

A core with no `--large-files` keeps large files on its own disk and needs no storage credentials. With S3 enabled, only the core holds the key. It reads `LINA_LARGE_FILES_KEY_ID` and `LINA_LARGE_FILES_SECRET` from the environment. A missing or empty required variable stops startup with `<name> must be set`. `--large-files-region` defaults to `us-east-1`.

The core signs path-style S3 URLs for nodes. If the app cannot reach the primary endpoint or needs HTTPS, set `--large-files-app <url>/<bucket>` to a reachable HTTPS address for the same store. The core signs the app's uploads and downloads for that address. Without the override it signs for the primary address.

The same pointer and size rules apply to both backends. The built-in store ignores `--large-files-app` and `--large-files-region`, because its addresses are paths on the core.

### Large-file threshold

`--large-files-threshold <bytes>` sets the largest file the core takes as it is. A larger file goes to the large-file store and Git holds its pointer. The default is `8388608` (8 MiB). The value is a whole number of bytes from `1048576` (1 MiB) to `14680064` (14 MiB), and any other value stops startup with a line that names it.

- **Upper bound.** A talk message carries its images and files in base64, at most 20 MiB together (`input::MAX_BYTES`). Base64 makes bytes a third longer, so a file of 15 MiB would fill that limit alone and leave no room for the `data:` prefix of a picture. Above 15 MiB, a file would be too long for a message and too small for the store. 14 MiB is the largest whole MiB that always fits.
- **Lower bound.** The core never reads the bytes of a stored file. The `open` tool, kit checks and the model's view of a picture work only on files below the threshold. 1 MiB stays above the result of a run (64 KiB), the content of an act (64 KiB) and a run's progress (128 KiB). A resume checkpoint does not follow the threshold: its journal has its own limit of 32 MiB.

The core publishes the value as `{"pointer_threshold": <bytes>}` at `GET /api/lina/large-files` for the app and Telegram, and at `GET /api/lina/node/large-files` for nodes. Each client reads it before an upload, and `lina-node` reads it again at each retry and once after the core refuses a file for its size, so a restart of the core with another value needs no restart of a client. A client takes 8 MiB from a core that has no such route. A client from before the setting always splits at 8 MiB, so upgrade nodes and `lina-telegram` before you change the value.

A new value applies to new uploads only. Files that are already saved stay as they are: a blob above a lowered threshold still reads as bytes, and a pointer below a raised one still reads from the store. A talk message that names a stored file by its sha256 and size is checked against the current value: after a raise, a stored file at or below the new threshold is refused with `400 invalid_file`, and the client has to send its bytes in the message instead.

## Current storage layout

- **Forge (`--forge <git url with {repo}>`).** The Forge is the Git repositories the core keeps and the pull requests it holds on them: one repository per Desk area, `inbox` (unsorted Desk intake), and `brain` (Brain markdown knowledge). `lina-core` runs it with `git` and the database and needs no other service. [Pointers and transfers](#pointers-and-transfers) says which files are Git blobs and which are pointers. Direct edits and restores on Desk and Brain are taken only from the owner's devices ([README.md](README.md#owner-client-gate)). A file's version is its git blob id: Desk and Brain reads return it as `ETag`, and a direct edit replaces a file only while it is still the version its writer read ([README.md](README.md)). Core code that writes one file for a person or a tool uses the same check (`Git::replace`, `Git::read_version` in `core/src/forge.rs`).
- **When a repository is made.** The core makes `inbox` with `git init --bare` as it starts, and a Desk area's repository on the first write into it (a save, a restore, a large file, or a run's files committed for a goal in that area). It does so only when `--forge` is on the core's own machine (a `file://` URL or an absolute path). On any other Forge a missing repository stays missing: the write answers `502 missing_repository`, naming the repository, and an administrator creates it on the Forge. A repository the Forge refuses to make answers the same. Reads never make a repository, and the Desk skips an area whose repository is absent. `brain` is optional. The core makes it, on its own machine only, for the first correction of an area page when the store has never indexed a Brain. To turn the Brain on before that, create it on the Forge. A Brain that the store has indexed and that is gone is not made again: a write to it fails with the same missing-repository error until you put the repository back, for example from a [backup](#lina-core-storage-backup). A Brain you put back by hand has the pages and lines again that you forgot since that backup, and LINA does not take them out. To forget them again mostly does nothing, because the store already has them as forgotten: delete the file, or the line in it, in the repository itself. Its Git history still keeps them. [`storage restore`](#lina-core-storage-restore) does repeat those forgets. To start over with an empty one instead, create it yourself with `git init --bare`.
- **Branches, pull requests, checks, and reviews (`core/src/forge/pulls.rs`).** A code task whose repository is an area repository of the Forge ends as a pull request. The node pushes the run's branch, `lina/<task id>`, or `lina/<task id>-<n>` for a run after the person took the task over ([goals.md](goals.md#a-runs-branch-on-the-persons-mac)), and reports the pushed commit when the run ends. A take-over cancels the run being checked, so no check or verdict of it lands while the person holds the branch. The core then opens the task's pull request from that branch into the task's base branch, or into the repository's default branch when the task names none. A branch has one pull request: a later run on the same branch moves its head, and a branch of another name opens another pull request and leaves the earlier one as it was. The core runs its check hooks on the pushed commit, in this order, and stops at the first that fails:
  - `pushed`: the branch on the Forge is at the commit the run reported.
  - `changes`: the commit holds at least one commit the base does not, and, for a task that names `paths`, changes no file outside them since it left the base. Renames are not detected, so a moved file is held to its old path and its new one.
  - `merges`: the commit merges into the base without a conflict.

  Each result is kept with the run, the full commit id it checked, and the commit the base was at (`goals.pull_request_checks`, `base_tip`), so no result is read for another run, another commit, or another base. A run that passes all three is `unverified` and waits for the goal session's verdict: the checks say the branch is there and merges, not that the task's done condition is met. A failed check rejects it with `required check red: <name>: <what is red>`, and the goal follows up as on any rejection by the core ([goals.md](goals.md#run-verification-resultmd)). The core keeps the checks even if the report is missing or says `blocked`. A failed exit takes precedence over the report. A clean exit with a missing or blocked report requires review. A missing or invalid commit ID creates no pull request. The [code run rules](goals.md#run-verification-resultmd) also set the deadline for recording a result. The checks read the repository in its own object format, so a SHA-1 and a SHA-256 repository are checked alike. These verdicts are the pull request's reviews: each names its run, the commit, who gave it (the core or an agent), and the reason. The core records a result only while the run still waits in `checking` on the commit it checked. A result worked out for a run that was stopped or ended again meanwhile is dropped whole. `goals.runs.pull_request` holds the path `/forge/pulls/<id>`, and `GET /api/lina/forge/pulls/{id}` and `GET /api/lina/forge/repos/{repo}/branches` read the pull request and a repository's branches ([goals.yaml](../../contracts/openapi/goals.yaml)). The core reads a task's branch and never writes to it. Code runs outside Forge areas and tasks that hand in files keep `pull_request` set to `null`. The core commits verified files itself.
- **How a node reaches an area repository (`core/src/forge/serving.rs`, lina#2084).** A code task names the repository by the area's name or by its Forge address. When `--forge` is on the core's own machine (a `file://` URL or an absolute path), the core serves the repository to the run's node over Git's smart HTTP protocol at `/api/lina/node/runs/{run}/repository` ([contract](../../contracts/openapi/platform-node.yaml)). The node uses its node token and the run's claim. It gets no Forge path and no Forge credential, and the brief names the repository by its area. The address names the run only: for each request the core finds the repository and the branch from the claim, so nothing a node sends can name another one.
  - A node reads the repository of a run while its claim holds the running run. An expired lease alone refuses neither a clone nor a push ([nodes.md](nodes.md)). Every other request answers `409 stale_claim`: another node, an earlier claim, an ended or cancelled run, a run that another one replaced.
    A fetch can also ask for a commit by its ID, and git's second protocol hands out any commit the repository holds, one on no branch included. Such a commit stays readable to the runs on that repository until git removes it. A fetch whose answer is already on its way when the claim ends goes on to its end.
  - A node pushes only after it started the run, and only the run's own branch, forward. The core judges a push by its first lines and refuses one that names another ref, a second ref or a deletion with `403 push_refused` before it keeps any of the pack. It reads one push of a run at a time (5 GiB at most), gives one up when nothing more of it comes for 60 seconds, and asks every 5 seconds whether the claim still holds the run. Then it asks whether runs hold the branch, and keeps the commit as the run's `pushing` ([goals.md](goals.md#a-runs-branch-on-the-persons-mac)).
  - Git takes the pack in a stand-in for the repository, the folder `lina-push` inside it. There it refuses a commit that does not follow the branch's tip, and a push that expected another tip. The node gets git's own refusal, and a refused push leaves nothing in the repository. The pack goes in and the branch moves in the transaction that asks for the claim a last time, so a run that ended moves nothing. The next push to the repository removes a stand-in that a stopped core left behind.
  - That last step holds the goals lock, for 16 seconds at most. After 10 seconds the core tells git to stop, which lets git remove its lock file, and kills it when it has not ended 2 seconds later. It waits at most 2 seconds for a killed git to end. Then it looks for at most 2 seconds whether the branch moved. If it did, the push went through. If not, the push fails and can be made again, and a pack that went in before stays in the repository. In rare cases the branch's lock file, `refs/heads/<branch>.lock` in the repository, stays: when git had to be killed, when it was stopped just as it made the file, or when the core itself stopped during the move. Pushes of that branch then fail until somebody removes the file.
  - A node can be told of an error although its branch moved: when the transaction fails after git moved the branch, or when the core could not see in time what a git it stopped had done.
  - The core takes one push at a time together with its own Forge writes, so a push and a [history rewrite](#recovery-and-forgetting-design) do not cross. Git has 120 seconds to take a pack. A git that takes longer is stopped with all it started, and killed when it has not ended 2 seconds later. Merges, commits and the Desk's writes wait for that and for the last step.

  A repository outside the Forge, and an area repository on a Forge that is not on the core's machine, is cloned from the address the task names with the node's own Git access.
- **Issue numbers (`core/src/goals/forge_issue.rs`, lina#1138).** A code task has one issue number in its area repository (`goals.forge_issues`), apart from its number in the goal. Its first pull request gives it one, or an owner device does earlier with `POST /api/lina/goals/items/{id}/forge-issue`, which also sets the issue's `milestone`, `labels` and `external_ref`. Retries, other branches and a change of agent keep the number, every pull request of the task names it as `issue`, and a number is never given out again. The task stays the only record of the work: `task.forge_issue` on the goals API reads the issue as `open` while the task is planned and lists as `relationships` the numbered tasks it comes after or replaces. `external_ref` links to earlier history elsewhere and its state there changes nothing here.
- **Merge gate (`core/src/forge/pulls.rs`).** The core merges a pull request into its base by itself, on the commit pass after a verdict approves a run (`accepted` by the goal's agent or `proven` by the core), and only when all of these hold:
  - Approval issues one ticket in `goals.forge_queue`. The core visits tickets in approval order. A newer attempt, a change to the task's criteria or policy, or a cancellation invalidates the ticket.
  - `goals.forge_decisions` keeps the reviewed revision and the four decisions. Automated review starts with the run verdict. An unresolved P0 or P1 blocks it. A finding marked `already_present` must name the same failure at the merge base (matching check failure output or matching quoted lines verified in both commits); without that proof it is marked `unsure` and stays unresolved, and dispositions never carry over from an earlier head by file and line. Linked issue checks the task, repository and current attempt. Dev green covers the local checks on the fetched base. External checks are tracked in #1701. Manifesto freeze requires an owner grant for every changed `docs/MANIFESTO*.md` and `docs/ARCHITECTURE*.md` path, including both sides of a rename, at this head and base tip.
  - When a branch passes the mechanical checks, the core also lists tests that existed on the merge base and were removed, skipped, or had expectations changed (`changed_tests` on `GET /api/lina/forge/pulls/{id}`, in the goal session digest, and in `review_of` briefs) with each location and the run's reason. New tests are omitted. The list is informational only: it opens no card, asks the person nothing, and does not assume a changed expectation is weaker.
  - An owner device can post the current findings and dispositions, replace the authorized paths or cancel a ticket at `POST /api/lina/forge/pulls/{id}/decision`. The pull request's `decisions` history keeps the full findings with locations alongside a short preview. A later submission for an old revision stays there. The core saves the planned merge commit before pushing and checks for that commit on restart, even if the base has advanced again.
  - That run has all three checks, each passed, all run against one recorded base tip. An empty list, a partial one, or checks kept before the core recorded base tips never count.
  - The same three checks pass again on that head against the base as it is now. A push to the branch after the checks fails `pushed`, and a base that moved into a conflict fails `merges`.

  The core writes a merge commit with the checked base and head as parents. A local Forge verifies the source head and moves the base from its checked tip in one Git ref transaction. A remote Forge requires atomic push support and checks both advertised tips, but Git omits an unchanged source from the update, so a source push after advertisement can still race publication. If the base moved meanwhile, nothing changes and the next pass checks the new tip. `goals.pull_request_merges` keeps one row for each approved head: the base tip it was checked against and either `merged`, the base's tip that holds it, or `refused`, the failed check in the core's words (`required check red: merges: conflicts with main`). A refused head stays out of the base and is checked again once the base moves. A base that already holds the head, as after a restart between the move and its record, is recorded as merged without a second merge. `GET /api/lina/forge/pulls/{id}` lists these rows as `merges`.
- **Repository checks.** Put `forge-checks.json` at the root of the target branch. The core reads the policy from the target tip. Without this file the three mechanical checks still apply.

  ```json
  {"checks":[
    {"name":"lint","platform":"linux-x64","command":"make lint","fast":true},
    {"name":"tests","platform":"linux-x64","command":"sh verify.sh"},
    {"name":"apple","platform":"macos","command":"make apple","github_app":"github-actions"}
  ]}
  ```

  Names must be unique. Fast checks and `tests` run on the pushed head. Every check must pass on the candidate merge tree in ticket order. `goals.forge_jobs` binds each result to the run, head, stage, target tip and tree. A preemption or expired lease returns the job to the queue. A second attempt after failure only classifies it. A pass on that attempt records both logs, opens a flaky-check to-do and still blocks the merge.

  The `tests` command runs in the repository root. Have the test wrapper preserve the test runner's exit code and print `LINA_TEST_COUNTS <passed> <failed>` as its final line, with totals across all suites. For example, `LINA_TEST_COUNTS 42 0` reports 42 passes. The check detail records both counts. A nonzero exit, any failed test, zero tests or missing totals blocks the merge. The core keeps the last 16 KiB of each check's output. The node masks secrets before that cut and the core masks again before it stores the log. The line with the totals stays as printed. When using the GitHub fallback for `tests`, the check output summary must end with the same totals.

  The core can reuse a passing node result for `tests` on the same run and head when the merge produces the tested Git tree and the target's `forge-checks.json` is unchanged. A changed tree or policy requires a new check. A favorable review cannot override a failed test.

  A Linux container node (`linux-x64` or `linux-arm64`) offers one idle slot after agent work. Its configured image needs Git, `sh`, `timeout` and the build tools. Each job gets a fresh network-isolated container with the tree and a 90-second command limit. Only a local Forge push authorized for the run or an owner hand-back qualifies. A label, author or check name cannot grant a slot.

  For an unavailable platform or outside head, `github_app` selects the producer on a configured public GitHub mirror. The core reads the head when its tree matches. Otherwise make the exact candidate available on the mirror under `lina-checks-<tree id>`; with `--forge-ci` the core does, and reads the commit it asked to have checked. One matching completed, successful check run must identify that commit. Missing, ambiguous or unreadable evidence leaves the platform waiting on the card.
- **Copy to an outside Git host (`core/src/forge/sync.rs`).** Off by default. `--forge-sync <outside git url with {repo}>` with `--forge-sync-repos <a,b>` turns it on for the named repositories only, and `serve` stops at start when one is given without the other, without `--forge`, or without `{repo}` in the address. With neither, `serve` says `no --forge-sync: the Forge is copied to no outside host`. A host that asks for a sign-in gets the one in `LINA_FORGE_SYNC_SIGN_IN` ([Sign-in to a Git host](#sign-in-to-a-git-host)), and the core logs only its own words about a copy that failed. Every 10 seconds, apart from the commit pass, the core pushes the branches of a named repository that moved since its last copy, and the tags `--forge-sync-refs` names, annotated tags as they are. The Forge never imports outside branches. The push is never forced, so a branch the outside host moved by itself, or a tag that is another one there, stays as it is there. The core does not make the outside repository. The outside repository must use the same object format as the Forge's, because git copies nothing between a SHA-1 and a SHA-256 repository. A copy that fails as a whole (the host is not reached) is logged once for each cause, in the core's own words, and tried again after five minutes.
  - **Which refs.** `--forge-sync-refs` takes a comma-separated list of `refs/heads/` and `refs/tags/` names, each with at most one `*`. `<ref>` is copied under its own name, `<ref>:<outside ref>` under another, and `^<ref>` stays inside whatever else names it. For example, `refs/heads/*,^refs/heads/lina/*,refs/tags/v*:refs/lina/tags/v*` leaves out the workers' branches and copies the release tags. Without the flag every branch is copied, the workers' `lina/` branches too, and no tag, and `serve` says so at start. A tag copied under `refs/tags/` starts the outside workflows that listen for it: in this repository a `v*` tag starts a release. The form in the example is safe, because a push under `refs/lina/tags/` starts none. A copied ref brings its whole history: a tag on a commit of a branch that is left out publishes that commit.
  - **Deleted branches.** This is on for every `--forge-sync`, with no setting of its own. A branch deleted in the Forge is deleted outside only when the copy made it there and it is still at the commit the copy last pushed; the deletion names that commit, so the outside host refuses it if the branch has moved. A branch the outside host already had, one it moved, and every branch copied before the core kept this record stay. The outside host's default branch stays: the core reads which one it is just before it deletes, and deletes nothing in that pass when the host does not say. Git cannot tell which other branches are protected, so there the host has to refuse the deletion; the branch then stays and the copy goes on. `serve` logs each deletion with the repository, the branch and its full commit id, so that `git push <outside> <commit>:refs/heads/<branch>` from a clone that has the commit puts it back. Tags are never deleted, nor is a branch the list no longer names. When the Forge's repository has no branch left, nothing is deleted. **Before you start `serve` on a Forge restored from an older backup, turn `--forge-sync` off:** each branch the backup lacks looks deleted, so its outside copy, perhaps the only one left, would be deleted. Bring those branches back from the outside host first.
  - **One ref at a time.** A ref the outside host refuses is logged once with its name and the reason, and holds back no other. It is tried again when the Forge moves it, or together with the other refused refs once every ref had its turn and at most five more minutes have passed. A restart of the core tries it sooner; after a copy that failed as a whole it waits until the repository is tried again. When the host refuses a whole push for one ref in it, or hangs up, answers an HTTP error or takes longer than two minutes over it, the core halves the push until that ref is alone. When a push ends without an answer for some of its refs, the core lists the outside refs again: a ref that arrived counts as copied, and the others are halved. If the list fails too, the host is down and the whole repository waits five minutes. A commit that arrives only after its push was given up is recorded once the core sees it. The core deletes a branch only when it can tell that it made the branch and that nobody else moved it, so one whose answer was lost may stay outside after the Forge deletes it; delete it there by hand. One pass gives up after 12 pushes of branches and tags without an answer, and after 12 of deletions, or after 24 minutes of pushing for each of the two, answered or not. So it lasts at most 48 minutes besides the listings, and the other copied repositories and the requests for outside checks wait that long too, while commits and merges in the Forge go on. After a pass that gave up, only the refs refused so far rest: the next pass does not wait five minutes and takes new branches and the refs that had no turn yet. In each pass, branches, tags and deletions that were refused before go last. `goals.forge_sync_refs` keeps the last pushed commit of each ref and `refused`, why it was not taken.
- **Outside checks of a merge candidate (`core/src/forge/ci.rs`).** `--forge-ci <repo>=<workflow file>,...` has GitHub check the merge candidates of repositories that `--forge-sync` copies to github.com. It needs `--forge-sync-refs`, so no internal branch goes outside unnamed, and `LINA_FORGE_CI_TOKEN`, a token that may start workflows and read their runs. The workflow must accept `workflow_dispatch`. The core asks once for each approved candidate with a required check that no node can run and that names a `github_app`. No outside result counts for a check without one, so a candidate with only such checks is not published, and `detail` says why.
  - **What is published.** One branch, `lina-checks-<tree id>`, or `lina-checks-<tree id>-<n>` when that name is taken by another candidate or attempt with the same tree. Its commit merges the approved head into the target, so its first parent is the target's tip and a comparison with `HEAD^1` covers every commit of the head. Nothing else of the run goes with it. **The whole history of the approved head is published with that commit: the message, the author's name and the email address of every commit in it can be read on the outside host.** The core does not squash or rewrite them. The target branch must be among the copied refs. The core sends the request only once every tag the list names is outside and the provider shows the branch at the full commit id. The core does not delete these branches.
  - **Tags without a release.** GitHub starts the workflows that listen for a tag when one is pushed. `refs/tags/v*:refs/lina/tags/v*` copies release tags to a place that starts none, and the checks can fetch them from there, as this repository's `ci.yml` does.
  - **One request, one run.** `goals.forge_ci_requests` keeps each attempt before it is sent. An attempt whose answer is lost is `sending` and is never sent again: the core asks the provider for `workflow_dispatch` runs of that workflow, on the attempt's own branch, at the candidate's commit. Exactly one makes it `attached`; none or several leave it `sending`, with the reason in `detail`. The core stops asking after a day. A refused request, or one that never reached the provider, started nothing and is sent again. A run on another commit makes the attempt `failed`. `lina-core forge recheck <run-id>` asks again on purpose, as a new attempt with a branch, a commit and a run of its own. While the newest attempt is still `recorded`, the command records no other and says why that one waits.
  - **What it decides.** Nothing. The row ties `request_id`, run, repository, workflow, commit, attempt, provider run and provider attempt together for whoever reads the results (lina#1137). The merge gate still needs each required check's own successful result on the candidate's exact tree. Only the newest attempt's result counts: after a recheck, a check that still waits is not passed by an earlier attempt, even while the new one is not `attached` or has `failed`. No command takes a recheck back. A recheck that was never sent blocks the merge until a core that serves with `--forge-ci` sends it, once what `detail` names is out of the way, and its result passes, or until the target moves and a new candidate takes its place. A check that passed before the recheck stays passed.
- **Large-file store.** The object key is the SHA-256 of the bytes. Desk, runs, and talk share one bucket. Brain uses a second bucket so forgetting a Brain file cannot remove an identical Desk file. On S3 the buckets are `<bucket>` and `<bucket>-brain`. In the built-in store they are the folders `LINA_HOME/large-files/files/` and `LINA_HOME/large-files/brain/`, with one file per hash. A third folder, `partial/`, holds the bytes of an upload until the core has checked them. [Pointers and transfers](#pointers-and-transfers) use the same hash across stores.
- **Staging and caches.** `LINA_HOME/artifacts/` caps at 4 GiB (`507 staging_full`). A staged file is compared with its SHA-256 on each read: one that changed is not committed, not handed to a run or a check, and answers `500 changed_artifact`. `lina-core storage check` looks only whether the file is there. The core clears temporary `forge/` clones on startup. The daily sweep (`core/src/removal.rs`) prunes rejected staging files after 7 days and `scratch/`, `tool-results/`, and `work/` after 30 days. An hourly sweep (`ENGINE_SESSIONS_EVERY`) removes each [session file](engine.md#process-isolation-and-lina-entry) under `engine/sessions/` at the first check a day or more after its last write (`ENGINE_SESSIONS_FOR`), so a file stays at most 25 hours. Both log each removal. The [local folder list](README.md#storage) also covers the Desk and status caches and the separate [retention settings for undo copies](permissions.md#decision-rows) (30 days and 20 GiB by default).
- **A commit that fails (`core/src/forge.rs`).** The commit pass leaves the run's files staged and tries again on the next pass. Each failed pass is kept in `goals.commit_failures`, so it can be read after the log has rolled: a run's rows in order, passes in a row with one cause in one row (`passes`, `first_at`, `last_at`), a changed cause in the next row, and `saved_at` on the last row once a later commit saved the files. `cause` is the core's own words (`git push: no space left on device`, `git push: push refused`, `git clone: timed out`); what git printed, which can name a URL with its sign-in, goes to standard error alone. On the third failed pass in a row the goal's agent gets one `desk_failing` notice naming the work and the cause, and the commit that saves the files marks that notice read. A goal's end is not told while a commit is owed ([goals.md](goals.md)).

### Undo a Desk file deletion

On an owner device, select the deletion commit from `/desk/history`. Send its `repo`, `path`, and `commit` to `POST /desk/restore` with `If-None-Match: *`. For a regular file deleted in a single-parent commit, the Forge restores the previous blob and its executable bit in a new commit. The path history shows both the deletion and the revert. Other files keep their current versions. If the file has changed since the deletion, even if deleted again, the request returns `412 stale` and names the path. This operation uses no local snapshot and does not apply to Brain history.

## Pointers and transfers

Size alone determines placement on a new upload. Desk, run and talk uploads through the core are each limited to the [large-file threshold](#large-file-threshold), 8 MiB by default. Larger files up to 5 GiB use signed transfers. The core refuses larger uploads with `413 too_large`. The database records the hash and byte count. Git stores a LINA pointer because the core already verifies objects and issues URLs without a Git LFS server or client filters.

For example, 9,000,000 zero bytes produce this Git blob.

```text
lina-large-file 1
sha256 177ffe9ef4bc54e6880afccabfbdb0273a15b89c0e663eabeeb8e9cda211f21f
size 9000000
```

Each line ends in LF, including the last. The digest has 64 lowercase hex digits. The size is unsigned decimal bytes without leading zeros. Only the core writes this format. It rejects a literal pointer submitted as file content.

A core released before the built-in store took files of up to 64 MiB into Git when it had no `--large-files`. Those blobs and their commit IDs stay intact. Reads recognize pointers by the exact format, regardless of the current threshold. An old 12 MiB blob still reads as bytes. Restoring that version copies the blob into a new commit. Uploading a new 12 MiB version writes a pointer and leaves the old commit readable.

### External transfers

1. The caller sends the hash and size to the core. If the object is missing, `202` supplies a signed `PUT` URL, required headers, and expiry. Signed `PUT` and `GET` URLs last one hour.
2. The caller uploads directly to S3 with `x-amz-checksum-sha256` and repeats the request to the core. For an existing object the caller skips the upload.
3. The core checks `Content-Length` and the SHA-256 checksum with `HEAD` and `x-amz-checksum-mode: ENABLED`. Only a match allows the reference. The core never downloads the payload to verify it.

### Built-in transfers

The caller makes the same two requests as for an external store. Only the address differs.

1. The caller sends the hash and size to the core. If the object is missing, `202` supplies a signed `PUT` address, an empty header list, and the expiry.
2. The address is a path on the core: `/api/lina/large-files/<files|brain>/<sha256>?expires=<unix seconds>&size=<bytes>&signature=<hex>`. The caller sends the bytes to that path on the core that it already uses, then repeats the first request. `lina-node` and `lina-telegram` follow a path only when it starts with `/api/lina/large-files/`. They treat any other address as a full URL.
3. The core streams the body into `partial/` and computes the SHA-256 as the bytes arrive. Only a body with the signed size and hash is renamed into its bucket. The core syncs the file and the folders that name it to disk before it answers `204`, and again before it records a reference to an object it already holds, so an acknowledged upload and a recorded reference survive a power loss. Any other body gets `422 hash_mismatch`. A connection that drops leaves no object. In both cases the core removes the partial bytes, and the same address accepts a retry until it expires.
4. A reference requires the object under its hash with the requested size. Because the store keeps only bytes that the core hashed, the core does not read the object again.

A download address has the same shape, with `type=<media type>` in place of `size`. The core answers a `GET` with the bytes and that media type, and it answers one `Range: bytes=` request with `206`. The response carries `X-Content-Type-Options: nosniff` and `Content-Security-Policy: sandbox`, so a browser that opens the address runs nothing from the file.

The signature is an HMAC-SHA-256 over its [domain string](crypto.md#domain-strings), the method, the bucket, the hash, and the rest of the query. It is the only credential. The paths sit outside the session-token and node-token checks, and a client sends no core token to them or to an external store. The core answers `403 address_refused` to an address that it did not sign for that request, such as a `GET` address used for a `PUT`, or a changed bucket, hash, size, type, or expiry. It answers `403 address_expired` after one hour. The core creates the signing key at each start and stores it nowhere, so an address from before a restart is refused. The caller asks again for a new address.

At each start the core empties `partial/`. `LINA_HOME` must be on persistent storage for the objects to survive a restart.

### Transfer paths

Paths below are relative to `/api/lina/node` for nodes and `/api/lina` for the app.

| Caller | Upload result | Download |
| --- | --- | --- |
| [Node](../../contracts/openapi/platform-node.yaml) | `POST /runs/{run}/large-artifacts/{name}` returns `204` for a recorded artifact under the current claim. | `GET /large-files/{sha256}` returns a signed URL and expiry for the files bucket. |
| [App](../../contracts/openapi/goals.yaml) | `POST /desk/large-file` checks the file version and returns `200` with the commit. | `GET /desk/file` and `GET /runs/{run}/artifacts/{name}` return `application/vnd.lina.large-file+json` with `sha256`, `size`, `url`, and `expires_at`. |

[Talk](../../contracts/openapi/talk.yaml) uses `POST /talk/files` (`202` then `204`, or `204` on reuse). The core checks the object again on message admission and protects it until the row commits. `native.input.parts` holds the name, media type, size, and hash. The message queues for a new turn. The model sees only the name, media type, and size.

### Run ownership and cleanup

The node hands in files to the core. Only the core commits [verified run results](goals.md), including their pointers. A [node](nodes.md) can reuse its task clone and fetched files within `--disk` (50 GiB by default). It drops the oldest unused downloads first, then the oldest idle task folders. Active tasks and their linked files stay in use.

A disconnected node can finish locally and submit when it reconnects during the hold. The core [recovers the run](nodes.md#long-runs-and-stops) once more than `--hold` seconds (default 1,800) have passed since both the last poll and lease expiry. If the node keeps polling but omits the claim, the wait after lease expiry is the longer of `--hold` and the time from claim to lease expiry, capped at 12 hours.

In either case, the old run shows `lost` in its history after reassignment. The core rejects late uploads and results with `409 stale_claim` and sends `stop` on the next poll that includes the old claim. Only the replacement run can supply the result.

The daily sweep protects reachable Forge pointers, pending runs, and message pointers from `talk.stored_files()`. If only rejected or cancelled runs refer to an object, deletion waits seven days after both the last modification and the last such run's end. An abandoned upload with no references becomes eligible seven days after its last modification. Incomplete reference lists block deletion in the affected bucket. Incomplete Forge scans also block staging cleanup.

## Large inputs for node work

This section is the target design, except [Until originals move](#until-originals-move), which applies until then. The size limit, chunked transfer, input cache and measurements are tracked in [#2128](https://github.com/lina-system/lina/issues/2128). Today one file is limited to 5 GiB. [Where a step runs](machines.md#where-a-step-runs) decides which machine does the work.

### Read path and input cache

One canonical store managed by the core holds the versioned originals. A node never mounts the original share. It reads a pinned version through a signed URL in one of two ways.

- **Stream** for one sequential pass.
- **Stage** for repeated or random access: copy the version into the input cache and check its hash before use.

The input cache is a [declared cache](machines.md#fixed-host-disposable-work) with a path, a size cap and least-recently-used eviction. An input larger than the cap is never cached. Losing the cache loses no data.

Measure before choosing the default between the two and the limit on concurrent media runs:

- sustained read and write between the store and each node, separately, together, and with all nodes contending;
- seek latency;
- the peak bitrate of the source multiplied by the processing speed.

On 2.5 GbE, moving 50 GB one way takes at least 160 seconds.

### Output commits and conflicts

- A node writes each attempt to a new path. It never overwrites an original or an earlier attempt.
- Only the core commits an output. It verifies the output against the expected version and the current claim.
- A stale claim is rejected.
- The first commit that matches the expected version wins. A later one stays as a candidate for the owner.

### Backup unit

The store, its commits and the database pointers form one recovery point and are backed up together, as [Recovery and forgetting](#recovery-and-forgetting-design) describes. Node caches are not backed up.

### Until originals move

While an original exists only on the owner's computer:

1. Keep it where it is.
2. Run the work locally, or copy only the chosen inputs to a folder for that run and check their size and hash.
3. Return outputs as new files.
4. Delete the node's copy after the output is confirmed.

### Acceptance checks

- Two outputs for the same expected version: the first commit wins, and the second stays as a candidate.
- An output from a stale claim is rejected.
- An interrupted transfer resumes, or fails without leaving a partial input that a run can read.
- A restore succeeds with every node cache empty.

## Reads from another address

The core owns writes. A future read can use a database replica or Forge mirror. A reference identifies a row, repository and commit, or bucket and hash independently of the endpoint. If a replica lacks a requested version, the core must check the primary before reporting it missing. Verification and cleanup require authoritative reads. This design adds no replica or mirror.

## Sign-in to a Git host

`--forge` of `serve`, `storage backup` and `storage check`, and `--forge-sync` of `serve`, may name a host that asks for a sign-in. Give it as `<user>:<password>`, not percent-encoded, in `LINA_FORGE_SIGN_IN` for `--forge` and in `LINA_FORGE_SYNC_SIGN_IN` for `--forge-sync`. It counts for `http` and `https` addresses and takes the place of one in the address. A folder of this machine takes none, so the variable may stay set when you check a local copy. Over `ssh`, sign in with a key. In the server's `env` file, quote a value with a backslash, a quote or a space as systemd asks.

git gets the address without the password, and the sign-in through its environment for the host of the address only (`core/src/forge/sign_in.rs`). A backup the core starts gets it the same way. So it is in no argument, log or error text, and not in the clones a backup makes. A backup adds no sign-in of its own, but the set holds the installation's `env` file, its service unit and the database as they are, with any key or sign-in in them. So keep the backup folder as closed as the `env` file.

A password in the address still works, but it stays in the command's own arguments, where every local user can read it, and the command says so. It has to be percent-encoded: an address with an `@` after its host is refused, because a `/`, `?` or `#` in a password reads as the start of the path. Write an `@` of the path as `%40`. A user name without a password is refused too, because some hosts take a token there.

Because git gets the plain address, the core user's own git settings apply to it: an entry for the host in `~/.netrc` is used before the configured sign-in, and a `url.<base>.insteadOf` rewrites the address.

## Recovery and forgetting design

**Server settings.** `backup.target` (an absolute folder on the server or a mounted disk), `backup.schedule` (`daily` or `weekly`) and `backup.keep_days` in `public.settings` say where, how often and for how long the core backs itself up ([decision](https://github.com/lina-system/lina/issues/587#issuecomment-7643965571)). A new install has no target, so it takes no backup. With a target the defaults are daily and 30 days. Set them with [`storage schedule`](#lina-core-storage-schedule) or `PATCH /api/lina/settings`.

The core (`core/src/application/upkeep/backup.rs`) looks once a minute and runs `lina-core storage backup` when one is due. A failed backup is tried again after an hour. A failure, or no good backup within twice the interval, opens one to-do that names the last good backup and the cause. The next good backup closes it. A new target that fails gets its own to-do in place of the old one. A good backup that lacks a file the store names, or a repository the last set had, opens another to-do, once for each new loss, because the earlier sets that still hold it end after 30 days. It takes the place of the one before and names everything that is still lost, up to 50, the new ones first.

The core does not write into the target by itself when the folder has none of the earlier backups, as when its disk is not mounted, or when another copy of this server, such as the one it was restored from, wrote there last. The to-do says which, and a new one takes its place when the cause changes. A backup you run by hand with `LINA_HOME` set opens the folder again. A folder that does not answer within 20 seconds, as when a network disk has gone away, counts as a failed backup, and the rest of the core goes on. A backup that is still running after one interval counts as failed too. The to-do goes to the person's agent, so a server where `person set --lina-agent` never ran gets none.

A recovery point is one backup set: the dump, the Forge bundles, the built-in large-file store, the installation files and the uploads no commit holds yet. With `--large-files` the objects stay in the external store, so keep a daily whole-store snapshot of it for 30 days and record its name with the set. Off-site copies are outside this design.

External storage needs only per-key permissions. The design works without object versioning, object lock, tags, or bucket policies. Lifecycle rules can expire objects and abort incomplete multipart uploads. Never expire live objects by age alone.

[`storage restore`](#lina-core-storage-restore) puts one set into a clean cluster and folder and opens the store last, after its contents are checked and the withdrawals made since the backup are applied.

**Withdrawals.** A backup cannot know what the person forgot, excluded, left out or revoked after it was taken. `withdrawals.json` beside the sets holds what a restore needs to repeat those requests: ids, digests, the names and paths of forgotten pages, the names of the details LINA was told not to keep and when each was excluded or released, the keys of rooms and digests that name the messages and tool results a forgotten line, or a line of a forgotten page, came from, the ids of lines that a forgotten line had taken the place of, the names of tool servers taken off an agent's list, the newest spending allowance of each service and the newest limits, the names of the messengers, mailbox and calendar that are read, each with a digest of its account, and the accept modes, never the text of anything or a token. The restore ends those lines again if the backup still has them as current. The restored server reads a messenger's messages since the backup again, and the conversations and tool results that were unread at the backup. It learns nothing at all from a message or tool result that a forgotten line, or a line of a forgotten page, came from, so other facts in it are not learned either. An earlier message counts too if its line on the same page had the same words or the same topic and had already given way to a later one. The learning review writes no line from such a result, but keeps its finding. From any other message that was sent before you forgot a page, also one that arrived late, it writes nothing on that page. It knows the page by its name there: if such a message is read as being about another name, such as a full name in place of a first name, the fact is learned under that name. Revoked means paired devices and passkeys with their push addresses, Desk allowances, tool servers, sign-ins to tool servers that you ended, approvals, writes outside a task's folder that you allowed on a card, removed [nodes](nodes.md#removing-a-node-or-replacing-its-token) and node tokens that a renewal replaced. An approval or an allowed write that was used after the backup counts as revoked, so the restored server asks again before it repeats the act. One you gave again after you took it back stays in force if the backup has it, but one given just while the core writes the list can be listed as ended: then the restored server asks you once more. Of an ended sign-in the list keeps the id of its grant and a counter that each sign-in raises, so a later sign-in that the backup has stays. The restored server is signed out of the others, and you sign in again there. Only its owner can read it, and only its owner can open the `.withdrawals.lock` beside it. A lock file that is there already keeps the rights it has: close it with `chmod 600`. The core updates it within seconds of a change while a target is set, within about a minute for an ended sign-in, and each backup with `LINA_HOME` updates it before it starts and after it ends. A backup without `LINA_HOME` does not write it. A target that is away at that moment gets them at the next look. A restore needs the file: without it, or with another installation's, it stops. The list has format `1`, and format `2` once it holds an exclusion or a release of one, so a program that does not know exclusions refuses it instead of passing over them.

Forgetting removes the database references and the file's reachable Brain history (#95). The rewrite also replaces the message of every commit that touched the file, and of every tag on such a commit, because it can name the file; other messages stay as they were. A rewritten commit or tag loses its signature, the last one if a tag has several; one that a tag carries in its header, for a second hash format, stays and no longer fits. Names of branches and tags stay, and so does a message made by hand that names the file in a commit that did not touch it. Refs outside `refs/heads` and `refs/tags`, which the core does not make in the Brain, are not rewritten and keep the old history. The same holds for a tag made by hand directly on a folder or a file instead of a commit: it keeps what it holds. Text that a tag made by hand carries in its header, before the blank line, stays too. The core must record the affected bucket and hashes before removing the references. It checks for remaining references in that bucket while protecting concurrent reuse. It keeps shared objects and immediately deletes each unreferenced object, skipping the seven-day wait. If enumeration or deletion fails, the request stays pending for retry. An already absent object needs no further deletion.

The same 30-day deadline covers the forgotten file in database dumps, Brain bundles, built-in backups, and external snapshots. Count from forgetting, with no extra cleanup interval. Keep these copies out of longer retention tiers. For that window, retain only the identifiers needed to replay deletions outside the set being restored. Reapply deletions since the snapshot before reopening reads.

## Implementation dependencies

The table lists technical prerequisites. Large-file deletion needs a separate implementation.

| Work | Depends on |
| --- | --- |
| External transfer APIs, the built-in store and its signed streaming paths, the configurable size threshold, node cache and hold, and the check after a restore | Already in place. [Core storage settings](README.md#storage) and [node files](nodes.md) describe the current configuration. |
| Desk file browsing and uploads in the app (#36, #37) | Existing Desk API and version checks. External transfers can use these today. |
| Forget large-file objects and expire backup copies | Reference removal in #95 for live objects, and retention in #587 for backups. Verify the same deadline on both backends. |

## `lina-core storage backup`

```sh
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>] [--store-container <name>]
                         [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                         [--record <name>]
```

Uses `LINA_STORE_OWNER_DSN` (`PGPASSWORD` via env, never argv) to write `<folder>/<UTC date>.partial/` atomically before renaming to `<UTC date>`:
1. `db.dump` (`pg_dump` custom format) written before Git bundles so commits match rows. With `--store-container <name>`
   the dump is taken by `docker exec <name> pg_dump` over the container's own socket, for a store that runs in Docker
   on a machine with no PostgreSQL tools ([install.md](../operations/install.md#upgrade)). Without the flag and with no `pg_dump`
   on `PATH`, the backup stops and names the flag.
2. `<repo>.bundle` for every ref in each Desk area repo, `inbox`, and `brain`. A missing `inbox` or repository of a current goal's area
   fails the backup. Any other repository that the last set with a `manifest.json` had and that is gone is printed as
   `lost`, and the backup goes on. A `brain` that was never there is not mentioned.
3. With `LINA_HOME` set, `files/`: the installation and the person's files of `LINA_HOME` (`env` included), the default agent's `assets/` and Markdown files directly in `LINA_HOME`, `artifacts/` and the built-in large-file store. A file the previous set already holds is a
   hard link, once its copy there was read and is still good. A top folder or a large-file bucket that is a link to
   another disk is copied as what it leads to. Another link that leads out of these folders stays a link, and the
   backup names it, as does a Markdown file there that is a link to nothing readable. A folder in `LINA_HOME` that you gave
   an agent with `--workdir` is not in the set: `storage backup` names it, a scheduled backup does not, so copy it yourself.
   Without `LINA_HOME` the backup says that it holds the database and the repositories only.
4. `manifest.json`, last: the size and SHA-256 of every payload, every table's row count and digest, the refs of each
   repository, every role, membership with its options, grant and row-level security rule, and the settings of the roles and the database.

The dump, the counts and the reference check read one database snapshot, so a running core can be backed up. If a file the
snapshot names went away during the copy, the set is taken again, three times at most. What the store names and nothing
holds is printed as `lost`, tab, and the reference, as is `repository`, tab, and the name of a repository that is gone. The
backup still exits `0`.

A set replaces an earlier one of the same day only once it is whole and on the disk. The earlier one is
`<UTC date>.lina-replaced` for that moment, and `list` and `restore` find it there if the backup stops.

An earlier set of the same day stays when the new one lacks something it has: the `manifest.json`, a repository, an
installation file or one of the person's, or a file the store names that was not lost before. This compares names, not
contents, so a file or a repository that is still there but was changed for the worse, or that you made again empty, does
not count. The earlier set stays as `<UTC date>.1`, the next one as `.2`, and the backup prints that name and exits `0`.
That happens also when you removed the file on purpose. Restore the set with that name in place of the date. It goes when a later set of that day has all of this
again, and otherwise after the same days as every set.

Only one backup runs in a folder at a time: the command locks the folder, and a second one stops with `another backup is running`. The lock ends with its process. On a filesystem that cannot lock a folder, the command warns and continues without it. With `LINA_HOME` set it still needs a lock on a file there, for `withdrawals.json`: without one, two writers could lose a withdrawal from the list, so on a filesystem with no locks at all that backup fails. A scheduled backup that is refused because you run one by hand counts as failed and is tried again after an hour. When a second backup of the same day replaces the first, the earlier one is kept as `<UTC date>.lina-replaced` until the new one is in place and written to the disk, as far as the filesystem allows that. If the command is cut off in between, the next run puts the earlier one back.

Only the user who runs the command can open the day's folder, also when others can open `<folder>`: a dump holds the whole store without its row security. This needs a disk with Unix permissions. Use a folder that only you can write, because an account that can write there can read or replace a backup while it is made, and run commands as you. Backups made before lina#2602 keep the permissions they had. Close them with `chmod -R go-rwx <folder>/20??-??-??*`, which also follows a link with such a name.

After a successful backup, the [command](../../core/src/cli/storage_backup.rs) removes leftover `*.partial` folders and backup folders older than `--keep` (default `30` days). Even with a longer `--keep`, it prunes `db.dump` and `brain.bundle` after `30` days. The same 30 days end `files/` and `manifest.json`. This cleanup runs when the command runs. It sees only its own folder: the install command removes the [backups it took before upgrades](../operations/install.md#upgrade) when it runs.

Run by hand or by a timer of your own, the command stores its result under the name `--record` gives, `main` without it ([stored results](#stored-results)). Give each backup folder a name of its own, or a good backup in one closes the alert of the other. A backup the core starts by its [schedule](#lina-core-storage-schedule) stores none here: `public.backup_runs` keeps it, and the core tells you of a failure by a to-do, so one failure is told once. A backup made by an upgrade (`deploy/server/install.sh`) stores no result here either, so it neither opens nor closes an alert of backups you run yourself.

## `lina-core storage schedule`

```sh
lina-core storage schedule [off | <folder> [--every daily|weekly] [--keep <days>]]
```

Uses `LINA_STORE_DSN`. Without arguments it prints the schedule in one line. `off` removes the target. A server whose store
runs in Docker also needs `--store-container <name>` among the flags of `lina-core serve`.

## `lina-core storage list`

`lina-core storage list <folder>` prints one line for each set, by its day or by the name it was kept under: whether the set is whole, how many files or repositories were already lost, what it holds and when it was taken. It compares sizes and reads no contents.

## `lina-core storage withdrawals`

`lina-core storage withdrawals <folder>` updates `withdrawals.json` from the running store (`LINA_STORE_OWNER_DSN`) and the
sign-ins in its `LINA_HOME`. It needs both set, and says so when one
is not. Run it before you give up a store that still answers and has no schedule.

A backup by a newer `lina-core` of a store that is not migrated yet does not update the list. In a folder without a list,
a restore refuses that set until you migrate the store and run this command, or accept that the list is missing (below).

## `lina-core storage reapply`

`lina-core storage reapply <folder>` applies `withdrawals.json` to the database `LINA_STORE_OWNER_DSN` names, all of it or
nothing. It is for a dump that was put back in the place of the store it came from, with the files and repositories left as
they were: the [restore script of an upgrade](../operations/install.md#upgrade) calls it before it starts the server. The
Brain repository keeps what was written since, also a page with the name of a forgotten one. Before it applies the list, it
closes the connections you had approved that were not saved yet at the backup, so the server does not make them. The command
refuses a missing or unreadable list, a list of a newer format, another installation's list, and a store whose migrations are not this
`lina-core`'s.

## `lina-core storage restore`

```sh
lina-core storage restore <folder> <date> --forge <git url with {repo}> [--store-container <name>]
                          [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                          [--missing-withdrawals accept]
```

Uses `LINA_STORE_OWNER_DSN`, `LINA_STORE_DSN` and `LINA_HOME` of the new installation. `--forge` must name a folder of this
machine. It refuses a store that is at work (turns or runs in progress, or a running core) or holds data, a `LINA_HOME` or a
repository that is already there, and a set with a missing or damaged payload or a path that leads out of its place. Then it:

1. makes the roles the cluster lacks, the app role with the password of `LINA_STORE_DSN`, and restores the dump into
   `<database>_restoring`, a name no reader opens, with the database's grants and the settings of the roles and the database;
2. compares every table's row count and digest, and every grant, rule and role membership with its options, with the
   manifest (a set of an earlier version holds no options, and the restore says so);
3. restores the repositories and files beside their places and compares refs and SHA-256 sums;
4. applies pending migrations and the withdrawals made since the backup, to the database, the Brain repository and the
   files of the sign-ins to tool servers;
5. checks every reference as `storage check` does;
6. gives the files and repositories their names, waits until they are on the disk, and renames the database last.

Without `withdrawals.json` beside it a set is refused, because nobody could tell what was withdrawn after the backup. If the
file and the old store are both gone, `--missing-withdrawals accept` opens the set all the same. **What you made LINA forget,
left out or revoked after that backup may then be back**, and the restore says so: forget it, leave it out or
revoke it again. If you told LINA after that backup not to keep a detail, it may keep it. If you told it that it may keep a
detail again, it may still refuse. Tell it again. The flag does nothing
when the file is there. A damaged file or one of another installation still stops the restore; only after you move it
away does the flag apply. The gap stays for every set from before the loss, but a list that the restored store writes later
does not name it: a second restore of such a set then gives no warning. A set from before stores had an id opens without the flag and prints the same warning.

`pg_restore` reads no dump of a newer `pg_dump`, so restore with the tools that took the dump, or newer ones: pass
`--store-container` when the backup had it.

A restore that stops half way has opened nothing. Run the same command again: it removes what the stopped one made and starts
over. It takes a place in `LINA_HOME` or among the repositories only at the end, and only one that is still free. What a
new server wrote there meanwhile stays, and the restore then refuses the folder. The restore knows its own files and folders
by their inode and time of birth, so a file or folder that took the place of one of them stays too. What is written into one
of them goes with it. On a disk that keeps no time of birth the restore leaves all it had put in place and refuses the
folder: empty it by hand.

Run one restore at a time for one `LINA_HOME`. A second one into the same cluster waits up to 5 seconds for
the first to end and is refused if it still runs, but nothing holds back one into another cluster: it can remove the files of
the first just before the first opens its store.

References that had nothing behind them at backup time are printed and do not stop it. A new one does.

The restored server keeps the backup schedule, but writes into the folder of the original only after you run
`storage backup` into it once. Do that when the original is gone. For a recovery drill, choose another folder.

A tool server you took off an agent's list after the backup is off it in the restored store, unless you had put it back on
later. The definitions and keys in `mcp.json` are files of the backup: an entry you deleted since is there again, and an agent
that still lists the name can use it, so delete it again. A connection you had approved that was not saved yet at the backup is
not made: ask for it again.

A node you removed after the backup is removed in the restored store. A node whose token you replaced after the backup is
still listed but not joined, also when it had joined again with the new token, because the backup does not know that token.
Run `lina-core node renew <name>` and join it again. A node that first joined after the backup is not in the restored store:
invite it. The runs that a removed or replaced node had in progress at the backup are queued again.

Settings are those of the day of the backup: what you changed after it is not in the restored store. The restore ends with
this list of settings to look at again:

- **Spending allowances and limits.** One you lowered or ended stays lowered, if `withdrawals.json` knows it. One you raised
  is as low as before. What was spent after the backup is not counted, so there is room again that was already used. A single
  call you approved before the backup that ran after it can run once more without a question.
- **Nodes with `--os-only`.** One you restricted with `lina-core node set` takes other work again.
- **Tool servers in `mcp.json`.** An entry you deleted is there again with its keys.
- **Messenger, mail and calendar reading by the server.** One you switched off stays off, if `withdrawals.json` knows it. One
  you switched on is off again, and one whose account or vault item you changed is switched off, so that the earlier account
  is not read. LINA Helper on a Mac follows its own settings.
- **Outside messages and agents.** If you set an accept mode back from `auto`, it stays back, if `withdrawals.json` knows it.
  One you raised is as low as before. A message from another agent that was already waiting for its turn at the backup still
  runs.
- **Routines and goals.** A routine you switched off or removed is on again, and a goal you stopped goes on.
  A [standing duty](goals.md#standing-duties) you paused, changed or ended is as it was at the backup.
- **Notices.** Those you switched off, or a browser you unsubscribed, are back. If a backup you ran yourself had failed and the set
  is from the good one after it, the alert of that failure is open again: run one by hand under the same `--record` name.
  An alert of a [refused sign-in](channels.md#refused-sign-ins) that was open at the backup is open again too. If the restore
  leaves that reader off, no good pass closes the alert: read its notice, or switch the reader on again and lift its hold.
- **World and each agent's self refiner.** One you switched off is on again. With World on, agents can form new World events,
  moods and first messages until you switch it off, and a first message that was waiting at the backup can still go out.

If `withdrawals.json` does not hold the reading and the accept modes, the restore says so: switch them off again. Do that also
after you put a dump back by hand, before you change any other setting: the list follows the newest settings.
A newer `lina-core` that migrates such a store can write settings too, and then the list no longer knows the later ones.

What you only said goes back too. If you told LINA after the backup not to use an item of the vault any more, the restored
server does not know it: say it again. The same holds for a capture source you switched off, a feed item you took back,
what you chose for the feed (follows, exclusions, joined or split cards and other feedback), an edit of the machine roster, turning on the passkey check for approvals, and putting a question on hold, which can then go
ahead on its recommendation.

A passkey you removed stays removed, and one you added after the backup is not in the restored store. If the passkey check
is on and none is left, no approval can be given: the restore says so, and `lina-core passkey off` turns the check off.

The restored server is not held: routines and notices that came due since the backup can run again when it starts (#587).
So can what was waiting for its turn in a chat at the backup, also if it ran or you stopped it since: a message from another
agent, the report of an ended goal, a question that went ahead on its recommendation, a due dated check, the result of
background work, and a message of yours that waited for a model limit to reset.

A habit ([pages.md](pages.md#habits-from-repeated-corrections-memoryhabits)) that you ended after the backup applies again until you object to it once more.

## `lina-core storage check`

```sh
lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                        [--large-files-region <name>] [--snapshot <name> | --record <name>]
```

Compares the database, the Forge and the large files, after a restore or at any time, and changes none of them. Without `--record` it writes nothing to the store. With `--record <name>` it stores [its result](#stored-results). It uses `LINA_STORE_DSN`, `LINA_HOME` (clones repos temporarily under `LINA_HOME/forge/`), and S3 credentials when `--large-files` is set. Without `--large-files` the check lists the built-in store's folders under `LINA_HOME/large-files/` and writes nothing there. Prints tab-separated UTC RFC 3339 sections: `snapshot`, `db`, `head` per repo, `rows whose commit the forge lacks`, `pointers whose object the store lacks`, `pull request commits the forge's history lacks`, and `objects no pointer names`. A pointer in a talk message counts like a Forge pointer: it is listed (as `talk` and the sha256, never the message or its agent) when the store lacks its object, and its object is not listed as unnamed. A store that cannot answer `talk.stored_files()` fails the check with no result. The pull request section lists, as repository and full commit id, each commit that passed a pull request's `pushed` check and is in no ref's history of that repository now. A branch that was merged and then deleted lists nothing. A branch deleted before it was merged reads the same as a commit lost in a restore, so the section is listed only and does not change the exit status. Exits `0` only when the first two anomaly sections are empty (`1` otherwise).

## Stored results

`public.storage_results` keeps the last result of each backup you run yourself and each recorded check by name: when it was last good, when it last failed and why (`dump_failed`, `bundle_failed`, `folder_failed` or `set_failed` for a backup, `lost` or `unfinished` for a check). A name has at most 64 lower-case letters, digits and hyphens, so no path or address is stored. Wrong arguments are no result, nor is a backup that is refused because another one runs in the folder: only its exit code shows it. A backup counts as good once its set is complete, also when removing the set it replaced or sets past their days, or updating the withdrawals, fails after it; the command still ends with that error. Only a numbered set of the same day that cannot be removed makes it `folder_failed`, although the new set is whole. If the store cannot take the result, the command says so and still ends as the backup or the check did.

The first failure after a good result is one incident: a notice from the person's LINA agent and one [`risk` alert](goals.md#outgoing-notifications-and-pacing), stored with the result. Further failures add nothing. The next good result of the same name closes it. A good backup the core started, or one made by an upgrade, does not: after a failed backup by hand, run one by hand again, because until then later failures by hand give no new alert. `lost` means that the check listed a row or a pointer with nothing behind it. A check that could not reach the Forge or the large files is `unfinished`: it shows no loss and no recovery, so it neither opens nor closes an incident.

Nothing in a store tells reliably whether it is a restored copy. A restore keeps the database's name and rows, and a copied volume keeps its identifiers too. So the check never guesses: leave `--record` out when you check a copy. The command refuses it together with `--snapshot`.
