//! The pull request the core opens for the branch a code run pushed (lina#649), the checks it runs against the pushed
//! head, and the merge of an approved head into the base. The checks say the branch is there and merges, not that the
//! task is done: a red one rejects the run, and a run they pass waits for the goal session's verdict. Only an approved
//! head whose checks are green is merged, and only onto a base the checks ran against at that moment.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::{Branches, Forge, ForgeError, Git, ScratchDir, git, line};
use crate::goals::drive::shared_or;
use crate::goals::verify::code;
use crate::goals::{self, Checked, CodeRun, MergeReady, Merged, Opened, RunCheck, RunId};
use crate::store::{Store, StoreError};

mod external;
mod required;
mod tests_diff;

pub(super) use required::settled_outside;

/// The commits the checks look at, fetched from the forge into one scratch repository.
struct Work {
    dir: PathBuf,
    base: String,
    head: String,
    /// The task's paths, which every file the branch changes must be under; any file when empty.
    paths: Vec<String>,
}

const BASE_REF: &str = "refs/lina/base";
const BRANCH_REF: &str = "refs/lina/branch";

pub(crate) struct ReviewDiff {
    pub diff: Vec<u8>,
    pub changed_tests: Vec<goals::ChangedTest>,
}

pub(crate) async fn review_diff(
    forge: &Git,
    diff: &goals::run_after::Diff,
) -> Result<ReviewDiff, ForgeError> {
    let scratch = ScratchDir::new(&forge.scratch).await?;
    let listed = forge.branches(&diff.repo).await?;
    let dir = listed.scratch_repository(&scratch.0).await?;
    let url = forge.url(&diff.repo);
    git(
        &dir,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &url,
            &diff.base,
            &diff.head,
        ],
    )
    .await?;
    let bytes = git(
        &dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            &diff.base,
            &diff.head,
            "--",
        ],
    )
    .await?;
    let changed_tests =
        changed_tests_between(&dir, &diff.base, &diff.head, diff.result.as_deref()).await;
    Ok(ReviewDiff {
        diff: bytes,
        changed_tests,
    })
}

const MAX_TEST_BLOB_BYTES: usize = 2 * 1024 * 1024;

async fn read_blob(dir: &Path, commit: &str, path: &str) -> Option<String> {
    let spec = format!("{commit}:{path}");
    let bytes = git(dir, &["cat-file", "blob", &spec]).await.ok()?;
    if bytes.len() > MAX_TEST_BLOB_BYTES || bytes.contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn changed_tests_between(
    dir: &Path,
    base_ref: &str,
    head: &str,
    run_result: Option<&str>,
) -> Vec<goals::ChangedTest> {
    let Ok(since) = line(dir, &["merge-base", base_ref, head]).await else {
        return Vec::new();
    };
    let Ok(raw) = git(
        dir,
        &["diff", "--no-renames", "--name-status", "-z", &since, head],
    )
    .await
    else {
        return Vec::new();
    };
    let mut parts = raw.split(|&b| b == 0).filter(|p| !p.is_empty());
    let mut items = Vec::new();
    while let (Some(status), Some(path_bytes)) = (parts.next(), parts.next()) {
        let status = String::from_utf8_lossy(status);
        if status.starts_with('A') {
            continue;
        }
        let path = String::from_utf8_lossy(path_bytes);
        if !tests_diff::is_test_source(&path) {
            continue;
        }
        let Some(base_text) = read_blob(dir, &since, &path).await else {
            continue;
        };
        let head_text = if status.starts_with('D') {
            String::new()
        } else {
            let Some(text) = read_blob(dir, head, &path).await else {
                continue;
            };
            text
        };
        items.extend(tests_diff::diff_file(
            &path, &base_text, &head_text, run_result,
        ));
    }
    items
}

fn normalized_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

fn contains_lines(file: &str, needle: &[&str]) -> bool {
    if needle.is_empty() {
        return false;
    }
    let haystack = normalized_lines(file);
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn location_path(location: &str) -> Option<&str> {
    let trimmed = location.trim();
    let without_anchor = trimmed.split('#').next().unwrap_or(trimmed);
    let mut path = without_anchor;
    while let Some((prefix, suffix)) = path.rsplit_once(':') {
        if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            path = prefix;
        } else {
            break;
        }
    }
    if path.is_empty() || path.starts_with('/') || path.split('/').any(|part| part == "..") {
        return None;
    }
    Some(path)
}

async fn evidence_holds(
    dir: &Path,
    merge_base: &str,
    head: &str,
    location: &str,
    evidence: &goals::BaseEvidence,
) -> bool {
    if merge_base == head {
        return false;
    }
    match evidence {
        goals::BaseEvidence::Check {
            merge_base: eb,
            head: eh,
            check,
            base_failure,
            head_failure,
        } => {
            goals::branch::commit(eb)
                && goals::branch::commit(eh)
                && eb == merge_base
                && eh == head
                && !check.trim().is_empty()
                && {
                    let base_norm = normalized_lines(base_failure);
                    !base_norm.is_empty() && base_norm == normalized_lines(head_failure)
                }
        }
        goals::BaseEvidence::Quote {
            merge_base: eb,
            head: eh,
            base_lines,
            head_lines,
        } => {
            if !goals::branch::commit(eb)
                || !goals::branch::commit(eh)
                || eb != merge_base
                || eh != head
            {
                return false;
            }
            let base_norm = normalized_lines(base_lines);
            if base_norm.is_empty() || base_norm != normalized_lines(head_lines) {
                return false;
            }
            let Some(path) = location_path(location) else {
                return false;
            };
            let (Some(base_file), Some(head_file)) = (
                read_blob(dir, merge_base, path).await,
                read_blob(dir, head, path).await,
            ) else {
                return false;
            };
            contains_lines(&base_file, &base_norm) && contains_lines(&head_file, &base_norm)
        }
    }
}

async fn fetch_merge_base(
    forge: &Git,
    repo: &str,
    base: &str,
    head: &str,
) -> Result<(ScratchDir, PathBuf, Option<String>), ForgeError> {
    let scratch = ScratchDir::new(&forge.scratch).await?;
    let listed = forge.branches(repo).await?;
    let dir = listed.scratch_repository(&scratch.0).await?;
    let url = forge.url(repo);
    let (base_fetch, base_ref) = if goals::branch::commit(base) {
        (base.to_owned(), base.to_owned())
    } else {
        (
            format!("+refs/heads/{base}:{BASE_REF}"),
            BASE_REF.to_owned(),
        )
    };
    git(
        &dir,
        &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--",
            &url,
            &base_fetch,
            head,
        ],
    )
    .await?;
    let merge_base = line(&dir, &["merge-base", &base_ref, head]).await.ok();
    Ok((scratch, dir, merge_base))
}

/// Checks each finding marked `already_present` against the real merge base on the Forge.
/// Any finding without matching check failure or quoted lines present at both commits is
/// marked `unsure` and kept unresolved.
pub(crate) async fn verify_base_evidence(
    forge: Option<&Git>,
    repo: &str,
    base: &str,
    head: &str,
    findings: &mut [goals::ForgeFinding],
) {
    if !findings.iter().any(|f| f.already_present == Some(true)) {
        return;
    }
    let Some(forge) = forge else {
        for f in findings.iter_mut() {
            f.mark_unverified();
        }
        return;
    };
    let Ok((_scratch, dir, merge_base)) = fetch_merge_base(forge, repo, base, head).await else {
        for f in findings.iter_mut() {
            f.mark_unverified();
        }
        return;
    };
    for f in findings.iter_mut() {
        if f.already_present != Some(true) {
            f.mark_unverified();
            continue;
        }
        let valid = match (&f.base_evidence, merge_base.as_deref()) {
            (Some(evidence), Some(mb)) => {
                evidence_holds(&dir, mb, head, &f.location, evidence).await
            }
            _ => false,
        };
        f.set_base_verdict(valid);
    }
}

/// The checks of a pushed head, in the order they run. The first red one ends the run: a later check that cannot run
/// is not recorded.
#[derive(Clone, Copy)]
enum Hook {
    Pushed,
    Changes,
    Merges,
}

impl Hook {
    const ALL: [Hook; 3] = [Hook::Pushed, Hook::Changes, Hook::Merges];

    fn name(self) -> &'static str {
        match self {
            Hook::Pushed => "pushed",
            Hook::Changes => "changes",
            Hook::Merges => "merges",
        }
    }

    async fn run(self, work: &Work, branch: &str) -> Result<Checked, ForgeError> {
        let red = match self {
            Hook::Pushed => pushed(work, branch).await,
            Hook::Changes => changes(work).await,
            Hook::Merges => merges(work).await.map(|merged| merged.err()),
        }?;
        Ok(Checked {
            name: self.name().to_owned(),
            passed: red.is_none(),
            detail: red,
        })
    }
}

async fn commit_at(dir: &Path, reference: &str) -> Option<String> {
    let commit = format!("{reference}^{{commit}}");
    line(dir, &["rev-parse", "--quiet", "--verify", &commit])
        .await
        .ok()
}

/// What is red about the branch, in the core's words, or `None` when it is green.
async fn pushed(work: &Work, branch: &str) -> Result<Option<String>, ForgeError> {
    Ok(match commit_at(&work.dir, BRANCH_REF).await {
        None => Some(format!("the Forge has no branch {branch}")),
        Some(at) if at != work.head => Some(format!(
            "the branch is at {at}, the run reported {}",
            work.head
        )),
        Some(_) => None,
    })
}

async fn changes(work: &Work) -> Result<Option<String>, ForgeError> {
    if commit_at(&work.dir, BASE_REF).await.is_none() {
        return Ok(Some(format!("the Forge has no branch {}", work.base)));
    }
    let range = format!("{BASE_REF}..{}", work.head);
    let added = line(&work.dir, &["rev-list", "--count", &range]).await?;
    if added == "0" {
        return Ok(Some(format!("the branch adds no commit to {}", work.base)));
    }
    if work.paths.is_empty() {
        return Ok(None);
    }
    // The branch's own changes are those since it left the base; a branch that shares no commit with the base
    // changes every file that differs from it.
    let since = match line(&work.dir, &["merge-base", BASE_REF, &work.head]).await {
        Ok(fork) => fork,
        Err(ForgeError::Git(_, stderr)) if stderr.is_empty() => BASE_REF.to_owned(),
        Err(error) => return Err(error),
    };
    // Without rename detection a moved file is listed under its old path and its new one, so a move is held to both.
    let diff = [
        "diff",
        "--no-renames",
        "--name-only",
        "-z",
        &since,
        &work.head,
    ];
    let listed = git(&work.dir, &diff).await?;
    let outside: Vec<String> = listed
        .split(|&b| b == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .filter(|path| !within(path, &work.paths))
        .collect();
    Ok((!outside.is_empty()).then(|| {
        format!(
            "the branch changes files outside the task's paths: {}",
            outside.join(", ")
        )
    }))
}

/// Whether `path` is one of `paths` or lies in a folder of them.
fn within(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|allowed| {
        let allowed = allowed.trim_end_matches('/');
        path == allowed
            || path
                .strip_prefix(allowed)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The tree of the head merged into the base, or what is red about the merge.
async fn merges(work: &Work) -> Result<Result<String, String>, ForgeError> {
    // Branches that share no commit are judged like any other merge, not left without a verdict.
    let merge = [
        "merge-tree",
        "--write-tree",
        "--allow-unrelated-histories",
        BASE_REF,
        &work.head,
    ];
    match line(&work.dir, &merge).await {
        Ok(tree) => Ok(Ok(tree)),
        // A merge with conflicts exits 1 and says so on standard output, so its standard error is empty.
        Err(ForgeError::Git(_, stderr)) if stderr.is_empty() => {
            Ok(Err(format!("conflicts with {}", work.base)))
        }
        Err(error) => Err(error),
    }
}

/// Fetches the base and the branch, whichever the forge holds, into a scratch repository that lives as long as the
/// returned folder.
async fn fetched(
    forge: &Git,
    repo: &str,
    listed: &Branches,
    branch: &str,
    base: &str,
    head: &str,
    paths: &[String],
) -> Result<(ScratchDir, Work), ForgeError> {
    let scratch = ScratchDir::new(&forge.scratch).await?;
    let dir = listed.scratch_repository(&scratch.0).await?;
    let held = |name: &str| listed.tips.iter().any(|(held, _)| held == name);
    let specs: Vec<String> = [(base, BASE_REF), (branch, BRANCH_REF)]
        .into_iter()
        .filter(|(name, _)| held(name))
        .map(|(name, reference)| format!("+refs/heads/{name}:{reference}"))
        .collect();
    if !specs.is_empty() {
        let url = forge.url(repo);
        let mut fetch = vec!["fetch", "--quiet", "--no-tags", "--", &url];
        fetch.extend(specs.iter().map(String::as_str));
        git(&dir, &fetch).await?;
    }
    let work = Work {
        dir,
        base: base.to_owned(),
        head: head.to_owned(),
        paths: paths.to_vec(),
    };
    Ok((scratch, work))
}

/// Runs the checks in order. Returns them with the name of the red one, if any.
async fn hooks(
    work: &Work,
    branch: &str,
) -> Result<(Vec<Checked>, Option<&'static str>), ForgeError> {
    let mut checks = Vec::new();
    for hook in Hook::ALL {
        let checked = hook.run(work, branch).await?;
        let red = !checked.passed;
        checks.push(checked);
        if red {
            return Ok((checks, Some(hook.name())));
        }
    }
    Ok((checks, None))
}

#[derive(Debug, thiserror::Error)]
enum Unsettled {
    #[error("waiting for required checks")]
    Waiting,
    #[error(transparent)]
    Forge(#[from] ForgeError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the task names no base branch and the repository has no default branch")]
    NoBase,
}

async fn settle(store: &Store, forge: &Git, run: &CodeRun, repo: &str) -> Result<(), Unsettled> {
    let branch = &run.branch;
    let listed = forge.branches(repo).await?;
    let base = run
        .base
        .clone()
        .or_else(|| listed.default.clone())
        .ok_or(Unsettled::NoBase)?;
    // The checks run whatever the run reported, so a run that waits for a verdict has them to be judged by.
    let (_scratch, work) =
        fetched(forge, repo, &listed, branch, &base, &run.head, &run.paths).await?;
    let base_tip = commit_at(&work.dir, BASE_REF).await;
    let opened = Opened {
        repo,
        branch,
        base: &base,
        base_tip: base_tip.as_deref(),
    };
    let (mut checks, red) = hooks(&work, branch).await?;
    // The cause says what is red, so the goal session and the next run read it without opening the pull request.
    let red = red.map(
        |name| match checks.last().and_then(|c| c.detail.as_deref()) {
            Some(detail) => format!("{name}: {detail}"),
            None => name.to_owned(),
        },
    );
    let mut red = red;
    if red.is_none()
        && let Some(tip) = base_tip.as_deref()
    {
        let tree = line(&work.dir, &["rev-parse", &format!("{}^{{tree}}", run.head)]).await?;
        let target = required::Target {
            run: run.run,
            tip,
            tree: &tree,
            candidate: false,
            repo,
        };
        match target.check(store, forge, &work).await? {
            required::ResultSet::Pending => {
                store
                    .shared(async |tx| goals::pending_pull(tx, run, opened).await)
                    .await?;
                return Ok(());
            }
            required::ResultSet::Failed(reason) => {
                checks.push(Checked {
                    name: "push checks".into(),
                    passed: false,
                    detail: Some(reason.clone()),
                });
                red = Some(reason);
            }
            required::ResultSet::Green => (),
        }
    }
    if red.is_none() && base_tip.is_some() {
        let changed =
            changed_tests_between(&work.dir, BASE_REF, &run.head, run.result.as_deref()).await;
        if !changed.is_empty() {
            checks.push(Checked {
                name: goals::CHANGED_TESTS_CHECK.to_owned(),
                passed: true,
                detail: Some(serde_json::to_string(&changed).expect("changed tests serialize")),
            });
        }
    }
    let found = code::checked_branch(run, red.as_deref());
    store
        .shared(async |tx| {
            goals::pull_request_record(tx, run.run, &run.head, opened, &checks, found.as_check())
                .await
        })
        .await?;
    Ok(())
}

/// The base's tip that every check of the approved run ran against, when they are green: each check passed, none is
/// missing, and all ran against one recorded base tip. An empty list, a partial one, or checks kept before the Forge
/// recorded the base are never green.
fn green_on(checks: &[RunCheck]) -> Option<&str> {
    let tip = checks.first()?.base_tip.as_deref()?;
    let bound = checks
        .iter()
        .all(|c| c.passed && c.base_tip.as_deref() == Some(tip));
    let complete = Hook::ALL
        .iter()
        .all(|hook| checks.iter().any(|c| c.name == hook.name()));
    (bound && complete).then_some(tip)
}

async fn is_ancestor(dir: &Path, commit: &str, of: &str) -> Result<bool, ForgeError> {
    match git(dir, &["merge-base", "--is-ancestor", commit, of]).await {
        Ok(_) => Ok(true),
        Err(ForgeError::Git(_, stderr)) if stderr.is_empty() => Ok(false),
        Err(error) => Err(error),
    }
}

async fn publish(
    forge: &Git,
    ready: &MergeReady,
    work: &Work,
    base_tip: &str,
    commit: &str,
) -> Result<(), ForgeError> {
    let base = format!("refs/heads/{}", ready.base);
    let source = format!("refs/heads/{}", ready.branch);
    if let Some(folder) = forge.local_folder(&ready.repo) {
        // Transfer objects without publishing a ref. Git omits up-to-date refs from a push,
        // so only a transaction on the Forge can lock the unchanged source with the base.
        let dir = Path::new(&folder);
        let scratch = std::path::absolute(&work.dir)?;
        git(
            dir,
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                &scratch.to_string_lossy(),
                commit,
            ],
        )
        .await?;
        let transaction = format!(
            "verify {source}\0{}\0update {base}\0{commit}\0{base_tip}\0",
            ready.head
        );
        super::git_in(
            dir,
            &["update-ref", "--stdin", "-z"],
            Some(transaction.as_bytes()),
            &[],
        )
        .await?;
    } else {
        // A remote can reject a stale source at advertisement time, but an unchanged
        // source is not sent to receive-pack and cannot be locked through this protocol.
        git(
            &work.dir,
            &[
                "push",
                "--quiet",
                "--atomic",
                &format!("--force-with-lease={base}:{base_tip}"),
                &format!("--force-with-lease={source}:{}", ready.head),
                "--",
                &forge.url(&ready.repo),
                &format!("{commit}:{base}"),
                &format!("{}:{source}", ready.head),
            ],
        )
        .await?;
    }
    Ok(())
}

/// Merges an approved head into the base as it is now, or says why not. The checks run again on the current base, so
/// a pass for an earlier base or an earlier head never merges, and the base moves only from the tip they ran on.
async fn merged(
    store: &Store,
    forge: &Git,
    ready: &MergeReady,
    listed: &Branches,
    base_tip: &str,
) -> Result<Option<Merged>, Unsettled> {
    let (_scratch, work) = fetched(
        forge,
        &ready.repo,
        listed,
        &ready.branch,
        &ready.base,
        &ready.head,
        &ready.paths,
    )
    .await?;
    if commit_at(&work.dir, BASE_REF).await.as_deref() != Some(base_tip) {
        return Ok(None);
    }
    // Reconcile before consulting mutable policy. A later push may already have advanced the base.
    if let Some((original, candidate)) = &ready.prepared
        && commit_at(&work.dir, candidate).await.is_some()
        && is_ancestor(&work.dir, candidate, BASE_REF).await?
    {
        store
            .shared(async |tx| {
                goals::merge_record(tx, ready, original, &Merged::Into(candidate.clone())).await
            })
            .await?;
        return Ok(None);
    }
    if is_ancestor(&work.dir, &ready.head, BASE_REF).await? {
        return Ok(Some(Merged::Into(base_tip.to_owned())));
    }
    // A prepared ticket stays visible for reconciliation even after cancellation.
    // Once the receipt path has been checked, never recreate jobs for a stale ticket.
    let (_, linked, _) = store
        .shared(async |tx| goals::merge_gate(tx, ready, base_tip, &[]).await)
        .await?;
    if !linked {
        return Ok(None);
    }
    let (checks, red) = hooks(&work, &ready.branch).await?;
    if let Some(name) = red {
        let detail = checks.last().and_then(|c| c.detail.as_deref());
        return Ok(Some(Merged::Refused(format!(
            "required check red: {name}: {}",
            detail.unwrap_or_default()
        ))));
    }
    let tree = match merges(&work).await? {
        Ok(tree) => tree,
        Err(red) => {
            return Ok(Some(Merged::Refused(format!(
                "required check red: merges: {red}"
            ))));
        }
    };
    let target = required::Target {
        run: ready.run,
        tip: base_tip,
        tree: &tree,
        candidate: true,
        repo: &ready.repo,
    };
    match target.check(store, forge, &work).await? {
        required::ResultSet::Pending => return Err(Unsettled::Waiting),
        required::ResultSet::Failed(reason) => {
            return Ok(Some(Merged::Refused(format!(
                "required check red: {reason}"
            ))));
        }
        required::ResultSet::Green => (),
    }
    // Check the destination independently of the candidate's hooks. External CI
    // observations for this exact tip are tracked separately (lina#1701).
    git(
        &work.dir,
        &["fsck", "--connectivity-only", "--no-dangling", base_tip],
    )
    .await?;
    // Compare the actual candidate tree with the fetched target. Disabling rename detection
    // includes both a protected source and a protected destination.
    let diff = git(
        &work.dir,
        &["diff", "--no-renames", "--name-only", "-z", base_tip, &tree],
    )
    .await?;
    let protected: Vec<String> = diff
        .split(|b| *b == 0)
        .map(String::from_utf8_lossy)
        .filter(|p| {
            (p.starts_with("docs/MANIFESTO") || p.starts_with("docs/ARCHITECTURE"))
                && p.ends_with(".md")
        })
        .map(|p| p.into_owned())
        .collect();
    let message = format!("Merge branch '{}' into {}", ready.branch, ready.base);
    let commit = line(
        &work.dir,
        &[
            "commit-tree",
            &tree,
            "-p",
            base_tip,
            "-p",
            &ready.head,
            "-m",
            &message,
        ],
    )
    .await?;
    if !store
        .shared(async |tx| goals::prepare_merge(tx, ready, base_tip, &protected, &commit).await)
        .await?
    {
        return Ok(None);
    }
    // Persist the intent first, then serialize the final decision and publication with goal edits.
    store
        .shared(async |tx| {
            if !goals::still_current(tx, ready, base_tip, &protected, &commit).await? {
                return Ok(Ok(None));
            }
            if let Err(error) = publish(forge, ready, &work, base_tip, &commit).await {
                return Ok(Err(Unsettled::Forge(error)));
            }
            goals::merge_record(tx, ready, base_tip, &Merged::Into(commit)).await?;
            Ok(Ok(None))
        })
        .await?
}

async fn merge(store: &Store, forge: &Git, ready: &MergeReady) -> Result<(), Unsettled> {
    if green_on(&ready.checks).is_none()
        || forge
            .area_named(&ready.task_repo, std::slice::from_ref(&ready.repo))
            .is_none()
    {
        return Ok(());
    }
    let _writes = forge.lock().await;
    let listed = forge.branches(&ready.repo).await?;
    let Some(base_tip) = listed
        .tips
        .iter()
        .find(|(name, _)| *name == ready.base)
        .map(|(_, tip)| tip.clone())
    else {
        return Ok(());
    };
    if ready.refused_on.as_deref() == Some(base_tip.as_str()) {
        return Ok(());
    }
    let Some(outcome) = merged(store, forge, ready, &listed, &base_tip).await? else {
        return Ok(());
    };
    store
        .shared(async |tx| goals::merge_record(tx, ready, &base_tip, &outcome).await)
        .await?;
    Ok(())
}

/// Says a failure of `run` once for each cause, and forgets it once the run's step succeeds.
fn report(
    failed: &mut HashMap<RunId, String>,
    run: RunId,
    what: &str,
    result: Result<(), Unsettled>,
) {
    match result {
        Ok(()) => {
            failed.remove(&run);
        }
        Err(error) => {
            let said = error.to_string();
            if failed.get(&run) != Some(&said) {
                eprintln!("lina-core: run {}: {what}: {said}", run.0);
                failed.insert(run, said);
            }
        }
    }
}

/// Opens a pull request for each ended code run on a repository of the forge that is an area's, and ends the run's
/// check by what it reported and the checks of its head; then merges each approved head that waits for it. A run of
/// any other repository stays as it is. A failure is no verdict: nothing is recorded and the next pass tries again,
/// and `failed` keeps what each run's last pass said so a message is told once.
pub async fn drive(store: &Store, forge: &Git, failed: &mut HashMap<RunId, String>) {
    let (runs, ready, areas) = shared_or(store, async |tx| {
        super::jobs::discard_abandoned(tx).await?;
        // The last node for a platform may never poll again. Release its
        // expired claim before deciding whether the mirror can supply a pass.
        tx.execute(
            "UPDATE goals.forge_jobs SET status='waiting',node_id=NULL,claim=NULL,deadline=NULL
            WHERE status='running' AND deadline<now()",
            &[],
        )
        .await?;
        Ok((
            goals::code_checking(tx).await?,
            goals::merge_ready(tx).await?,
            goals::area_repos(tx).await?,
        ))
    })
    .await;
    failed
        .retain(|run, _| runs.iter().any(|r| r.run == *run) || ready.iter().any(|m| m.run == *run));
    for run in &runs {
        let Some(repo) = forge.area_named(&run.repo, &areas) else {
            continue;
        };
        let settled = settle(store, forge, run, &repo).await;
        report(failed, run.run, "its pull request", settled);
    }
    let mut waiting = std::collections::HashSet::new();
    for ready in ready.iter().filter(|m| areas.contains(&m.repo)) {
        let key = (&ready.repo, &ready.base);
        if waiting.contains(&key) {
            continue;
        }
        let done = merge(store, forge, ready).await;
        if done.is_err() {
            waiting.insert(key);
        }
        if matches!(done, Err(Unsettled::Waiting)) {
            continue;
        }
        report(failed, ready.run, "merging its pull request", done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn check(name: &str, passed: bool, base_tip: Option<&str>) -> RunCheck {
        RunCheck {
            run: RunId(Uuid::nil()),
            name: name.to_owned(),
            head: "h".into(),
            passed,
            detail: None,
            at: 0,
            base_tip: base_tip.map(str::to_owned),
        }
    }

    #[test]
    fn a_path_is_within_a_named_file_or_folder_and_not_beside_it() {
        let paths = ["src/".to_owned(), "docs/guide.md".to_owned()];
        for path in ["src/a.rs", "src/deep/b.rs", "docs/guide.md"] {
            assert!(within(path, &paths), "{path}");
        }
        for path in ["srcs/a.rs", "docs/guide.md.bak", "docs", "a.txt"] {
            assert!(!within(path, &paths), "{path}");
        }
    }

    #[test]
    fn only_every_check_passed_on_one_recorded_base_is_green() {
        let all = |passed: [bool; 3], tips: [Option<&str>; 3]| -> Vec<RunCheck> {
            Hook::ALL
                .iter()
                .zip(passed.into_iter().zip(tips))
                .map(|(hook, (passed, tip))| check(hook.name(), passed, tip))
                .collect()
        };
        let on = Some("b");
        assert_eq!(green_on(&all([true; 3], [on; 3])), Some("b"));
        assert_eq!(green_on(&[]), None, "no check is never green");
        assert_eq!(
            green_on(&all([true; 3], [on; 3])[..2]),
            None,
            "a partial list"
        );
        assert_eq!(green_on(&all([true, true, false], [on; 3])), None);
        assert_eq!(
            green_on(&all([true; 3], [None; 3])),
            None,
            "kept before base tips"
        );
        assert_eq!(
            green_on(&all([true; 3], [on, on, Some("c")])),
            None,
            "checks of two bases"
        );
    }

    #[tokio::test]
    async fn review_diff_includes_changed_tests_and_omits_new_tests() {
        use std::process::Command;

        let root =
            std::env::temp_dir().join(format!("lina-review-diff-{}", Uuid::new_v4().simple()));
        let forge_dir = root.join("forge");
        let work = root.join("work");
        std::fs::create_dir_all(&forge_dir).unwrap();
        let run_git = |dir: &Path, args: &[&str]| -> String {
            let out = Command::new("git")
                .current_dir(dir)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        run_git(
            &forge_dir,
            &[
                "init",
                "--quiet",
                "--bare",
                "--initial-branch=main",
                "repo.git",
            ],
        );
        run_git(
            &root,
            &[
                "clone",
                "--quiet",
                &forge_dir.join("repo.git").display().to_string(),
                "work",
            ],
        );
        run_git(&work, &["checkout", "--quiet", "-B", "main"]);
        std::fs::write(
            work.join("math.rs"),
            "#[test]\nfn old_one() {\n    assert_eq!(1, 1);\n}\n",
        )
        .unwrap();
        run_git(&work, &["add", "--all"]);
        run_git(&work, &["commit", "--quiet", "-m", "base"]);
        run_git(&work, &["push", "--quiet", "origin", "main"]);
        let base = run_git(&work, &["rev-parse", "HEAD"]);
        std::fs::write(
            work.join("math.rs"),
            "#[test]\nfn old_one() {\n    assert_eq!(1, 2);\n}\n#[test]\nfn added_one() {\n    assert_eq!(2, 2);\n}\n",
        )
        .unwrap();
        run_git(&work, &["add", "--all"]);
        run_git(&work, &["commit", "--quiet", "-m", "head"]);
        run_git(
            &work,
            &["push", "--quiet", "origin", "HEAD:refs/heads/lina/1"],
        );
        let head = run_git(&work, &["rev-parse", "HEAD"]);
        let forge = Git::new(
            &format!("file://{}/{{repo}}.git", forge_dir.display()),
            &root.join("home"),
        );
        let diff = goals::run_after::Diff {
            task: 1,
            repo: "repo".into(),
            base,
            head,
            result: Some("old_one: expected 2 now.".into()),
        };
        let reviewed = review_diff(&forge, &diff).await.unwrap();
        assert_eq!(reviewed.changed_tests.len(), 1);
        assert_eq!(
            reviewed.changed_tests[0].change,
            goals::TestChangeKind::ExpectationChanged
        );
        assert_eq!(reviewed.changed_tests[0].test, "old_one");
        assert_eq!(
            reviewed.changed_tests[0].reason.as_deref(),
            Some("old_one: expected 2 now.")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
