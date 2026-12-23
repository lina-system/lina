//! What the core keeps of a Forge repository's outside copy (lina#1139): the refs `crate::forge::sync` pushed, and the
//! runs `crate::forge::ci` asked an outside workflow for.

use tokio_postgres::Row;
use uuid::Uuid;

use super::RunId;
use crate::forge::jobs::ELIGIBLE;
use crate::store::{StoreError, Transaction};

/// One outside ref the copy pushed or was refused.
#[derive(Clone, PartialEq)]
pub(crate) struct SyncRef {
    /// The Forge's ref it copies.
    pub source: String,
    /// The object the copy last put there.
    pub commit: Option<String>,
    /// The copy made the ref and nobody else moved it since.
    pub ours: bool,
    pub refused: Option<String>,
}

/// The kept refs of the outside repository `remote`, by their name there.
pub(crate) async fn sync_refs(
    tx: &Transaction<'_>,
    remote: &str,
) -> Result<Vec<(String, SyncRef)>, StoreError> {
    let q =
        "SELECT name, source, commit, ours, refused FROM goals.forge_sync_refs WHERE remote = $1";
    let rows = tx.query(q, &[&remote]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let kept = SyncRef {
                source: row.get(1),
                commit: row.get(2),
                ours: row.get(3),
                refused: row.get(4),
            };
            (row.get(0), kept)
        })
        .collect())
}

pub(crate) async fn sync_ref_keep(
    tx: &Transaction<'_>,
    remote: &str,
    name: &str,
    kept: &SyncRef,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO goals.forge_sync_refs (remote, name, source, commit, ours, refused)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (remote, name) DO UPDATE
         SET source = $3, commit = $4, ours = $5, refused = $6, at = now()",
        &[
            &remote,
            &name,
            &kept.source,
            &kept.commit,
            &kept.ours,
            &kept.refused,
        ],
    )
    .await?;
    Ok(())
}

/// The event of every run asked for here. A push or a queue run on the same commit is never taken for one of them.
pub const EVENT: &str = "workflow_dispatch";

const COLUMNS: &str = "q.request_id, q.run_id, q.repo, q.api, q.workflow, q.base, q.base_tip, q.head, q.tree, \
     q.attempt, q.branch, q.commit, q.state, q.provider_run, q.provider_attempt, q.detail";

/// How far an attempt has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Kept and not sent, or refused by the provider: no run exists.
    Recorded,
    /// Sent, or perhaps sent, with no run confirmed yet. It stays so for as long as the outcome is ambiguous.
    Sending,
    /// `provider_run` is its run, on the commit that was asked for.
    Attached,
    /// The provider's run is on another commit or is not of this request.
    Failed,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Sending => "sending",
            Self::Attached => "attached",
            Self::Failed => "failed",
        }
    }
}

/// One attempt to have a merge candidate checked outside, with what ties it to the provider's run (lina#1137).
#[derive(Clone, Debug)]
pub struct Requested {
    pub request: Uuid,
    pub run: RunId,
    /// The Forge's repository.
    pub repo: String,
    /// The API address of the outside repository.
    pub api: String,
    /// The workflow's file name.
    pub workflow: String,
    /// Always [`EVENT`].
    pub event: &'static str,
    pub base: String,
    /// The target's tip, and the first parent of `commit`.
    pub base_tip: String,
    pub head: String,
    pub tree: String,
    pub attempt: i32,
    /// The outside branch, which no other attempt shares.
    pub branch: String,
    /// The published candidate's full id, which no other attempt shares. `None` until it is first built.
    pub commit: Option<String>,
    pub state: State,
    /// The provider's run id. It is confirmed only once `state` is [`State::Attached`].
    pub provider_run: Option<i64>,
    /// The provider's own attempt number of that run when it was found.
    pub provider_attempt: Option<i32>,
    /// Why the request has not come further, in the core's words.
    pub detail: Option<String>,
}

impl Requested {
    fn read(row: &Row) -> Self {
        Self {
            request: row.get(0),
            run: RunId(row.get(1)),
            repo: row.get(2),
            api: row.get(3),
            workflow: row.get(4),
            event: EVENT,
            base: row.get(5),
            base_tip: row.get(6),
            head: row.get(7),
            tree: row.get(8),
            attempt: row.get(9),
            branch: row.get(10),
            commit: row.get(11),
            state: match row.get(12) {
                "recorded" => State::Recorded,
                "sending" => State::Sending,
                "attached" => State::Attached,
                _ => State::Failed,
            },
            provider_run: row.get(13),
            provider_attempt: row.get(14),
            detail: row.get(15),
        }
    }
}

/// Every attempt for a run's candidate on one target tip, the newest first, whatever became of it.
pub async fn attempts(
    tx: &Transaction<'_>,
    run: RunId,
    base_tip: &str,
    head: &str,
) -> Result<Vec<Requested>, StoreError> {
    let q = format!(
        "SELECT {COLUMNS} FROM goals.forge_ci_requests q
         WHERE q.run_id = $1 AND q.base_tip = $2 AND q.head = $3 ORDER BY q.attempt DESC"
    );
    let rows = tx.query(&q, &[&run.0, &base_tip, &head]).await?;
    Ok(rows.iter().map(Requested::read).collect())
}

/// The newest of [`attempts`], the only one whose result counts: once somebody asks again, an older pass is no longer an
/// answer. Its run is confirmed only when its `state` is [`State::Attached`].
pub async fn requested(
    tx: &Transaction<'_>,
    run: RunId,
    base_tip: &str,
    head: &str,
) -> Result<Option<Requested>, StoreError> {
    let all = attempts(tx, run, base_tip, head).await?;
    Ok(all.into_iter().next())
}

/// A candidate check that waits for an outside result, as `forge::pulls::required` decides it: approved, never run,
/// and either not the core's to hand to a node or on a platform no node offers.
fn waits() -> String {
    format!(
        "j.candidate AND j.status = 'waiting' AND cardinality(j.logs) = 0
         AND (j.pack IS NULL OR NOT EXISTS (SELECT FROM goals.forge_offers o
              WHERE o.platform = j.platform AND o.seen_at > now() - interval '5 minutes'))
         AND {ELIGIBLE}"
    )
}

/// The candidate of the request `q` still waits.
fn wanted() -> String {
    format!(
        "EXISTS (SELECT FROM goals.forge_jobs j JOIN goals.runs r ON r.run_id = j.run_id
         WHERE j.run_id = q.run_id AND j.tip = q.base_tip AND j.head = q.head AND {})",
        waits()
    )
}

/// The checks of the request's candidate that still wait, by name.
pub(crate) async fn waiting_checks(
    tx: &Transaction<'_>,
    request: &Requested,
) -> Result<Vec<String>, StoreError> {
    let q = format!(
        "SELECT j.name FROM goals.forge_jobs j JOIN goals.runs r ON r.run_id = j.run_id
         WHERE j.run_id = $1 AND j.tip = $2 AND j.head = $3 AND {}",
        waits()
    );
    let rows = tx
        .query(&q, &[&request.run.0, &request.base_tip, &request.head])
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The first branch for a tree has the name the required checks already look for (`forge::pulls::required`). Another
/// candidate or attempt with the same tree gets a number, because a published branch is never moved.
const RECORD: &str = "INSERT INTO goals.forge_ci_requests
        (run_id, repo, api, workflow, base, base_tip, head, tree, attempt, branch)
     SELECT $1, $2, $3, $4, $5, $6, $7, $8,
        (SELECT coalesce(max(attempt), 0) + 1 FROM goals.forge_ci_requests
         WHERE api = $3 AND run_id = $1 AND base_tip = $6 AND head = $7),
        'lina-checks-' || $8 || CASE WHEN n = 0 THEN '' ELSE '-' || n + 1 END
     FROM (SELECT count(*) AS n FROM goals.forge_ci_requests WHERE api = $3 AND tree = $8) taken";

/// The newest request for any candidate of `run`.
pub async fn newest(tx: &Transaction<'_>, run: RunId) -> Result<Option<Requested>, StoreError> {
    let q = format!(
        "SELECT {COLUMNS} FROM goals.forge_ci_requests q WHERE q.run_id = $1
         ORDER BY q.requested_at DESC, q.attempt DESC LIMIT 1"
    );
    let last = tx.query_opt(&q, &[&run.0]).await?;
    Ok(last.as_ref().map(Requested::read))
}

/// Asks again for the newest candidate of `run` that was sent, as a new attempt with a run of its own. False when
/// nothing was sent for the run, or its [`newest`] request has yet to be sent.
pub async fn rerun(tx: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    let last = newest(tx, run).await?;
    let Some(last) = last.filter(|last| last.state != State::Recorded) else {
        return Ok(false);
    };
    tx.execute(
        RECORD,
        &[
            &run.0,
            &last.repo,
            &last.api,
            &last.workflow,
            &last.base,
            &last.base_tip,
            &last.head,
            &last.tree,
        ],
    )
    .await?;
    Ok(true)
}

/// Records a request for each candidate of `repo` that waits for its first, and returns the open requests that are
/// due. One is asked about soon at first and less often as the wait grows. A day after it was sent, a request nobody
/// answers for stays as it is without being asked about.
pub(crate) async fn requests_due(
    tx: &Transaction<'_>,
    repo: &str,
    api: &str,
    workflow: &str,
) -> Result<Vec<Requested>, StoreError> {
    let new = format!(
        "SELECT DISTINCT j.run_id, p.base, j.tip, j.head, j.tree
         FROM goals.forge_jobs j JOIN goals.runs r ON r.run_id = j.run_id
         JOIN goals.pull_requests p ON r.pull_request = '/forge/pulls/' || p.pull_request_id::text
         WHERE p.repo = $1 AND {} AND NOT EXISTS (SELECT FROM goals.forge_ci_requests q
             WHERE q.api = $2 AND q.run_id = j.run_id AND q.base_tip = j.tip AND q.head = j.head)",
        waits()
    );
    for row in tx.query(&new, &[&repo, &api]).await? {
        let (run, base): (Uuid, String) = (row.get(0), row.get(1));
        let (tip, head, tree): (String, String, String) = (row.get(2), row.get(3), row.get(4));
        tx.execute(
            RECORD,
            &[&run, &repo, &api, &workflow, &base, &tip, &head, &tree],
        )
        .await?;
    }
    let due = format!(
        "SELECT {COLUMNS} FROM goals.forge_ci_requests q WHERE q.api = $1
         AND (q.asked_at IS NULL OR q.asked_at + least(interval '5 minutes', greatest(interval '15 seconds',
             (q.asked_at - coalesce(q.sent_at, q.requested_at)) / 4)) <= now())
         AND ((q.state = 'recorded' AND {})
             OR (q.state = 'sending' AND q.sent_at > now() - interval '1 day'))
         ORDER BY q.requested_at",
        wanted()
    );
    let rows = tx.query(&due, &[&api]).await?;
    Ok(rows.iter().map(Requested::read).collect())
}

/// Keeps the commit built for the request.
pub(crate) async fn request_built(
    tx: &Transaction<'_>,
    request: Uuid,
    commit: &str,
) -> Result<(), StoreError> {
    let q = "UPDATE goals.forge_ci_requests SET commit = $2 WHERE request_id = $1";
    tx.execute(q, &[&request, &commit]).await?;
    Ok(())
}

/// Marks the request sent. False when its candidate no longer waits, and it must not be sent.
pub(crate) async fn request_sending(
    tx: &Transaction<'_>,
    request: Uuid,
) -> Result<bool, StoreError> {
    let q = format!(
        "UPDATE goals.forge_ci_requests q SET state = 'sending', sent_at = now(), asked_at = now(),
         detail = NULL WHERE q.request_id = $1 AND q.state = 'recorded' AND {}",
        wanted()
    );
    Ok(tx.execute(&q, &[&request]).await? > 0)
}

/// The provider started nothing for the request, so it may be sent again.
pub(crate) async fn request_unsent(tx: &Transaction<'_>, request: Uuid) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE goals.forge_ci_requests SET state = 'recorded', sent_at = NULL
         WHERE request_id = $1 AND state = 'sending'",
        &[&request],
    )
    .await?;
    Ok(())
}

/// Keeps the run the provider named in its answer, which is still to be confirmed.
pub(crate) async fn request_named(
    tx: &Transaction<'_>,
    request: Uuid,
    run: i64,
) -> Result<(), StoreError> {
    let q = "UPDATE goals.forge_ci_requests SET provider_run = $2 WHERE request_id = $1";
    tx.execute(q, &[&request, &run]).await?;
    Ok(())
}

/// Settles a sent request with the provider's run and its attempt number. `wrong` says why the run is not its own.
pub(crate) async fn request_settled(
    tx: &Transaction<'_>,
    request: Uuid,
    (run, attempt): (i64, i32),
    wrong: Option<&str>,
) -> Result<(), StoreError> {
    let state = match wrong {
        Some(_) => State::Failed,
        None => State::Attached,
    };
    tx.execute(
        "UPDATE goals.forge_ci_requests SET state = $2, provider_run = $3, provider_attempt = $4,
         detail = $5, asked_at = now() WHERE request_id = $1 AND state = 'sending'",
        &[&request, &state.as_str(), &run, &attempt, &wrong],
    )
    .await?;
    Ok(())
}

/// Keeps why the request has not come further.
pub(crate) async fn request_waiting(
    tx: &Transaction<'_>,
    request: Uuid,
    why: &str,
) -> Result<(), StoreError> {
    let q =
        "UPDATE goals.forge_ci_requests SET detail = $2, asked_at = now() WHERE request_id = $1";
    tx.execute(q, &[&request, &why]).await?;
    Ok(())
}
