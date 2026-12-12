//! A code task's branch (lina#600): which side holds it, the name each side works on, and what the person's client
//! reads of it. Every take-over starts a new name (`branch_n`), and a run pushes only to the name of the `branch_n` it
//! was queued with, so a run the person took the branch from can never write to the branch the person holds.

use serde_json::{Value, json};
use uuid::Uuid;

use super::run::{self, NewRun, StartedBy};
use super::{Claim, Kind, RunId, TaskId, emit, lock, query_opt_col};
use crate::goals::drive;
use crate::store::{StoreError, Transaction};

const TASK_GOAL: &str = "SELECT goal_id FROM goals.tasks WHERE task_id = $1";
/// The person's branch starts at the last commit a run of the branch they take reported pushed, or where the branch
/// they handed back started when no run of it pushed.
const TAKE: &str = "UPDATE goals.tasks t SET branch_holder = 'owner', branch_n = t.branch_n + 1,
        branch_start = coalesce((SELECT r.head FROM goals.runs r
            WHERE r.task_id = t.task_id AND r.branch_n = t.branch_n AND r.head IS NOT NULL
            ORDER BY r.attempt DESC LIMIT 1), t.branch_start)
    WHERE t.task_id = $1 AND t.repo IS NOT NULL AND t.state = 'planned' AND t.branch_holder = 'run' RETURNING t.goal_id";
/// Every live run ends, also one being checked or waiting for a verdict: a verdict on the branch the person took must
/// not mark the task done under them.
const LIVE: &str =
    "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state IN ('queued', 'running', 'checking', 'unverified')";
/// A run still waiting for its check keeps the task's one live run, so the branch goes back only after it.
const HANDABLE: &str = "SELECT t.brief, t.tool FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.branch_holder = 'owner' AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND r.state IN ('queued', 'running', 'checking', 'unverified'))";
const HAND: &str = "UPDATE goals.tasks SET branch_holder = 'run' WHERE task_id = $1";
const PUSHING: &str = "SELECT r.head, t.goal_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND t.branch_holder = 'run'
      AND r.branch_n = t.branch_n FOR UPDATE OF r";
const PUSHED: &str = "UPDATE goals.runs SET head = $2 WHERE run_id = $1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Moved,
    Unknown,
    Refused,
}

async fn not_moved(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    let known = query_opt_col::<Uuid>(tx, TASK_GOAL, &[&task.0]).await?.is_some();
    Ok(if known { Moved::Refused } else { Moved::Unknown })
}

/// The person takes the branch: a new branch name is theirs, and the task's live run is cancelled, so its node is told
/// to stop on its next poll, its claim answers nothing any more, and no check or verdict of it lands.
pub async fn branch_take_over(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    lock(tx).await?;
    let Some(goal) = query_opt_col::<Uuid>(tx, TAKE, &[&task.0]).await? else {
        return not_moved(tx, task).await;
    };
    for row in tx.query(LIVE, &[&task.0]).await? {
        run::cancel_taken(tx, RunId(row.get(0))).await?;
    }
    emit(tx, Kind::Task, task.0, Some(goal)).await?;
    Ok(Moved::Moved)
}

/// The person hands their branch back: one run, started by the person, is queued on it with the task's brief.
pub async fn branch_hand_back(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(HANDABLE, &[&task.0]).await? else {
        return not_moved(tx, task).await;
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

/// Whether the run that holds `claim` may push to its branch now. `head` is the commit the run pushed last, kept as
/// the run's head. A run the person took the branch from was cancelled, so its claim answers `false`.
pub async fn run_may_push(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    head: Option<&str>,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(PUSHING, &[&run.0, &claim.0]).await? else {
        return Ok(false);
    };
    if let Some(head) = head
        && row.get::<_, Option<&str>>(0) != Some(head)
    {
        tx.execute(PUSHED, &[&run.0, &head]).await?;
        emit(tx, Kind::Run, run.0, Some(row.get(1))).await?;
    }
    Ok(true)
}

/// The branch of generation `n`: `lina/<task id>` first, as runs always had, then `lina/<task id>-<n>`.
pub fn name(task: Uuid, n: i32) -> String {
    if n == 1 {
        format!("lina/{task}")
    } else {
        format!("lina/{task}-{n}")
    }
}

/// The folder beside the person's clone that a command opens the branch of generation `n` in.
fn folder(task: Uuid, n: i32) -> String {
    let short = &task.simple().to_string()[..8];
    if n == 1 {
        format!("../lina-{short}")
    } else {
        format!("../lina-{short}-{n}")
    }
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

/// A run's branch. `None` for a task with no repository. `open_command`, run in the person's clone, fetches the
/// branch and opens the run's last pushed commit in a new folder beside the clone with a detached HEAD, so no local
/// branch, other folder or uncommitted change is touched. It holds only names the core made, never the repository's
/// address, and is `None` until a run pushed and whenever the repository cannot be shown.
pub fn of(task: Uuid, n: i32, repo: Option<&str>, head: Option<&str>) -> Option<Value> {
    let repository = shown_repository(repo?);
    let (name, head) = (name(task, n), head.filter(|h| commit(h)));
    let open_command = repository.and(head).map(|head| {
        format!("git fetch origin {name} && git worktree add --detach {} {head}", folder(task, n))
    });
    Some(json!({"repository": repository, "name": name, "head": head, "open_command": open_command}))
}

/// The branch the person holds. `start` is the last commit a run of the branch they took reported pushed: an origin
/// ref the node read after a push or a clone, never a local commit. `start_command`, run in the person's clone, makes
/// their branch at `start` in a new folder beside the clone and writes nothing to the remote: the person pushes it
/// themselves, and a hand-back starts only from what they pushed. It is `None` when no run pushed before the
/// take-over or the repository cannot be shown.
pub fn owner(task: Uuid, n: i32, repo: Option<&str>, start: Option<&str>) -> Value {
    let (name, start) = (name(task, n), start.filter(|s| commit(s)));
    let start_command = repo.and_then(shown_repository).and(start).map(|start| {
        let folder = folder(task, n);
        format!("git fetch origin && git worktree add -b {name} {folder} {start}")
    });
    json!({"name": name, "start": start, "start_command": start_command})
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const TASK: Uuid = Uuid::from_u128(0xabcdef12_3456_4789_8abc_def012345678);

    #[test]
    fn a_repository_that_could_carry_a_sign_in_is_not_shown_and_nothing_is_offered_to_copy() {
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
            let branch = of(TASK, 1, Some(repo), Some(HEAD)).unwrap();
            let held = owner(TASK, 2, Some(repo), Some(HEAD));
            assert_eq!((&branch["repository"], &branch["open_command"], &held["start_command"]), (&Value::Null, &Value::Null, &Value::Null), "{repo:?}");
            assert!(!branch.to_string().contains("secret") && !held.to_string().contains("secret"), "{branch} {held}");
        }
    }

    #[test]
    fn each_take_over_names_a_new_branch_and_the_commands_open_it_beside_the_clone() {
        for repo in ["https://example.com/owner/name.git", "git@example.com:owner/name.git", "/srv/git/name.git"] {
            assert_eq!(
                of(TASK, 1, Some(repo), Some(HEAD)).unwrap(),
                json!({
                    "repository": repo,
                    "name": "lina/abcdef12-3456-4789-8abc-def012345678",
                    "head": HEAD,
                    "open_command": format!("git fetch origin lina/abcdef12-3456-4789-8abc-def012345678 && git worktree add --detach ../lina-abcdef12 {HEAD}"),
                })
            );
            assert_eq!(
                owner(TASK, 2, Some(repo), Some(HEAD)),
                json!({
                    "name": "lina/abcdef12-3456-4789-8abc-def012345678-2",
                    "start": HEAD,
                    "start_command": format!("git fetch origin && git worktree add -b lina/abcdef12-3456-4789-8abc-def012345678-2 ../lina-abcdef12-2 {HEAD}"),
                })
            );
        }
        assert_eq!(of(TASK, 3, Some("/srv/git/name.git"), None).unwrap()["name"], json!("lina/abcdef12-3456-4789-8abc-def012345678-3"));
    }

    #[test]
    fn nothing_is_offered_before_a_push_or_for_a_head_that_is_no_commit_id() {
        assert_eq!(of(TASK, 1, None, Some(HEAD)), None);
        for head in [None, Some("main"), Some("0123; echo"), Some(&HEAD[..39])] {
            let branch = of(TASK, 1, Some("/srv/git/name.git"), head).unwrap();
            let held = owner(TASK, 2, Some("/srv/git/name.git"), head);
            assert_eq!((&branch["head"], &branch["open_command"], &held["start"], &held["start_command"]), (&Value::Null, &Value::Null, &Value::Null, &Value::Null));
        }
    }
}
