//! Items of an external tracker kept as to-dos (lina#1138): one to-do for each key of its keeper, open or closed.

use super::{EndedBy, Kind, NewTodo, TodoId, event, exec, lock, query_col, todo_close, todo_open};
use crate::store::{AgentId, StoreError, Transaction};

const KNOWN: &str = "SELECT todo_id, external_revision, external_state FROM goals.todos
    WHERE keeper = $1 AND import_key = $2";
/// A due day moved here since the last import stays.
const APPLY: &str = "UPDATE goals.todos SET what = $2,
        due = CASE WHEN due IS NOT DISTINCT FROM import_due THEN $3::text::date ELSE due END,
        import_due = $3::text::date, import_key = $4, external_revision = $5, external_ref = $6, external_state = $7,
        milestone = $8, labels = $9
    WHERE todo_id = $1";
const EVIDENCE: &str = "SELECT EXISTS (SELECT FROM goals.todo_evidence WHERE todo_id = $1)";
/// Only a to-do the import closed: the person's own end stays.
const REOPEN: &str =
    "UPDATE goals.todos SET state = 'open', ended_by = NULL, note = NULL, state_at = now()
    WHERE todo_id = $1 AND state = 'done' AND ended_by = 'core' AND answer IS NULL";

/// The item's status in its tracker. It is never a verdict on a goal or a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalState {
    Open,
    Closed,
}

impl ExternalState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

/// What the source says of an item. `once_key` is the caller's name for it and is never the to-do's internal key.
#[derive(Clone, Copy, Debug, Default)]
pub struct External<'a> {
    pub once_key: Option<&'a str>,
    pub revision: Option<i64>,
    pub reference: Option<&'a str>,
    pub state: Option<ExternalState>,
    pub milestone: Option<&'a str>,
    pub labels: &'a [String],
}

/// Opens `new` with what its source says, or brings the to-do its key already names up to a newer revision. Returns
/// whether it was opened. Any other delivery of a known key, an older one or one without a revision, changes nothing.
pub async fn todo_import(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    new: NewTodo<'_>,
    external: External<'_>,
) -> Result<(TodoId, bool), StoreError> {
    lock(tx).await?;
    let known = match external.once_key {
        Some(key) => tx.query_opt(KNOWN, &[&keeper.as_str(), &key]).await?,
        None => None,
    };
    let (todo, was) = match &known {
        Some(row) => {
            let todo = TodoId(row.get(0));
            if external.revision <= row.get::<_, Option<i64>>(1) {
                return Ok((todo, false));
            }
            event(tx, Kind::Todo, todo.0).await?;
            (todo, row.get::<_, Option<&str>>(2))
        }
        None => {
            let opened = todo_open(tx, keeper, new).await?;
            (opened.expect("a to-do with no once_key always opens"), None)
        }
    };
    let state = external.state.map(ExternalState::as_str);
    exec(
        tx,
        APPLY,
        &[
            &todo.0,
            &new.what,
            &new.due.map(|d| d.to_string()),
            &external.once_key,
            &external.revision,
            &external.reference,
            &state,
            &external.milestone,
            &external.labels,
        ],
    )
    .await?;
    // The to-do follows the source only when the source's own state moved, so a reopened to-do stays open.
    if state != was {
        match external.state {
            // Only the person ends a to-do with evidence (lina#56).
            Some(ExternalState::Closed) if !query_col(tx, EVIDENCE, &[&todo.0]).await? => {
                todo_close(tx, todo, None, EndedBy::Core, None).await?;
            }
            Some(ExternalState::Open) => exec(tx, REOPEN, &[&todo.0]).await?,
            _ => {}
        }
    }
    Ok((todo, known.is_none()))
}
