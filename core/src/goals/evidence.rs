//! Evidence on a to-do (lina#56): the person checks off several to-dos with evidence in one action.

use uuid::Uuid;

use super::{EndedBy, TodoId, lock, query_map, read, todo_close};
use crate::store::{StoreError, Transaction};

/// The listed to-dos the person may check off here, held as they are until the check commits: open, with evidence
/// the board shows (`goals.todo_evidence_shown`). A keyed to-do and an approval are answered on their own cards.
const CHECKABLE: &str = "SELECT w.todo_id FROM goals.todos w
    WHERE w.todo_id = ANY($1) AND w.state = 'open' AND w.once_key IS NULL AND w.approval IS NULL
        AND EXISTS (SELECT FROM goals.todo_evidence_shown(w.todo_id))
    FOR UPDATE OF w";

#[derive(Debug, PartialEq, Eq)]
pub enum TodosChecked {
    /// The listed to-dos, each ended by the person.
    Ended(Vec<TodoId>),
    /// This one is not an open to-do with evidence that the person ends by a check; none was ended.
    Refused(TodoId),
}

/// The person's one check on several to-dos with evidence: all of the listed ones end as the person's, or none does.
/// It ends no other to-do: one that asks the same as a listed one stays for its own card.
pub async fn todos_check(
    tx: &Transaction<'_>,
    todos: &[TodoId],
) -> Result<TodosChecked, StoreError> {
    lock(tx).await?;
    let mut listed: Vec<TodoId> = Vec::with_capacity(todos.len());
    for &todo in todos {
        if !listed.contains(&todo) {
            listed.push(todo);
        }
    }
    let ids: Vec<Uuid> = listed.iter().map(|t| t.0).collect();
    let checkable: Vec<Uuid> = query_map(tx, CHECKABLE, &[&ids], |row| row.get(0)).await?;
    for &todo in &listed {
        if !checkable.contains(&todo.0) || !read::todo_endable(tx, todo).await? {
            return Ok(TodosChecked::Refused(todo));
        }
    }
    for &todo in &listed {
        todo_close(tx, todo, Some(""), EndedBy::Person, None).await?;
    }
    Ok(TodosChecked::Ended(listed))
}
