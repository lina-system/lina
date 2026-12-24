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
/// The person's branch starts at the last commit a run of the branch they take reported pushed, or the commit they
/// handed that branch back at when no run of it pushed. `branch_pushing` is the commit the last run that pushed was let
/// to push and never reported: origin may hold it, and only the person's clone can tell.
const TAKE: &str = "UPDATE goals.tasks t SET branch_holder = 'owner', branch_n = t.branch_n + 1,
        branch_start = coalesce((SELECT r.head FROM goals.runs r
            WHERE r.task_id = t.task_id AND r.branch_n = t.branch_n AND r.head IS NOT NULL
            ORDER BY r.attempt DESC LIMIT 1), t.branch_start),
        branch_pushing = (SELECT nullif(r.pushing, r.head) FROM goals.runs r
            WHERE r.task_id = t.task_id AND r.branch_n = t.branch_n AND (r.head IS NOT NULL OR r.pushing IS NOT NULL)
            ORDER BY r.attempt DESC LIMIT 1)
    WHERE t.task_id = $1 AND t.repo IS NOT NULL AND t.state = 'planned' AND t.branch_holder = 'run' RETURNING t.goal_id";
/// Every live run ends, also one being checked or waiting for a verdict: a verdict on the branch the person took must
/// not mark the task done under them.
const LIVE: &str = "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state IN ('queued', 'running', 'checking', 'unverified')";
/// A run still waiting for its check keeps the task's one live run, so the branch goes back only after it.
const HANDABLE: &str = "SELECT t.brief, t.tool, t.skills FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    WHERE t.task_id = $1 AND t.branch_holder = 'owner' AND t.state = 'planned' AND t.doer IS NULL AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = t.task_id
                      AND r.state IN ('queued', 'running', 'checking', 'unverified'))";
const HAND: &str = "UPDATE goals.tasks SET handed_head = $2 WHERE task_id = $1";
const UNHAND: &str = "UPDATE goals.tasks SET handed_head = NULL WHERE task_id = $1";
/// The run of a hand-back passes only with the commit the person handed back at, which gives the branch back to runs.
const PUSHING: &str = "SELECT r.head, t.goal_id, t.task_id, t.branch_holder = 'owner'
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND r.branch_n = t.branch_n
      AND (t.branch_holder = 'run' OR (r.started_by = 'person' AND t.handed_head = $3))
    FOR UPDATE OF r, t";
const HANDED: &str = "UPDATE goals.tasks SET branch_holder = 'run', branch_start = handed_head, handed_head = NULL WHERE task_id = $1";
const PUSHED: &str = "UPDATE goals.runs SET head = coalesce($2, head), pushing = coalesce($3, pushing) WHERE run_id = $1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Moved,
    Unknown,
    Refused,
}

async fn not_moved(tx: &Transaction<'_>, task: TaskId) -> Result<Moved, StoreError> {
    let known = query_opt_col::<Uuid>(tx, TASK_GOAL, &[&task.0])
        .await?
        .is_some();
    Ok(if known {
        Moved::Refused
    } else {
        Moved::Unknown
    })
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

/// The person hands their branch back at `head`, the commit they pushed it at: one run, started by the person, is queued
/// on it with the task's brief. The branch stays theirs until that run's node saw it on origin at exactly `head`
/// (`run_may_push`), so a branch of that name that is not theirs, or one they have not pushed yet, takes nothing from
/// them; the run ends and they hand it back again.
pub async fn branch_hand_back(
    tx: &Transaction<'_>,
    task: TaskId,
    head: &str,
) -> Result<Moved, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(HANDABLE, &[&task.0]).await? else {
        return not_moved(tx, task).await;
    };
    tx.execute(HAND, &[&task.0, &head]).await?;
    let skills: Vec<String> = row.get(2);
    let brief = drive::brief(row.get::<_, &str>(0), &skills);
    let new = NewRun {
        brief: &brief,
        started_by: StartedBy::Person,
        tool: row.get::<_, Option<&str>>(1),
    };
    // The queue also needs a model for the goal's agent; without one nothing is queued and the branch stays theirs.
    if run::run_queue(tx, task, new).await?.is_none() {
        tx.execute(UNHAND, &[&task.0]).await?;
        return Ok(Moved::Refused);
    }
    Ok(Moved::Moved)
}

/// Whether the run that holds `claim` may push to its branch now. `head` is the commit origin's branch is at as its
/// node saw it last, kept as the run's head, and `pushing` the commit it pushes next, kept until a take-over. A run
/// the person took the branch from was cancelled, so its claim answers `false`; the run of a hand-back passes once
/// `head` is the commit the person handed back at, and the branch is the runs' again from then.
pub async fn run_may_push(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    head: Option<&str>,
    pushing: Option<&str>,
) -> Result<bool, StoreError> {
    if pushing.is_some() && !crate::kits::code_write(crate::kits::Write::GitPush) {
        return Ok(false);
    }
    lock(tx).await?;
    let Some(row) = tx.query_opt(PUSHING, &[&run.0, &claim.0, &head]).await? else {
        return Ok(false);
    };
    let (goal, task): (Uuid, Uuid) = (row.get(1), row.get(2));
    if row.get::<_, bool>(3) {
        tx.execute(HANDED, &[&task]).await?;
        emit(tx, Kind::Task, task, Some(goal)).await?;
    }
    let moved = head.is_some_and(|h| row.get::<_, Option<&str>>(0) != Some(h));
    if moved || pushing.is_some() {
        tx.execute(PUSHED, &[&run.0, &head, &pushing]).await?;
    }
    if moved {
        emit(tx, Kind::Run, run.0, Some(goal)).await?;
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

/// Why the plan and the node refuse an address that [`carries_sign_in`]. It goes to the goal session, the run's end
/// and the node's log, so it names no part of the address.
pub const SIGN_IN_REFUSED: &str = "a repository address may hold no sign-in (a user, a password, a query or a fragment), because the task passes it on to its tool: leave the sign-in out of the address and sign the node in to Git instead";

/// The scheme of a URL, and its host with any user and password before it. Git over HTTP takes a further slash after
/// `://` and still signs in with what follows; after `file://` that slash begins the path.
fn authority(repo: &str) -> Option<(&str, &str)> {
    let (scheme, mut rest) = repo.split_once("://")?;
    if scheme != "file" {
        rest = rest.trim_start_matches('/');
    }
    Some((scheme, rest.split_once('/').map_or(rest, |(host, _)| host)))
}

/// Whether a task may not have this address (lina#2733): a URL with a password, a user, a query or a fragment. SSH signs
/// in with a key, so the user of an `ssh://` URL is only a name; so is the one of `git@host:path`, which is no URL.
pub fn carries_sign_in(repo: &str) -> bool {
    authority(repo).is_some_and(|(scheme, host)| {
        let user = host.rsplit_once('@').map(|(user, _)| user);
        // Git decodes the user, so an escaped colon splits off a password as well.
        let only_a_name = |user: &str| {
            scheme == "ssh" && !user.contains(':') && !user.to_ascii_lowercase().contains("%3a")
        };
        repo.contains(['?', '#']) || user.is_some_and(|user| !only_a_name(user))
    })
}

/// The repository as the client may show it, or `None` when its text could carry a sign-in or is not one line: a
/// URL with a user or password, a query or a fragment, whitespace or a control character. It hides more than
/// [`carries_sign_in`] refuses: also the user of an `ssh://` URL, and a path with `?` or `#`.
fn shown_repository(repo: &str) -> Option<&str> {
    let plain = !repo.is_empty()
        && !repo.contains(['?', '#'])
        && !repo.chars().any(|c| c.is_whitespace() || c.is_control());
    let user = authority(repo).is_some_and(|(_, host)| host.contains('@'));
    (plain && !user).then_some(repo)
}

/// A commit id as the public contract names one: 40 or 64 lowercase hex digits, as git prints it.
pub fn commit(head: &str) -> bool {
    matches!(head.len(), 40 | 64) && head.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A run's branch. `None` for a task with no repository. `open_command`, run in the person's clone, fetches the
/// branch and opens the run's last pushed commit in a new folder beside the clone with a detached HEAD, so no local
/// branch, other folder or uncommitted change is touched. It holds only names the core made, never the repository's
/// address, and is `None` until a run pushed and whenever the repository cannot be shown.
pub fn of(task: Uuid, n: i32, repo: Option<&str>, head: Option<&str>) -> Option<Value> {
    let repository = shown_repository(repo?);
    let (name, head) = (name(task, n), head.filter(|h| commit(h)));
    let open_command = repository.and(head).map(|head| {
        format!(
            "git fetch origin {name} && git worktree add --detach {} {head}",
            folder(task, n)
        )
    });
    Some(
        json!({"repository": repository, "name": name, "head": head, "open_command": open_command}),
    )
}

/// The branch the person holds. `start` is the last commit a run of the branch they took reported pushed: an origin
/// ref the node read after a push or a clone, never a local commit. `unconfirmed` is a commit a run was let to push
/// before the take-over and never reported: origin took it or not, and the core cannot read origin. `start_command`,
/// run in the person's clone, fetches the branch they took and makes theirs in a new folder beside the clone, at
/// `unconfirmed` when origin's branch holds it and at `start` otherwise, so a push origin took before the take-over
/// is not lost and a write the core never let through is never where they start. It writes nothing to the remote: the
/// person pushes their branch themselves. It is `None` when no run pushed before the take-over or the repository
/// cannot be shown.
pub fn owner(
    task: Uuid,
    n: i32,
    repo: Option<&str>,
    start: Option<&str>,
    unconfirmed: Option<&str>,
) -> Value {
    let (name, start, unconfirmed) = (
        name(task, n),
        start.filter(|s| commit(s)),
        unconfirmed.filter(|u| commit(u)),
    );
    let start_command = repo.and_then(shown_repository).and_then(|_| {
        let make = format!("git fetch origin {} && ", self::name(task, n - 1));
        let add = format!("git worktree add -b {name} {}", folder(task, n));
        let holds = |u: &str| format!("git merge-base --is-ancestor {u} FETCH_HEAD");
        match (start, unconfirmed) {
            (Some(s), Some(u)) => Some(format!(
                "{make}at=$({} 2>/dev/null && echo {u} || echo {s}) && {add} \"$at\"",
                holds(u)
            )),
            (None, Some(u)) => Some(format!("{make}{} && {add} {u}", holds(u))),
            (Some(s), None) => Some(format!("{make}{add} {s}")),
            (None, None) => None,
        }
    });
    json!({"name": name, "start": start, "unconfirmed": unconfirmed, "start_command": start_command})
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const LATER: &str = "89abcdef0123456789abcdef0123456789abcdef";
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
            let held = owner(TASK, 2, Some(repo), Some(HEAD), Some(LATER));
            assert_eq!(
                (
                    &branch["repository"],
                    &branch["open_command"],
                    &held["start_command"]
                ),
                (&Value::Null, &Value::Null, &Value::Null),
                "{repo:?}"
            );
            assert!(
                !branch.to_string().contains("secret") && !held.to_string().contains("secret"),
                "{branch} {held}"
            );
        }
    }

    /// Every sign-in here is made up.
    #[test]
    fn an_address_with_a_sign_in_is_refused_and_is_never_one_the_client_shows() {
        for repo in [
            "https://someone:secret@example.com/owner/name.git",
            "https://secret@example.com/owner/name.git",
            "https://:secret@example.com/owner/name.git",
            "https://some@one:secret@example.com/owner/name.git",
            "https://secret@example.com",
            "https:///someone:secret@example.com/owner/name.git",
            "https:///secret@example.com/owner/name.git",
            "https:////someone:secret@example.com/owner/name.git",
            "other::https:///someone:secret@example.com/owner/name.git",
            "https://example.com/owner/name.git?token=secret",
            "https://example.com/owner/name.git#secret",
            "https://example.com?token=secret",
            "file:///srv/git/name.git?token=secret",
            "ssh://git:secret@example.com/owner/name.git",
            "ssh://git%3Asecret@example.com/owner/name.git",
            "ssh://git@example.com/owner/name.git?token=secret",
            "other::https://someone:secret@example.com/owner/name.git",
        ] {
            assert!(carries_sign_in(repo), "{repo}");
            assert_eq!(shown_repository(repo), None, "{repo}");
        }
        for (repo, shown) in [
            ("https://example.com/owner/name.git", true),
            ("https://example.com:8443/@owner/name.git", true),
            ("ssh://example.com/owner/name.git", true),
            ("git@example.com:owner/name.git", true),
            ("/srv/git/name.git", true),
            ("file:///srv/git/name.git", true),
            ("file:///a@b/name.git", true),
            ("ssh://git@example.com:22/owner/name.git", false),
            ("/srv/git/what?/name#1.git", false),
        ] {
            assert!(!carries_sign_in(repo), "{repo}");
            assert_eq!(shown_repository(repo).is_some(), shown, "{repo}");
        }
    }

    #[test]
    fn each_take_over_names_a_new_branch_and_the_commands_open_it_beside_the_clone() {
        for repo in [
            "https://example.com/owner/name.git",
            "git@example.com:owner/name.git",
            "/srv/git/name.git",
        ] {
            assert_eq!(
                of(TASK, 1, Some(repo), Some(HEAD)).unwrap(),
                json!({
                    "repository": repo,
                    "name": "lina/abcdef12-3456-4789-8abc-def012345678",
                    "head": HEAD,
                    "open_command": format!("git fetch origin lina/abcdef12-3456-4789-8abc-def012345678 && git worktree add --detach ../lina-abcdef12 {HEAD}"),
                })
            );
            let (taken, add) = (
                "git fetch origin lina/abcdef12-3456-4789-8abc-def012345678",
                "git worktree add -b lina/abcdef12-3456-4789-8abc-def012345678-2 ../lina-abcdef12-2",
            );
            assert_eq!(
                owner(TASK, 2, Some(repo), Some(HEAD), None),
                json!({"name": "lina/abcdef12-3456-4789-8abc-def012345678-2", "start": HEAD, "unconfirmed": null, "start_command": format!("{taken} && {add} {HEAD}")})
            );
            assert_eq!(
                owner(TASK, 2, Some(repo), Some(HEAD), Some(LATER))["start_command"],
                json!(format!(
                    "{taken} && at=$(git merge-base --is-ancestor {LATER} FETCH_HEAD 2>/dev/null && echo {LATER} || echo {HEAD}) && {add} \"$at\""
                ))
            );
            assert_eq!(
                owner(TASK, 2, Some(repo), None, Some(LATER))["start_command"],
                json!(format!(
                    "{taken} && git merge-base --is-ancestor {LATER} FETCH_HEAD && {add} {LATER}"
                ))
            );
        }
        assert_eq!(
            of(TASK, 3, Some("/srv/git/name.git"), None).unwrap()["name"],
            json!("lina/abcdef12-3456-4789-8abc-def012345678-3")
        );
    }

    #[test]
    fn nothing_is_offered_before_a_push_or_for_a_head_that_is_no_commit_id() {
        assert_eq!(of(TASK, 1, None, Some(HEAD)), None);
        let upper = HEAD.to_uppercase();
        for head in [
            None,
            Some("main"),
            Some("0123; echo"),
            Some(&HEAD[..39]),
            Some(upper.as_str()),
        ] {
            let branch = of(TASK, 1, Some("/srv/git/name.git"), head).unwrap();
            let held = owner(TASK, 2, Some("/srv/git/name.git"), head, head);
            assert_eq!(
                (
                    &branch["head"],
                    &branch["open_command"],
                    &held["start"],
                    &held["unconfirmed"],
                    &held["start_command"]
                ),
                (
                    &Value::Null,
                    &Value::Null,
                    &Value::Null,
                    &Value::Null,
                    &Value::Null
                )
            );
        }
    }
}
