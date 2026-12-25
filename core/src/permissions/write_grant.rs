//! A write outside a task's folder that the person allowed on its card (lina#403), stored by its target and not as
//! text: one target on one node, for the next run of one task (`permissions.write_grants`).
//!
//! The row opens with the card ([`ask`]). Only the person's own approve on that card grants it ([`card_ended`]), in
//! the transaction that records the answer. Only the named node can claim the task until that claim commits.
//! A later run, including one queued again after a lost claim, gets no write.

use std::path::{Component, Path};

use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

/// A card still unanswered, or a grant no run took yet: a task asks for one write at a time.
const PENDING: &str = "SELECT EXISTS (SELECT FROM permissions.write_grants
    WHERE task_id = $1 AND run_id IS NULL AND (ended_at IS NULL OR granted_at IS NOT NULL))";
const ASK: &str =
    "INSERT INTO permissions.write_grants (todo_id, agent_id, task_id, node_id, target)
    VALUES ($1, $2, $3, $4, $5)";
const ENDED: &str = "UPDATE permissions.write_grants
    SET ended_at = now(), granted_at = CASE WHEN $2 THEN now() END
    WHERE todo_id = $1 AND ended_at IS NULL AND run_id IS NULL";
/// Whether reopening the card would give its task a second write pending: its write is not taken, and another card of the
/// task is unanswered or granted and not taken. A to-do that asks no write is never held.
macro_rules! reopen_held {
    ($row:literal) => {
        concat!(
            "EXISTS (SELECT FROM permissions.write_grants own
                JOIN permissions.write_grants pending ON pending.task_id = own.task_id AND pending.todo_id <> own.todo_id
                WHERE own.todo_id = ",
            $row,
            "todo_id AND own.run_id IS NULL
                    AND pending.run_id IS NULL AND (pending.ended_at IS NULL OR pending.granted_at IS NOT NULL))"
        )
    };
}
pub(crate) use reopen_held;
const REOPENED: &str = "UPDATE permissions.write_grants SET ended_at = NULL, granted_at = NULL
    WHERE todo_id = $1 AND run_id IS NULL";
const TAKE: &str = "UPDATE permissions.write_grants SET run_id = $2, taken_at = now()
    WHERE task_id = $1 AND node_id = $3 AND granted_at IS NOT NULL AND run_id IS NULL
    RETURNING target";
const OPEN_TODOS: &str = "SELECT todo_id FROM permissions.write_grants
    WHERE task_id = ANY($1) AND run_id IS NULL AND ended_at IS NULL";
const REVOKE_UNTAKEN: &str = "UPDATE permissions.write_grants
    SET ended_at = coalesce(ended_at, now()), granted_at = NULL
    WHERE task_id = ANY($1) AND run_id IS NULL AND (ended_at IS NULL OR granted_at IS NOT NULL)";

pub(crate) fn allows_claim_sql(task: &str, node: &str, run: &str) -> String {
    format!(
        "NOT EXISTS (SELECT FROM permissions.write_grants w
            WHERE w.task_id = {task} AND w.granted_at IS NOT NULL
              AND (w.run_id IS NULL OR (w.run_id = {run}.run_id AND {run}.started_runtime IS NULL))
              AND w.node_id <> {node})"
    )
}

/// A write a card asks for: the node it is on and the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub node: Uuid,
    pub target: String,
}

/// The target as the node will hold it: an absolute path below the root on one line, with no `.` or `..` part. A run's
/// prompt names it, so it may not bring a line of its own there.
pub fn target(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let path = Path::new(raw);
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir)
        || raw.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    let names: Vec<&str> = parts
        .map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (!names.is_empty()).then(|| format!("/{}", names.join("/")))
}

/// Whether `task` has a write asked and unanswered, or allowed and not taken by a run yet.
pub async fn pending(tx: &Transaction<'_>, task: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(PENDING, &[&task]).await?.get(0))
}

/// Opens the row of the card `todo` that asks for `write` in the next run of `task`. It grants nothing yet.
pub async fn ask(
    tx: &Transaction<'_>,
    agent: &AgentId,
    todo: Uuid,
    task: Uuid,
    write: &Write,
) -> Result<(), StoreError> {
    tx.execute(
        ASK,
        &[&todo, &agent.as_str(), &task, &write.node, &write.target],
    )
    .await?;
    Ok(())
}

/// The card `todo` ended. Its write is granted only when the person's own approve ended it while its task was still
/// planned (`approved`); any other ending grants nothing.
pub async fn card_ended(
    tx: &Transaction<'_>,
    todo: Uuid,
    approved: bool,
) -> Result<(), StoreError> {
    tx.execute(ENDED, &[&todo, &approved]).await?;
    Ok(())
}

/// A card reopened before a run took its write grants nothing until it ends on an approve again.
pub async fn reopened(tx: &Transaction<'_>, todo: Uuid) -> Result<(), StoreError> {
    tx.execute(REOPENED, &[&todo]).await?;
    Ok(())
}

pub(crate) async fn granted_target(
    tx: &Transaction<'_>,
    task: Uuid,
    run: Uuid,
    node: Uuid,
    target: Option<&str>,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT target FROM permissions.write_grants
         WHERE task_id=$1 AND run_id=$2 AND node_id=$3 AND granted_at IS NOT NULL
           AND ($4::text IS NULL OR target=$4) LIMIT 1",
            &[&task, &run, &node, &target],
        )
        .await?
        .map(|row| row.get(0)))
}

/// Called in the claim transaction so a rollback leaves the write available.
pub async fn take(
    tx: &Transaction<'_>,
    task: Uuid,
    run: Uuid,
    node: Uuid,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(TAKE, &[&task, &run, &node])
        .await?
        .map(|row| row.get(0)))
}

/// Open write-grant card IDs for `tasks` whose grant has not yet been taken by a run.
pub async fn open_todos(tx: &Transaction<'_>, tasks: &[Uuid]) -> Result<Vec<Uuid>, StoreError> {
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    Ok(tx
        .query(OPEN_TODOS, &[&tasks])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

/// Revokes unanswered or approved-but-untaken write grants for `tasks` (e.g. when a goal changes hands).
pub async fn revoke_untaken(tx: &Transaction<'_>, tasks: &[Uuid]) -> Result<(), StoreError> {
    if tasks.is_empty() {
        return Ok(());
    }
    tx.execute(REVOKE_UNTAKEN, &[&tasks]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_an_absolute_path_below_the_root_with_no_climbing_and_no_second_line() {
        for (raw, want) in [
            ("/srv/site/index.html", Some("/srv/site/index.html")),
            (" /srv/site/ ", Some("/srv/site")),
            ("/srv//site", Some("/srv/site")),
            ("/srv/./site", Some("/srv/site")),
            ("/", None),
            ("srv/site", None),
            ("~/site", None),
            ("/srv/../etc", None),
            ("/srv/\0x", None),
            ("/srv/a\nb", None),
            ("/srv/a\u{2028}b", None),
            ("", None),
        ] {
            assert_eq!(target(raw).as_deref(), want, "{raw:?}");
        }
    }
}
