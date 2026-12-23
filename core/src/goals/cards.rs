//! Cards on the owner's list, written in the caller's transaction.

use super::{EndedBy, NewTodo, OpenedBy, Revision, TodoId};
use crate::store::{AgentId, StoreError, Transaction};

const LINKING: &str = "linking";
const QUESTION: &str = "Which of these accounts are the same person?";
const BACKUP: &str = "backup:";
const BACKUP_FIX: &str =
    "Check that the folder is there and has room, then run `lina-core storage backup` once.";

pub(crate) async fn keeper(tx: &Transaction<'_>) -> Result<Option<AgentId>, StoreError> {
    Ok(super::person(tx).await?.lina_agent.map(AgentId::new))
}

pub(crate) async fn identity(tx: &Transaction<'_>) -> Result<Option<TodoId>, StoreError> {
    Ok(super::todos_raised(tx, LINKING).await?.first().copied())
}

pub(crate) async fn open_identity(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    material: &str,
) -> Result<(), StoreError> {
    let new = NewTodo {
        goal: None,
        task: None,
        what: QUESTION,
        why: "",
        recommend: "",
        material,
        once_key: Some(LINKING),
        options: &[],
        due: None,
        judgement: false,
        held: true,
        opened_by: OpenedBy::Agent,
    };
    super::todo_open(tx, keeper, new).await?;
    Ok(())
}

pub(crate) async fn update_identity(
    tx: &Transaction<'_>,
    todo: TodoId,
    remaining: Option<&str>,
) -> Result<(), StoreError> {
    if let Some(material) = remaining {
        let revision = Revision {
            what: QUESTION,
            why: "",
            recommend: "",
            material,
            options: &[],
        };
        super::todo_revise(tx, todo, revision).await?;
    } else {
        super::todo_close(tx, todo, None, EndedBy::Person, None).await?;
    }
    Ok(())
}

/// Tells the person that backups fail or are overdue, once for each `outage`: the id of the last good backup, which
/// changes only when one succeeds. Answers whether it is new.
pub(crate) async fn open_backup(
    tx: &Transaction<'_>,
    outage: i64,
    what: &str,
    why: &str,
) -> Result<bool, StoreError> {
    let key = format!("{BACKUP}{outage}");
    let Some(keeper) = keeper(tx).await? else {
        return Ok(false);
    };
    if super::exists(tx, "SELECT FROM goals.todos WHERE once_key = $1", &[&key]).await? {
        return Ok(false);
    }
    let new = NewTodo {
        goal: None,
        task: None,
        what,
        why,
        recommend: BACKUP_FIX,
        material: "",
        once_key: Some(&key),
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    Ok(super::todo_open(tx, &keeper, new).await?.is_some())
}

/// Closes the notice once a backup succeeded or backups are off.
pub(crate) async fn settle_backup(tx: &Transaction<'_>) -> Result<(), StoreError> {
    for todo in super::todos_raised(tx, BACKUP).await? {
        super::todo_close(tx, todo, None, EndedBy::Core, None).await?;
    }
    Ok(())
}
