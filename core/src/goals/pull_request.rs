//! Pull requests (lina#649): the branch a code run pushed to its repository, kept with the core's own checks of each
//! run's head. A pull request is a repository's branch, so a task that pushes under a new branch name opens another
//! and the earlier one stays as it was: a run after the person took the branch over pushes `lina/<task id>-<n>`
//! (lina#600).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::{Row, types::Json};
use uuid::Uuid;

use super::check::record::{self, Evidence};
use super::check::{Condition, Observation, Outcome, evaluate, parse_condition};
use super::verify::{Found, code, with_branch_check};
use super::{Check, RunId, TaskId, branch, lock, query_map, run_check};
use crate::store::{StoreError, Transaction};

pub(crate) const CHANGED_TESTS_CHECK: &str = "changed_tests";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TestChangeKind {
    Removed,
    Skipped,
    ExpectationChanged,
}

impl TestChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Skipped => "skipped",
            Self::ExpectationChanged => "expectation_changed",
        }
    }
}

/// One test that existed on the merge base and was removed, skipped, or had its expectations
/// changed on a branch. Information for review only; never assumes a changed expectation is weaker.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ChangedTest {
    pub change: TestChangeKind,
    pub location: String,
    pub test: String,
    pub reason: Option<String>,
}

/// A `ChangedTest` bound to the run and head that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestChangedTest {
    pub run: RunId,
    pub head: String,
    pub change: TestChangeKind,
    pub location: String,
    pub test: String,
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FindingStatus {
    AlreadyPresent,
    Unsure,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum BaseEvidence {
    Check {
        merge_base: String,
        head: String,
        check: String,
        base_failure: String,
        head_failure: String,
    },
    Quote {
        merge_base: String,
        head: String,
        base_lines: String,
        head_lines: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    pub priority: String,
    pub location: String,
    pub reason: String,
    pub resolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<FindingStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_evidence: Option<BaseEvidence>,
}

impl Finding {
    pub(crate) fn mark_unverified(&mut self) {
        if self.already_present == Some(true) {
            self.status = Some(FindingStatus::Unsure);
            self.resolved = false;
        } else {
            self.status = None;
            self.base_evidence = None;
        }
    }

    pub(crate) fn set_base_verdict(&mut self, valid: bool) {
        if self.already_present == Some(true) {
            if valid {
                self.status = Some(FindingStatus::AlreadyPresent);
            } else {
                self.status = Some(FindingStatus::Unsure);
                self.resolved = false;
            }
        } else {
            self.status = None;
            self.base_evidence = None;
        }
    }
}

pub(crate) fn format_changed_tests(items: &[ChangedTest]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let reason = item.reason.as_deref().unwrap_or("none given");
            format!(
                "- {} {} ({}); run reason: {:?}",
                item.change.as_str(),
                item.location,
                item.test,
                reason
            )
        })
        .collect()
}

/// Only a full commit id counts as a pushed head: anything else is no commit the checks could be kept with.
const CODE_CHECKING: &str =
    "SELECT r.run_id, t.task_id, t.repo, t.base, r.head, r.cause, r.exit_code, r.result, r.branch_n,
        ARRAY(SELECT jsonb_array_elements_text(coalesce(t.needs->'paths', '[]'))), r.tool
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'checking' AND t.kind = 'code' AND r.head ~ $1
    AND NOT EXISTS (SELECT FROM goals.run_checks c WHERE c.run_id = r.run_id
        AND (c.observation IS NULL
             OR (c.observation->>'kind' = 'all' AND c.observation->'observations' @> '[null]'::jsonb))
        AND c.deadline > statement_timestamp())
    ORDER BY r.state_at";
/// The run must still be waiting for this verdict on this head: a verdict worked out before the run was stopped, taken
/// over or ended again never lands.
const STILL_CHECKING: &str = "SELECT task_id, pull_request,
        (SELECT done_when FROM goals.tasks t WHERE t.task_id = r.task_id) AS done_when,
        floor(extract(epoch FROM statement_timestamp() - state_at))::bigint AS waited FROM goals.runs r
    WHERE run_id = $1 AND state = 'checking' AND head = $2 FOR UPDATE";
const OPEN: &str = "INSERT INTO goals.pull_requests (pull_request_id, task_id, repo, branch, base, head)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (repo, branch) DO UPDATE SET base = EXCLUDED.base, head = EXCLUDED.head,
        head_at = CASE WHEN pull_requests.head = EXCLUDED.head THEN pull_requests.head_at ELSE now() END
    RETURNING pull_request_id";
const CHECKED: &str = "INSERT INTO goals.pull_request_checks
        (run_id, name, pull_request_id, head, passed, detail, base_tip)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
const LINKED: &str = "UPDATE goals.runs SET pull_request = $2 WHERE run_id = $1";
const ONE: &str = "SELECT p.repo, p.branch, p.base, p.head, floor(extract(epoch FROM p.opened_at))::bigint, p.task_id, i.number
    FROM goals.pull_requests p JOIN goals.forge_issues i USING (task_id) WHERE p.pull_request_id = $1";
const CHECKS: &str =
    "SELECT run_id, name, head, passed, detail, floor(extract(epoch FROM at))::bigint, base_tip, at
    FROM goals.pull_request_checks WHERE pull_request_id = $1 AND name <> 'changed_tests'
    UNION ALL
    SELECT j.run_id, j.name, j.head, j.status='passed',
        concat_ws(' ', j.platform, j.status, array_to_string(j.logs, E'\\n')),
        floor(extract(epoch FROM j.queued_at))::bigint, j.tip, j.queued_at
    FROM goals.forge_jobs j JOIN goals.runs r USING(run_id)
    WHERE r.pull_request='/forge/pulls/' || $1::uuid::text AND j.status<>'obsolete'
    ORDER BY at, name";
const CHANGED_TESTS: &str = "SELECT run_id, head, detail
    FROM goals.pull_request_checks
    WHERE pull_request_id = $1 AND name = 'changed_tests' AND detail IS NOT NULL
    ORDER BY at";
const RUN_CHECKS: &str =
    "SELECT run_id, name, head, passed, detail, floor(extract(epoch FROM at))::bigint, base_tip
    FROM goals.pull_request_checks
    WHERE run_id = $1 AND pull_request_id = $2 AND head = $3 AND name <> 'changed_tests'
    UNION ALL
    SELECT j.run_id,j.name,j.head,j.status='passed',array_to_string(j.logs,E'\\n'),
        floor(extract(epoch FROM j.finished_at))::bigint,j.tip
    FROM goals.forge_jobs j
    WHERE j.run_id=$1 AND j.head=$3 AND NOT j.candidate AND j.status IN ('passed','failed','flaky')
      AND EXISTS (SELECT FROM goals.pull_request_checks c
        WHERE c.run_id=j.run_id AND c.pull_request_id=$2 AND c.head=j.head
          AND c.name='pushed' AND c.base_tip=j.tip)";

/// The checks of a pushed branch (`forge::pulls`) on the run's head, while that head is still the pull request's.
pub(super) async fn branch_checks(tx: &Transaction<'_>, run: RunId) -> Result<Outcome, StoreError> {
    let names = ["pushed", "changes", "merges"].map(String::from).into();
    required_checks(tx, run, &Condition::ForgeChecks(names)).await
}

pub(super) async fn required_checks(
    tx: &Transaction<'_>,
    run: RunId,
    condition: &Condition,
) -> Result<Outcome, StoreError> {
    let Some(row) = tx
        .query_opt(
            "SELECT p.pull_request_id, r.head FROM goals.runs r JOIN goals.pull_requests p
         ON r.pull_request = '/forge/pulls/' || p.pull_request_id::text AND r.head = p.head
         WHERE r.run_id = $1",
            &[&run.0],
        )
        .await?
    else {
        return Ok(Outcome::Unavailable(
            "no current Forge head for this run".into(),
        ));
    };
    let id: Uuid = row.get(0);
    let head: &str = row.get(1);
    let checks = query_map(tx, RUN_CHECKS, &[&run.0, &id, &head], check_of).await?;
    Ok(evaluate(
        condition,
        &Observation::Forge {
            run,
            head,
            checks: &checks,
        },
    ))
}
// Keep prepared tickets visible for reconciliation even after cancellation or replacement.
const MERGE_READY: &str = "SELECT p.pull_request_id, p.repo, p.branch, p.base, r.head, r.run_id, m.base_tip,
        ARRAY(SELECT jsonb_array_elements_text(coalesce(t.needs->'paths', '[]'))),
        q.base_tip, q.candidate, t.repo
    FROM goals.forge_queue q JOIN goals.runs r USING (run_id)
    JOIN goals.tasks t USING (task_id)
    JOIN goals.pull_requests p ON r.pull_request = '/forge/pulls/' || p.pull_request_id::text
    LEFT JOIN goals.pull_request_merges m ON m.pull_request_id = p.pull_request_id AND m.head = r.head
    WHERE m.merged IS NULL AND (q.candidate IS NOT NULL OR
        (r.head = p.head AND NOT EXISTS (SELECT FROM goals.forge_decisions d WHERE d.run_id=r.run_id AND d.cancelled)))
    ORDER BY q.ticket";

pub(super) async fn enqueue(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    // The recorded run verdict is the initial review. It cannot supersede a finding already filed.
    tx.execute("WITH ticket AS (
        INSERT INTO goals.forge_queue (run_id)
        SELECT run_id FROM goals.runs WHERE run_id=$1 AND pull_request IS NOT NULL
          AND verified_by IS NOT NULL AND head IS NOT NULL
        ON CONFLICT DO NOTHING RETURNING run_id)
        INSERT INTO goals.forge_decisions (run_id, head, author, automated_review, findings)
        SELECT r.run_id, r.head, r.verified_by, true, '[]' FROM ticket JOIN goals.runs r USING (run_id)
        WHERE NOT EXISTS (SELECT FROM goals.forge_decisions d WHERE d.run_id=$1 AND d.findings IS NOT NULL)",
        &[&run.0]).await?;
    Ok(())
}

pub(crate) enum Decision {
    Review {
        approved: bool,
        findings: Vec<Finding>,
    },
    Documents {
        base_tip: String,
        paths: Vec<String>,
    },
    Cancel,
}

pub(crate) async fn pull_request_target(
    tx: &Transaction<'_>,
    id: Uuid,
    run: RunId,
    head: &str,
) -> Result<Option<(String, String, Option<String>)>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT p.repo, p.base,
                (SELECT c.base_tip FROM goals.pull_request_checks c
                 WHERE c.run_id = r.run_id AND c.pull_request_id = p.pull_request_id
                   AND c.head = r.head AND c.base_tip IS NOT NULL
                 ORDER BY c.at LIMIT 1)
             FROM goals.pull_requests p
             JOIN goals.runs r ON r.pull_request = '/forge/pulls/' || p.pull_request_id::text
             WHERE p.pull_request_id = $1 AND r.run_id = $2 AND r.head = $3",
            &[&id, &run.0, &head],
        )
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
}

pub(crate) async fn decide(
    tx: &Transaction<'_>,
    id: Uuid,
    run: RunId,
    head: &str,
    author: &str,
    decision: Decision,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let (review, findings, tip, paths, cancel) = match decision {
        Decision::Review {
            approved,
            mut findings,
        } => {
            for f in &mut findings {
                if f.already_present == Some(true) {
                    let proven = f.status == Some(FindingStatus::AlreadyPresent)
                        && f.base_evidence.as_ref().is_some_and(|e| match e {
                            BaseEvidence::Check { head: eh, .. }
                            | BaseEvidence::Quote { head: eh, .. } => eh == head,
                        });
                    if !proven {
                        f.mark_unverified();
                    }
                } else {
                    f.status = None;
                    f.base_evidence = None;
                }
            }
            let blocked = findings
                .iter()
                .any(|f| !f.resolved && matches!(f.priority.as_str(), "P0" | "P1"));
            let value = serde_json::to_value(&findings).expect("findings serialize");
            (
                Some(approved && !blocked),
                Some(Json(value)),
                None,
                None,
                false,
            )
        }
        Decision::Documents { base_tip, paths } => (None, None, Some(base_tip), Some(paths), false),
        Decision::Cancel => (None, None, None, None, true),
    };
    Ok(tx
        .execute(
            "INSERT INTO goals.forge_decisions
        (run_id,head,author,automated_review,findings,base_tip,paths,cancelled)
        SELECT run_id,head,$4,$5,$6,$7,$8,$9 FROM goals.runs
        WHERE run_id=$1 AND head=$2 AND pull_request=$3",
            &[
                &run.0,
                &head,
                &pull_request_link(id),
                &author,
                &review,
                &findings,
                &tip,
                &paths,
                &cancel,
            ],
        )
        .await?
        == 1)
}

// A shorter replacement summary cannot dispose of a blocker by omission. For each
// finding use the last explicit disposition at this run and revision.
const CURRENT: &str = "SELECT
    (SELECT automated_review FROM goals.forge_decisions WHERE run_id=$1 AND head=$2
        AND findings IS NOT NULL ORDER BY decision DESC LIMIT 1) IS TRUE
    AND NOT EXISTS (SELECT FROM (
        SELECT DISTINCT ON (f->>'location', f->>'reason') f FROM goals.forge_decisions d,
            jsonb_array_elements(d.findings) f
        WHERE d.run_id=$1 AND d.head=$2 AND f->>'priority' IN ('P0','P1')
        ORDER BY f->>'location', f->>'reason', d.decision DESC, f->>'resolved'
    ) latest WHERE f->>'resolved' IS DISTINCT FROM 'true'
        OR f->>'status' = 'unsure'
        OR (f->>'already_present' = 'true' AND f->>'status' IS DISTINCT FROM 'already_present')) AS reviewed,
    (SELECT paths FROM goals.forge_decisions WHERE run_id=$1 AND head=$2 AND base_tip=$3
        AND paths IS NOT NULL ORDER BY decision DESC LIMIT 1) AS allowed,
    EXISTS (SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
        JOIN goals.goals g USING (goal_id)
        JOIN goals.pull_requests p ON p.task_id=t.task_id
        JOIN goals.forge_decisions d ON d.run_id=r.run_id AND d.head=r.head
        WHERE r.run_id=$1 AND p.head=$2 AND r.head=$2 AND p.base=$4 AND p.repo=$5
          AND r.pull_request='/forge/pulls/' || p.pull_request_id::text
          AND g.state IN ('open','done') AND t.kind='code' AND t.state='done' AND r.state IN ('accepted','proven')
          AND t.repo=$6 AND t.branch_n=r.branch_n
          AND d.criteria=jsonb_build_array(t.repo,t.base,t.done_when,t.needs,t.proof)
          AND NOT EXISTS (SELECT FROM goals.runs newer WHERE newer.task_id=t.task_id AND newer.attempt>r.attempt)
          AND NOT EXISTS (SELECT FROM goals.forge_decisions stop WHERE stop.run_id=$1 AND stop.cancelled)) AS linked";

pub(crate) async fn gate(
    tx: &Transaction<'_>,
    ready: &MergeReady,
    tip: &str,
    protected: &[String],
) -> Result<(bool, bool, bool), StoreError> {
    lock(tx).await?;
    let r = tx
        .query_one(
            CURRENT,
            &[
                &ready.run.0,
                &ready.head,
                &tip,
                &ready.base,
                &ready.repo,
                &ready.task_repo,
            ],
        )
        .await?;
    let allowed: Option<Vec<String>> = r.get("allowed");
    let frozen = protected
        .iter()
        .all(|p| allowed.as_ref().is_some_and(|a| a.contains(p)));
    Ok((r.get("reviewed"), r.get("linked"), frozen))
}

pub(crate) async fn prepare_merge(
    tx: &Transaction<'_>,
    ready: &MergeReady,
    tip: &str,
    protected: &[String],
    commit: &str,
) -> Result<bool, StoreError> {
    if !crate::kits::code_write(crate::kits::Write::Merge) {
        return Ok(false);
    }
    let (review, linked, freeze) = gate(tx, ready, tip, protected).await?;
    // Called only after the target tree and all local hooks have passed on this tip.
    tx.execute("INSERT INTO goals.forge_decisions
        (run_id,head,author,base_tip,automated_review,linked_issue,dev_green,manifesto_freeze)
        SELECT $1,$2,'core',$3,$4,$5,true,$6 WHERE NOT EXISTS
        (SELECT FROM (SELECT * FROM goals.forge_decisions WHERE run_id=$1 ORDER BY decision DESC LIMIT 1) d
         WHERE d.base_tip=$3 AND d.automated_review=$4 AND d.linked_issue=$5 AND d.manifesto_freeze=$6)",
        &[&ready.run.0,&ready.head,&tip,&review,&linked,&freeze]).await?;
    if !(review && linked && freeze) {
        return Ok(false);
    }
    tx.execute(
        "UPDATE goals.forge_queue SET base_tip=$2,candidate=$3 WHERE run_id=$1",
        &[&ready.run.0, &tip, &commit],
    )
    .await?;
    Ok(true)
}

pub(crate) async fn still_current(
    tx: &Transaction<'_>,
    ready: &MergeReady,
    tip: &str,
    protected: &[String],
    commit: &str,
) -> Result<bool, StoreError> {
    Ok(gate(tx, ready, tip, protected).await? == (true, true, true)
        && tx
            .query_opt(
                "SELECT FROM goals.forge_queue q WHERE run_id=$1 AND base_tip=$2 AND candidate=$3
                 AND EXISTS (SELECT FROM goals.forge_decisions d WHERE d.run_id=q.run_id AND d.base_tip=q.base_tip
                    AND d.head=$4 AND d.automated_review AND d.linked_issue AND d.dev_green AND d.manifesto_freeze)",
                &[&ready.run.0, &tip, &commit, &ready.head],
            )
            .await?
            .is_some())
}
/// A merged head stays merged: a refusal never replaces it, and a merge replaces a refusal.
const MERGE_RECORD: &str = "INSERT INTO goals.pull_request_merges
        (pull_request_id, head, run_id, base_tip, merged, refused)
    VALUES ($1, $2, $3, $4, $5, $6)
    ON CONFLICT (pull_request_id, head) DO UPDATE SET run_id = EXCLUDED.run_id, base_tip = EXCLUDED.base_tip,
        merged = EXCLUDED.merged, refused = EXCLUDED.refused, at = now()
    WHERE pull_request_merges.merged IS NULL";
const MERGES: &str =
    "SELECT run_id, head, base_tip, merged, refused, floor(extract(epoch FROM at))::bigint
    FROM goals.pull_request_merges WHERE pull_request_id = $1 ORDER BY at";
const RUNS: &str = "SELECT run_id, head FROM goals.runs WHERE pull_request = $1 ORDER BY state_at";
/// A review is the verdict of a run that was checked on this pull request, so it stays with the pull request it was
/// given on whatever branch the task pushes to later.
const REVIEWS: &str = "SELECT run_id, head, verified_by, state, cause, floor(extract(epoch FROM state_at))::bigint
    FROM goals.runs
    WHERE pull_request = $1 AND state IN ('proven', 'accepted', 'rejected') AND verified_by IS NOT NULL
    ORDER BY state_at";

/// The path, under the core's API, of the pull request.
pub fn pull_request_link(id: Uuid) -> String {
    format!("/forge/pulls/{id}")
}

/// A run of a code task that ended and waits for its check, with what the node reported of it.
pub struct CodeRun {
    pub run: RunId,
    pub task: TaskId,
    /// The branch the run pushed: the name of the generation it was queued with.
    pub branch: String,
    pub repo: String,
    pub base: Option<String>,
    pub head: String,
    pub cause: String,
    pub exit_code: Option<i32>,
    pub result: Option<String>,
    /// The task's paths: the branch may change files only under them, any file when empty.
    pub paths: Vec<String>,
    pub tool: Option<String>,
}

pub async fn code_checking(tx: &Transaction<'_>) -> Result<Vec<CodeRun>, StoreError> {
    query_map(tx, CODE_CHECKING, &[&code::FULL_HEAD], |r| CodeRun {
        run: RunId(r.get(0)),
        task: TaskId(r.get(1)),
        branch: branch::name(r.get(1), r.get(8)),
        repo: r.get(2),
        base: r.get(3),
        head: r.get(4),
        cause: r.get(5),
        exit_code: r.get(6),
        result: r.get(7),
        paths: r.get(9),
        tool: r.get(10),
    })
    .await
}

/// Where the run's work is: the repository and branch it was pushed to, and the base it is checked against.
#[derive(Clone, Copy)]
pub struct Opened<'a> {
    pub repo: &'a str,
    pub branch: &'a str,
    pub base: &'a str,
    /// The commit the base was at when the checks ran; none when the Forge holds no such branch.
    pub base_tip: Option<&'a str>,
}

pub struct Checked {
    pub name: String,
    pub passed: bool,
    pub detail: Option<String>,
}

async fn associate(
    tx: &Transaction<'_>,
    run: RunId,
    task: Uuid,
    head: &str,
    pr: Opened<'_>,
) -> Result<Uuid, StoreError> {
    let opened = tx
        .query_one(
            OPEN,
            &[
                &Uuid::new_v4(),
                &task,
                &pr.repo,
                &pr.branch,
                &pr.base,
                &head,
            ],
        )
        .await?;
    super::forge_issue::number(tx, task, pr.repo).await?;
    let id = opened.get(0);
    tx.execute(LINKED, &[&run.0, &pull_request_link(id)])
        .await?;
    Ok(id)
}

/// Expose the card without recording an approval or ending verification.
pub(crate) async fn pending_pull(
    tx: &Transaction<'_>,
    run: &CodeRun,
    pr: Opened<'_>,
) -> Result<(), StoreError> {
    if !crate::kits::code_write(crate::kits::Write::PullRequest) {
        return Ok(());
    }
    lock(tx).await?;
    if let Some(row) = tx
        .query_opt(STILL_CHECKING, &[&run.run.0, &run.head])
        .await?
        && row.get::<_, Option<String>>("pull_request").is_none()
        && code::verification_timeout(tx, run.run, row.get("waited"), None)
            .await?
            .is_none()
    {
        associate(tx, run.run, run.task.0, &run.head, pr).await?;
    }
    Ok(())
}

/// Opens the pull request of the run's branch, or moves its head, keeps the run's checks, links the run to it and
/// ends the run's check with `check`. Returns false, writing nothing, when the run no longer waits for a verdict on
/// `head`.
pub async fn pull_request_record(
    tx: &Transaction<'_>,
    run: RunId,
    head: &str,
    pr: Opened<'_>,
    checks: &[Checked],
    check: Check<'_>,
) -> Result<bool, StoreError> {
    if !crate::kits::code_write(crate::kits::Write::PullRequest) {
        return Ok(false);
    }
    lock(tx).await?;
    let Some(row) = tx.query_opt(STILL_CHECKING, &[&run.0, &head]).await? else {
        return Ok(false);
    };
    if let Some(timeout) = code::verification_timeout(tx, run, row.get("waited"), None).await? {
        run_check(tx, run, timeout.as_check()).await?;
        return Ok(false);
    }
    let spec: &str = row.get("done_when");
    let evidence = record::read(tx, run, spec).await?;
    if matches!(evidence, Evidence::Pending) {
        return Ok(false);
    }
    let task: Uuid = row.get(0);
    let id = associate(tx, run, task, head, pr).await?;
    for c in checks {
        tx.execute(
            CHECKED,
            &[
                &run.0,
                &c.name,
                &id,
                &head,
                &c.passed,
                &c.detail,
                &pr.base_tip,
            ],
        )
        .await?;
    }
    tx.execute("INSERT INTO goals.forge_decisions (run_id,head,author,criteria)
        SELECT $1,$2,'core',jsonb_build_array(repo,base,done_when,needs,proof) FROM goals.tasks WHERE task_id=$3",
        &[&run.0,&head,&task]).await?;
    if let Check::Unverified(cause) = check
        && checks.iter().all(|c| c.passed)
    {
        if let Ok(Some(condition @ Condition::ForgeChecks(_))) = parse_condition(spec) {
            let recorded = query_map(tx, RUN_CHECKS, &[&run.0, &id, &head], check_of).await?;
            let observed = Observation::Forge {
                run,
                head,
                checks: &recorded,
            };
            if let Outcome::Unavailable(why) = evaluate(&condition, &observed) {
                let reason = format!("{cause}. {why}");
                return run_check(tx, run, Check::Unverified(&reason)).await;
            }
        } else {
            let found = with_branch_check(Found::Unverified(cause.into()), spec, &evidence);
            return run_check(tx, run, found.as_check()).await;
        }
    }
    run_check(tx, run, check).await
}

pub struct PullRequest {
    pub id: Uuid,
    pub repo: String,
    pub branch: String,
    pub base: String,
    /// The newest head the pull request has had.
    pub head: String,
    pub opened_at: i64,
    /// The task that owns the pull request, and its issue number in the repository.
    pub task: TaskId,
    pub issue: i32,
    /// Every run checked on this pull request, whether or not it has a verdict yet.
    pub runs: Vec<RunHead>,
    pub checks: Vec<RunCheck>,
    pub changed_tests: Vec<PullRequestChangedTest>,
    pub reviews: Vec<Review>,
    pub merges: Vec<Merge>,
    pub decisions: Vec<Value>,
}

/// What the core did with one approved head of a pull request.
pub struct Merge {
    pub run: RunId,
    pub head: String,
    /// The base's tip the head was checked against.
    pub base_tip: String,
    pub outcome: Merged,
    pub at: i64,
}

pub enum Merged {
    /// The base's tip that holds the head.
    Into(String),
    Refused(String),
}

/// An approved head of a pull request that is not merged yet, with the checks of the run that was approved.
pub struct MergeReady {
    pub id: Uuid,
    pub repo: String,
    pub branch: String,
    pub base: String,
    pub head: String,
    pub run: RunId,
    pub checks: Vec<RunCheck>,
    /// The base's tip of the last refusal of this head, if it was refused.
    pub refused_on: Option<String>,
    pub prepared: Option<(String, String)>,
    pub task_repo: String,
    /// The paths of the task that owns the pull request, which the checks before the merge hold it to.
    pub paths: Vec<String>,
}

pub async fn merge_ready(tx: &Transaction<'_>) -> Result<Vec<MergeReady>, StoreError> {
    let rows = tx.query(MERGE_READY, &[]).await?;
    let mut ready = Vec::with_capacity(rows.len());
    for r in rows {
        let (id, head, run): (Uuid, String, Uuid) = (r.get(0), r.get(4), r.get(5));
        ready.push(MergeReady {
            id,
            repo: r.get(1),
            branch: r.get(2),
            base: r.get(3),
            checks: query_map(tx, RUN_CHECKS, &[&run, &id, &head], check_of).await?,
            head,
            run: RunId(run),
            refused_on: r.get(6),
            paths: r.get(7),
            prepared: r.get::<_, Option<String>>(8).zip(r.get(9)),
            task_repo: r.get(10),
        });
    }
    Ok(ready)
}

/// Keeps what the core did with `ready`'s head against the base at `base_tip`. A head already merged keeps its merge.
pub async fn merge_record(
    tx: &Transaction<'_>,
    ready: &MergeReady,
    base_tip: &str,
    outcome: &Merged,
) -> Result<(), StoreError> {
    let (merged, refused) = match outcome {
        Merged::Into(tip) => (Some(tip.as_str()), None),
        Merged::Refused(why) => (None, Some(why.as_str())),
    };
    tx.execute(
        MERGE_RECORD,
        &[
            &ready.id,
            &ready.head,
            &ready.run.0,
            &base_tip,
            &merged,
            &refused,
        ],
    )
    .await?;
    Ok(())
}

fn merge_of(r: &Row) -> Merge {
    let (merged, refused): (Option<String>, Option<String>) = (r.get(3), r.get(4));
    Merge {
        run: RunId(r.get(0)),
        head: r.get(1),
        base_tip: r.get(2),
        outcome: merged.map_or_else(
            || Merged::Refused(refused.unwrap_or_default()),
            Merged::Into,
        ),
        at: r.get(5),
    }
}

/// The commit a run reported as the end of its branch.
pub struct RunHead {
    pub run: RunId,
    pub head: String,
}

/// One check of one run, as it ran on the head the run pushed.
pub struct RunCheck {
    pub run: RunId,
    pub name: String,
    pub head: String,
    pub passed: bool,
    pub detail: Option<String>,
    pub at: i64,
    /// The commit the base was at when the check ran; none on a check kept before the Forge recorded it.
    pub base_tip: Option<String>,
}

pub enum Reviewer {
    Core,
    Agent(String),
}

pub struct Review {
    pub run: RunId,
    pub head: String,
    pub by: Reviewer,
    pub approved: bool,
    /// Why the verdict was given; none for a run the core proved, whose cause only says how it ended.
    pub note: String,
    pub at: i64,
}

fn check_of(r: &Row) -> RunCheck {
    RunCheck {
        run: RunId(r.get(0)),
        name: r.get(1),
        head: r.get(2),
        passed: r.get(3),
        detail: r.get(4),
        at: r.get(5),
        base_tip: r.get(6),
    }
}

fn review_of(r: &Row) -> Review {
    let (by, state): (String, &str) = (r.get(2), r.get(3));
    Review {
        run: RunId(r.get(0)),
        head: r.get(1),
        by: if by == super::run::CORE {
            Reviewer::Core
        } else {
            Reviewer::Agent(by)
        },
        approved: state != "rejected",
        note: r.get(4),
        at: r.get(5),
    }
}

pub async fn pull_request(
    tx: &Transaction<'_>,
    id: Uuid,
) -> Result<Option<PullRequest>, StoreError> {
    let Some(row) = tx.query_opt(ONE, &[&id]).await? else {
        return Ok(None);
    };
    let link = pull_request_link(id);
    let mut changed_tests = Vec::new();
    for r in tx.query(CHANGED_TESTS, &[&id]).await? {
        let run = RunId(r.get(0));
        let head: String = r.get(1);
        let detail: String = r.get(2);
        if let Ok(items) = serde_json::from_str::<Vec<ChangedTest>>(&detail) {
            for item in items {
                changed_tests.push(PullRequestChangedTest {
                    run,
                    head: head.clone(),
                    change: item.change,
                    location: item.location,
                    test: item.test,
                    reason: item.reason,
                });
            }
        }
    }
    Ok(Some(PullRequest {
        id,
        repo: row.get(0),
        branch: row.get(1),
        base: row.get(2),
        head: row.get(3),
        opened_at: row.get(4),
        task: TaskId(row.get(5)),
        issue: row.get(6),
        runs: query_map(tx, RUNS, &[&link], |r| RunHead {
            run: RunId(r.get(0)),
            head: r.get(1),
        })
        .await?,
        checks: query_map(tx, CHECKS, &[&id], check_of).await?,
        changed_tests,
        reviews: query_map(tx, REVIEWS, &[&link], review_of).await?,
        decisions: query_map(tx, "SELECT (to_jsonb(d) - 'criteria' - 'run_id' - 'decision') ||
            jsonb_build_object('run',d.run_id,'preview',left(coalesce(d.findings->0->>'reason',''),400))
            FROM goals.forge_decisions d JOIN goals.runs r USING(run_id)
            WHERE r.pull_request=$1 AND d.criteria IS NULL ORDER BY decision", &[&link],
            |r| r.get::<_, Json<Value>>(0).0).await?,
        merges: query_map(tx, MERGES, &[&id], merge_of).await?,
    }))
}
