//! A write outside a task's folder that the person allowed on its card (lina#403), stored by its target and not as
//! text: one target on one node, for the next run of one task (`permissions.write_grants`).
//!
//! The row opens with the card ([`ask`]). Only the person's own approve on that card grants it ([`card_ended`]), in
//! the transaction that records the answer; nothing reads the answer afterwards. The first run of the task claimed
//! after that takes it ([`take`]), and the node holds the run to its folders and that one target. A run claimed on
//! another node, a later run, and a run queued again after a lost one get no write.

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
const REOPEN_HELD: &str = "SELECT EXISTS (SELECT FROM permissions.write_grants w
    JOIN permissions.write_grants other ON other.task_id = w.task_id AND other.todo_id <> w.todo_id
    WHERE w.todo_id = $1 AND w.run_id IS NULL
        AND other.run_id IS NULL AND (other.ended_at IS NULL OR other.granted_at IS NOT NULL))";
const REOPENED: &str = "UPDATE permissions.write_grants SET ended_at = NULL, granted_at = NULL
    WHERE todo_id = $1 AND run_id IS NULL";
const TAKE: &str = "WITH taken AS (
        UPDATE permissions.write_grants SET run_id = $2, taken_at = now()
        WHERE task_id = $1 AND granted_at IS NOT NULL AND run_id IS NULL
        RETURNING node_id, target)
    SELECT target FROM taken WHERE node_id = $3";

/// A write a card asks for: the node it is on and the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub node: Uuid,
    pub target: String,
}

/// The target as the node will hold it: an absolute path below the root, with no `.` or `..` part.
pub fn target(raw: &str) -> Option<String> {
    let path = Path::new(raw.trim());
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) || raw.contains('\0') {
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

/// Whether reopening the card `todo` would give its task a second write pending: its write is not taken, and another
/// card of the task is unanswered or granted and not taken. A to-do that asks no write is never held.
pub async fn reopen_held(tx: &Transaction<'_>, todo: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(REOPEN_HELD, &[&todo]).await?.get(0))
}

/// A card reopened before a run took its write grants nothing until it ends on an approve again.
pub async fn reopened(tx: &Transaction<'_>, todo: Uuid) -> Result<(), StoreError> {
    tx.execute(REOPENED, &[&todo]).await?;
    Ok(())
}

/// Spends the task's granted write on `run`, the run just claimed, and gives the target when `node` is the one the
/// person allowed. A grant spent on a run of another node is gone all the same.
pub async fn take(
    tx: &Transaction<'_>,
    task: Uuid,
    run: Uuid,
    node: Uuid,
) -> Result<Option<String>, StoreError> {
    let rows = tx.query(TAKE, &[&task, &run, &node]).await?;
    Ok(match rows.as_slice() {
        [row] => Some(row.get(0)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_an_absolute_path_below_the_root_with_no_climbing() {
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
            ("", None),
        ] {
            assert_eq!(target(raw).as_deref(), want, "{raw:?}");
        }
    }
}
