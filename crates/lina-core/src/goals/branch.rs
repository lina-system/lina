//! A code task's branch as the person's client reads it (lina#600): its repository, its name, the commit a run last
//! pushed, and the command that opens that commit on the person's own Mac.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use super::run::{self, NewRun, StartedBy};
use super::{Claim, Kind, RunId, TaskId, emit, lock, query_opt_col};
use crate::goals::drive;
use crate::store::{StoreError, Transaction};

const TASK_GOAL: &str = "SELECT goal_id FROM goals.tasks WHERE task_id = $1";
const TAKE: &str = "UPDATE goals.tasks SET branch_holder = 'owner'
    WHERE task_id = $1 AND repo IS NOT NULL AND state = 'planned' AND branch_holder = 'run' RETURNING goal_id";
const LIVE: &str = "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state IN ('queued', 'running')";
/// A run still waiting for its check keeps the task's one live run, so the branch goes back only after it.
const HANDABLE: &str = "SELECT t.brief, t.tool FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.branch_holder = 'owner' AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND (r.state IN ('queued', 'running', 'checking', 'unverified') OR r.push_until > now()))";
const HAND: &str = "UPDATE goals.tasks SET branch_holder = 'run' WHERE task_id = $1";
const PUSHING: &str = "SELECT r.head, t.goal_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND t.branch_holder = 'run' FOR UPDATE OF r";
const WINDOW: &str = "UPDATE goals.runs SET head = coalesce($2, head), push_claim = claim,
    push_until = now() + make_interval(secs => $3) WHERE run_id = $1";
/// The claim of the window, not of the run: a run the person took the branch from was cancelled and has no claim.
const PUSHED: &str = "WITH ended AS (SELECT r.run_id, r.head FROM goals.runs r WHERE r.run_id = $1 AND r.push_claim = $2
        FOR UPDATE)
    UPDATE goals.runs r SET head = coalesce($3, r.head), push_until = NULL, push_claim = NULL
    FROM ended, goals.tasks t WHERE r.run_id = ended.run_id AND t.task_id = r.task_id
    RETURNING t.goal_id, t.task_id, t.branch_holder = 'owner', ended.head IS DISTINCT FROM r.head";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Moved,
    Unknown,
    Refused,
}

async fn moved(tx: &Transaction<'_>, task: TaskId, hit: bool) -> Result<Moved, StoreError> {
    Ok(if hit {
        Moved::Moved
    } else if query_opt_col::<Uuid>(tx, TASK_GOAL, &[&task.0]).await?.is_some() {
        Moved::Refused
    } else {
        Moved::Unknown
    })
}

/// The person takes the branch: the task's queued or running run is cancelled, so its node is told to stop on its
/// next poll and its claim answers nothing any more.
pub async fn branch_take_over(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    lock(tx).await?;
    let Some(goal) = query_opt_col::<Uuid>(tx, TAKE, &[&task.0]).await? else {
        return moved(tx, task, false).await;
    };
    for row in tx.query(LIVE, &[&task.0]).await? {
        run::cancel(tx, RunId(row.get(0))).await?;
    }
    emit(tx, Kind::Task, task.0, Some(goal)).await?;
    Ok(Moved::Moved)
}

/// The person hands the branch back: one run, started by the person, is queued with the task's brief.
pub async fn branch_hand_back(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(HANDABLE, &[&task.0]).await? else {
        return moved(tx, task, false).await;
    };
    tx.execute(HAND, &[&task.0]).await?;
    let brief = drive::brief(tx, task, row.get::<_, &str>(0), None).await?;
    let new = NewRun {
        brief: &brief,
        started_by: StartedBy::Person,
        tool: row.get::<_, Option<&str>>(1),
    };
    let queued = run::run_queue(tx, task, new).await?;
    assert!(queued.is_some(), "HANDABLE holds every condition of the queue");
    Ok(Moved::Moved)
}

/// Whether the run that holds `claim` may push to its branch now; if so it opens a push window of `window`, within
/// which the node ends or gives up the push. `head` is the commit the run pushed last, kept as the run's head. A run
/// the person took the branch from was cancelled, so its claim answers `false`.
pub async fn run_may_push(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    head: Option<&str>,
    window: Duration,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(PUSHING, &[&run.0, &claim.0]).await? else {
        return Ok(false);
    };
    tx.execute(WINDOW, &[&run.0, &head, &window.as_secs_f64()]).await?;
    if head.is_some_and(|h| row.get::<_, Option<&str>>(0) != Some(h)) {
        emit(tx, Kind::Run, run.0, Some(row.get(1))).await?;
    }
    Ok(true)
}

/// The node's word that the push of the window given to `claim` ended, landed or not, with the commit the run's
/// branch is at as far as the node knows. It closes the window, so the person's hold of the branch is settled.
pub async fn run_pushed(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    head: Option<&str>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(PUSHED, &[&run.0, &claim.0, &head]).await? else {
        return Ok(false);
    };
    let (goal, task): (Uuid, Uuid) = (row.get(0), row.get(1));
    if row.get::<_, bool>(3) {
        emit(tx, Kind::Run, run.0, Some(goal)).await?;
    }
    if row.get::<_, bool>(2) {
        emit(tx, Kind::Task, task, Some(goal)).await?;
    }
    Ok(true)
}

pub fn name(task: Uuid) -> String {
    format!("lina/{task}")
}

/// The repository as the client may show it, or `None` when its text could carry a sign-in or is not one line: a
/// URL with a user or password, a query or a fragment, whitespace or a control character.
fn shown_repository(repo: &str) -> Option<&str> {
    let plain = !repo.is_empty()
        && !repo.contains(['?', '#'])
        && !repo.chars().any(|c| c.is_whitespace() || c.is_control());
    let signed_in = repo.split_once("://").is_some_and(|(_, rest)| {
        rest.split('/').next().is_some_and(|authority| authority.contains('@'))
    });
    (plain && !signed_in).then_some(repo)
}

pub fn commit(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Run in the person's clone of the repository: it fetches the branch and opens the commit in a new worktree next to
/// the clone, with a detached HEAD, so no local branch, other folder or uncommitted change is touched. It holds only
/// names the core made, never the repository's address.
fn open_command(task: Uuid, head: &str) -> String {
    let branch = name(task);
    let short = &task.simple().to_string()[..8];
    format!("git fetch origin {branch} && git worktree add --detach ../lina-{short} {head}")
}

/// `None` for a task with no repository. `open_command` is `None` until a run pushed, and whenever the repository
/// cannot be shown, so the client offers nothing to copy then.
pub fn of(task: Uuid, repo: Option<&str>, head: Option<&str>) -> Option<Value> {
    let repo = repo?;
    let repository = shown_repository(repo);
    let head = head.filter(|h| commit(h));
    let open_command = repository.and(head).map(|h| open_command(task, h));
    Some(json!({
        "repository": repository,
        "name": name(task),
        "head": head,
        "open_command": open_command,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_repository_that_could_carry_a_sign_in_is_not_shown_and_nothing_is_offered_to_copy() {
        let task = Uuid::from_u128(7);
        for repo in [
            "https://x-access-token:secret@example.com/owner/name.git",
            "https://secret@example.com/owner/name.git",
            "https://example.com/owner/name.git?token=secret",
            "https://example.com/owner/name.git#secret",
            "https://example.com/owner/na me.git",
            "https://example.com/owner/name.git\n; rm -rf ~",
            "/srv/git/name\u{1b}[2J.git",
            "",
        ] {
            let branch = of(task, Some(repo), Some(HEAD)).unwrap();
            assert_eq!(branch["repository"], Value::Null, "{repo:?}");
            assert_eq!(branch["open_command"], Value::Null, "{repo:?}");
            assert!(!branch.to_string().contains("secret"), "{branch}");
        }
    }

    #[test]
    fn a_plain_repository_is_shown_and_the_command_opens_the_pushed_commit_beside_the_clone() {
        let task = Uuid::from_u128(0xabcdef12_3456_4789_8abc_def012345678);
        for repo in [
            "https://example.com/owner/name.git",
            "git@example.com:owner/name.git",
            "ssh://git.example.com/owner/name.git",
            "/srv/git/name.git",
        ] {
            assert_eq!(
                of(task, Some(repo), Some(HEAD)).unwrap(),
                json!({
                    "repository": repo,
                    "name": "lina/abcdef12-3456-4789-8abc-def012345678",
                    "head": HEAD,
                    "open_command": format!(
                        "git fetch origin lina/abcdef12-3456-4789-8abc-def012345678 && \
                         git worktree add --detach ../lina-abcdef12 {HEAD}"
                    ),
                })
            );
        }
    }

    #[test]
    fn nothing_is_offered_before_a_push_or_for_a_head_that_is_no_commit_id() {
        let task = Uuid::from_u128(7);
        assert_eq!(of(task, None, Some(HEAD)), None);
        for head in [None, Some("main"), Some("0123; echo"), Some(&HEAD[..39])] {
            let branch = of(task, Some("/srv/git/name.git"), head).unwrap();
            assert_eq!((&branch["head"], &branch["open_command"]), (&Value::Null, &Value::Null));
        }
    }
}
