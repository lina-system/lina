//! A note the goal session leaves for a running run (lina#1404). The poll that next renews the run's claim hands it to
//! the runner. A note changes no state, as a lease renewal changes none, so it appends no event.

use uuid::Uuid;

use super::{RunId, lock};
use crate::runner_tools;
use crate::store::{StoreError, Transaction};

const RUNNING: &str = "SELECT tool FROM work.runs WHERE run_id = $1 AND state = 'running'";

const LEAVE: &str =
    "INSERT INTO work.run_notes (note_id, run_id, words) VALUES (gen_random_uuid(), $1, $2)";

const HAND: &str = "WITH handed AS (
        UPDATE work.run_notes SET handed_at = now() WHERE run_id = ANY ($1) AND handed_at IS NULL
        RETURNING run_id, words, at)
    SELECT run_id, words FROM handed ORDER BY at";

/// What leaving a note did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Noted {
    Left,
    NotRunning,
    /// The run's tool cannot take a message while it runs.
    NoNotes(String),
}

/// Leaves `words` for the running run. Nothing is stored for a run that is not running or whose tool takes no note.
pub async fn run_note(
    transaction: &Transaction<'_>,
    run: RunId,
    words: &str,
) -> Result<Noted, StoreError> {
    lock(transaction).await?;
    let Some(row) = transaction.query_opt(RUNNING, &[&run.0]).await? else {
        return Ok(Noted::NotRunning);
    };
    let tool: String = row.get::<_, Option<String>>(0).unwrap_or_default();
    if !runner_tools::takes_notes(&tool) {
        return Ok(Noted::NoNotes(tool));
    }
    transaction.execute(LEAVE, &[&run.0, &words]).await?;
    Ok(Noted::Left)
}

/// Marks the notes of these runs that were not handed out yet as handed, and returns each as its run and words, in the
/// order they were left.
pub async fn run_notes_hand(
    transaction: &Transaction<'_>,
    runs: &[Uuid],
) -> Result<Vec<(Uuid, String)>, StoreError> {
    lock(transaction).await?;
    let rows = transaction.query(HAND, &[&runs]).await?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}
