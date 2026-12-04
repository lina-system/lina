//! The record of secret uses: one row for each item an agent used or changed. A row never changes and holds titles,
//! labels and ids only, never a value or anything taken from one.

use uuid::Uuid;

use super::RunId;
use crate::store::{StoreError, Transaction};

/// The row's agent is the goal's for a run and the turn's for a call.
const ADD: &str = "INSERT INTO work.secret_uses
        (agent, action, title, item, field, vault, shared_with, run_id, conversation_id, call_id)
    SELECT coalesce(
        (SELECT g.agent FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
         WHERE r.run_id = $7),
        (SELECT c.agent_id FROM memory.tool_calls c WHERE c.conversation_id = $8 AND c.call_id = $9)),
        $1, $2, $3, $4, $5, $6, $7, $8, $9";

/// What was done to the item. `Use`, `Add` and `Change` carry the field's label, `Share` the addresses.
#[derive(Clone, Copy, Debug)]
pub enum SecretAction<'a> {
    Use(&'a str),
    Add(&'a str),
    Change(&'a str),
    Archive,
    Delete,
    Share(&'a [String]),
}

/// Who the use is for: a run at its claim, or a tool call. A call id is unique within its conversation only.
#[derive(Clone, Copy, Debug)]
pub enum SecretBy<'a> {
    Run(RunId),
    Call { conversation: Uuid, call: &'a str },
}

#[derive(Clone, Copy, Debug)]
pub struct SecretUse<'a> {
    pub action: SecretAction<'a>,
    /// The item's title as the caller gave it.
    pub title: &'a str,
    /// The backend's id of the item.
    pub item: &'a str,
    pub vault: &'a str,
    pub by: SecretBy<'a>,
}

/// Records one use or change of an item. A use calls it before the value is handed over, a write after the backend
/// answered. For a call the transaction is bound to the call's agent. An unknown run or call is an error, so a use
/// that has no row hands no value.
pub async fn secret_use(
    transaction: &Transaction<'_>,
    row: SecretUse<'_>,
) -> Result<(), StoreError> {
    let (action, field, shared_with) = match row.action {
        SecretAction::Use(field) => ("use", Some(field), None),
        SecretAction::Add(field) => ("add", Some(field), None),
        SecretAction::Change(field) => ("change", Some(field), None),
        SecretAction::Archive => ("archive", None, None),
        SecretAction::Delete => ("delete", None, None),
        SecretAction::Share(addresses) => ("share", None, Some(addresses)),
    };
    let (run, conversation, call) = match row.by {
        SecretBy::Run(run) => (Some(run.0), None, None),
        SecretBy::Call { conversation, call } => (None, Some(conversation), Some(call)),
    };
    transaction
        .execute(
            ADD,
            &[
                &action,
                &row.title,
                &row.item,
                &field,
                &row.vault,
                &shared_with,
                &run,
                &conversation,
                &call,
            ],
        )
        .await?;
    Ok(())
}
