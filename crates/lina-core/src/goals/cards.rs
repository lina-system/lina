//! Cards on the owner's list, written in the caller's transaction.

use super::{EndedBy, NewTodo, OpenedBy, Revision, TodoId};
use crate::store::{AgentId, StoreError, Transaction};

const LINKING: &str = "linking";
const QUESTION: &str = "Which of these accounts are the same person?";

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
