//! Pull requests (lina#649): the branch a code run pushed to its repository, kept with the core's own checks of each
//! run's head. A pull request is a repository's branch, so a task that pushes under a new branch name opens another
//! and the earlier one stays as it was: a run after the person took the branch over pushes `lina/<task id>-<n>`
//! (lina#600).

use tokio_postgres::Row;
use uuid::Uuid;

use super::check::record::{self, Evidence};
use super::check::{Condition, Observation, Outcome, evaluate, parse_condition};
use super::verify::{Found, code, with_branch_check};
use super::{Check, RunId, TaskId, branch, lock, query_map, run_check};
use crate::store::{StoreError, Transaction};

/// Only a full commit id counts as a pushed head: anything else is no commit the checks could be kept with.
const CODE_CHECKING: &str =
    "SELECT r.run_id, t.task_id, t.repo, t.base, r.head, r.cause, r.exit_code, r.result, r.branch_n,
        ARRAY(SELECT jsonb_array_elements_text(coalesce(t.needs->'paths', '[]')))
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.state = 'checking' AND t.kind = 'code' AND r.head ~ $1
    AND NOT EXISTS (SELECT FROM goals.run_checks c WHERE c.run_id = r.run_id
        AND c.observation IS NULL AND c.deadline > statement_timestamp())
    ORDER BY r.state_at";
/// The run must still be waiting for this verdict on this head: a verdict worked out before the run was stopped, taken
/// over or ended again never lands.
const STILL_CHECKING: &str = "SELECT task_id,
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
const ONE: &str = "SELECT repo, branch, base, head, floor(extract(epoch FROM opened_at))::bigint
    FROM goals.pull_requests WHERE pull_request_id = $1";
const CHECKS: &str =
    "SELECT run_id, name, head, passed, detail, floor(extract(epoch FROM at))::bigint, base_tip
    FROM goals.pull_request_checks WHERE pull_request_id = $1 ORDER BY at, name";
const RUN_CHECKS: &str =
    "SELECT run_id, name, head, passed, detail, floor(extract(epoch FROM at))::bigint, base_tip
    FROM goals.pull_request_checks WHERE run_id = $1 AND pull_request_id = $2 AND head = $3";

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
/// A pull request is up for merging when the newest of its runs to change state has an approving verdict on the head
/// the pull request is at, and that head is not merged yet. A later run, approved or not, takes its place.
const MERGE_READY: &str = "SELECT p.pull_request_id, p.repo, p.branch, p.base, p.head, r.run_id, m.base_tip,
        ARRAY(SELECT jsonb_array_elements_text(coalesce(t.needs->'paths', '[]')))
    FROM goals.pull_requests p JOIN goals.tasks t USING (task_id)
    JOIN LATERAL (SELECT run_id, head, state FROM goals.runs
        WHERE pull_request = '/forge/pulls/' || p.pull_request_id::text ORDER BY state_at DESC LIMIT 1) r ON true
    LEFT JOIN goals.pull_request_merges m ON m.pull_request_id = p.pull_request_id AND m.head = p.head
    WHERE r.state IN ('proven', 'accepted') AND r.head = p.head AND m.merged IS NULL
    ORDER BY p.head_at";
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
    lock(tx).await?;
    let Some(row) = tx.query_opt(STILL_CHECKING, &[&run.0, &head]).await? else {
        return Ok(false);
    };
    if let Some(timeout) = code::expired(row.get("waited")) {
        run_check(tx, run, timeout.as_check()).await?;
        return Ok(false);
    }
    let spec: &str = row.get("done_when");
    let evidence = record::read(tx, run, spec).await?;
    if matches!(evidence, Evidence::Pending) {
        return Ok(false);
    }
    let task: Uuid = row.get(0);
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
    let id: Uuid = opened.get(0);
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
    tx.execute(LINKED, &[&run.0, &pull_request_link(id)])
        .await?;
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
    /// Every run checked on this pull request, whether or not it has a verdict yet.
    pub runs: Vec<RunHead>,
    pub checks: Vec<RunCheck>,
    pub reviews: Vec<Review>,
    pub merges: Vec<Merge>,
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
    Ok(Some(PullRequest {
        id,
        repo: row.get(0),
        branch: row.get(1),
        base: row.get(2),
        head: row.get(3),
        opened_at: row.get(4),
        runs: query_map(tx, RUNS, &[&link], |r| RunHead {
            run: RunId(r.get(0)),
            head: r.get(1),
        })
        .await?,
        checks: query_map(tx, CHECKS, &[&id], check_of).await?,
        reviews: query_map(tx, REVIEWS, &[&link], review_of).await?,
        merges: query_map(tx, MERGES, &[&id], merge_of).await?,
    }))
}
