//! The person's answers on a task and the runs they reached (lina#1058). A run starts from the answers written into
//! its brief. An answer the person gives later reaches a running run that takes notes as a note on the next poll,
//! and the node's end report says which notes the run took in. The core accepts no run that ends with an answer it
//! has not read, and every answer is in the brief of the next run of the task, so none is lost and none reaches a run
//! twice.

use uuid::Uuid;

use super::{Claim, RunId, TaskId, exec, node_tools, query_col, query_map};
use crate::store::{StoreError, Transaction};

/// One answer of the person on a to-do of the task: the brief's `ANSWERS` without the ones that went ahead by default
/// or that an agent recorded, and without approval cards (an outward act, a write outside the task's folder), which
/// the core holds to what they approve and the run never reads as words.
macro_rules! person_answer {
    () => {
        "w.state = 'done' AND w.ended_by = 'person' AND w.answer IS NOT NULL AND w.answer <> ''
            AND w.approval IS NULL AND NOT coalesce(w.once_key LIKE 'question:%:approval:%', false)"
    };
}

/// An answer the run started from (in its brief) or read: any other answer of its task is unread.
macro_rules! seen {
    () => {
        "EXISTS (SELECT FROM goals.run_answers a WHERE a.run_id = r.run_id AND a.todo_id = w.todo_id
            AND a.answered_at = w.state_at AND (a.via = 'brief' OR a.read_at IS NOT NULL))"
    };
}

/// The receipt of one version of an answer: a note carries it, and the node gives it back once the run took the note
/// in. A later answer on the same to-do has another receipt, so reading the earlier note never reads it.
macro_rules! receipt {
    ($todo:literal, $at:literal) => {
        concat!(
            "md5(",
            $todo,
            "::text || ':' || extract(epoch FROM ",
            $at,
            ")::text)::uuid"
        )
    };
}

const BRIEF: &str = concat!(
    "INSERT INTO goals.run_answers (run_id, todo_id, answered_at, via)
    SELECT $1, w.todo_id, w.state_at, 'brief' FROM goals.todos w WHERE w.task_id = $2 AND ",
    person_answer!()
);
/// The answers written again into the brief of a resumed run, before its claim marks them reached.
const BRIEF_AGAIN: &str = concat!(
    "INSERT INTO goals.run_answers (run_id, todo_id, answered_at, via)
    SELECT $1, w.todo_id, w.state_at, 'brief' FROM goals.todos w WHERE w.task_id = $2 AND ",
    person_answer!(),
    " ON CONFLICT (run_id, todo_id) DO UPDATE SET answered_at = EXCLUDED.answered_at, via = 'brief',
        reached_at = NULL, read_at = NULL"
);
const RUN_BRIEF: &str = "UPDATE goals.runs SET brief = $2 WHERE run_id = $1";
const CLAIMED: &str = "UPDATE goals.run_answers SET reached_at = now(), read_at = now()
    WHERE run_id = $1 AND via = 'brief' AND reached_at IS NULL";
const TOOLS: &str = "SELECT run_id, coalesce(tool, '') FROM goals.runs WHERE run_id = ANY ($1) AND state = 'running'";
/// A note handed under an earlier claim of the same run and never read is handed again: the run waited for its usage
/// limit and was claimed anew.
const HAND: &str = concat!(
    "WITH due AS (
        SELECT r.run_id, w.todo_id, w.state_at, w.what, w.answer FROM goals.runs r JOIN goals.todos w USING (task_id)
        WHERE r.run_id = ANY ($1) AND r.state = 'running' AND ",
    person_answer!(),
    " AND NOT ",
    seen!(),
    " AND NOT EXISTS (SELECT FROM goals.run_answers a WHERE a.run_id = r.run_id AND a.todo_id = w.todo_id
            AND a.answered_at = w.state_at AND a.reached_at >= r.state_at)),
    handed AS (
        INSERT INTO goals.run_answers (run_id, todo_id, answered_at, via, reached_at)
        SELECT run_id, todo_id, state_at, 'note', now() FROM due
        ON CONFLICT (run_id, todo_id) DO UPDATE SET answered_at = EXCLUDED.answered_at, via = 'note',
            reached_at = EXCLUDED.reached_at, read_at = NULL)
    SELECT run_id, ",
    receipt!("todo_id", "state_at"),
    ", what, answer FROM due ORDER BY state_at, todo_id"
);
/// Only a note handed under the claim that reports it is read, and only the version of the answer it carried: a claim
/// that no longer holds the run reads nothing, and a receipt of an answer the person has since replaced reads nothing.
const READ: &str = concat!(
    "UPDATE goals.run_answers a SET read_at = now() FROM goals.runs r
    WHERE a.run_id = $1 AND r.run_id = a.run_id AND r.claim = $2 AND r.state = 'running' AND ",
    receipt!("a.todo_id", "a.answered_at"),
    " = ANY ($3) AND a.via = 'note' AND a.read_at IS NULL AND a.reached_at >= r.state_at"
);
const UNREAD: &str = concat!(
    "SELECT w.what FROM goals.runs r JOIN goals.todos w USING (task_id) WHERE r.run_id = $1 AND ",
    person_answer!(),
    " AND NOT ",
    seen!(),
    " ORDER BY w.state_at, w.todo_id"
);
const NOT_IN_BRIEF: &str = concat!(
    "SELECT EXISTS (SELECT FROM goals.runs r JOIN goals.todos w USING (task_id) WHERE r.run_id = $1 AND ",
    person_answer!(),
    " AND NOT EXISTS (SELECT FROM goals.run_answers a WHERE a.run_id = r.run_id AND a.todo_id = w.todo_id
        AND a.answered_at = w.state_at AND a.via = 'brief'))"
);

/// An answer handed to a running run as a note, in the brief's words for it, with the receipt of its version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handed {
    pub run: RunId,
    pub receipt: Uuid,
    pub words: String,
}

/// Records the person's answers on `task` as written into the brief of `run`, which was just queued with them.
pub(super) async fn queued(
    tx: &Transaction<'_>,
    run: RunId,
    task: TaskId,
) -> Result<(), StoreError> {
    exec(tx, BRIEF, &[&run.0, &task.0]).await
}

/// The brief of a run that waited for its usage limit and is claimed again. The node hands a tool its whole brief at
/// every start, whether it starts a new session (another node, or a task folder emptied while the run waited) or
/// continues the one before, so the brief is written again with the task's answers as they are now, and those count
/// as in the brief: a new worker gets each answer once, and a continued one gets the answers given while it waited.
/// The versions are recorded even when the text comes out the same, as when the person gave the same words again. The
/// worker engine resumes from its journal without its brief, so its runs are not claimed here and an answer given
/// while one waits stays unread.
pub(super) async fn resumed(
    tx: &Transaction<'_>,
    run: RunId,
    task: TaskId,
    brief: String,
) -> Result<String, StoreError> {
    let again = super::drive::rebrief(tx, run, task, &brief).await?;
    if again != brief {
        exec(tx, RUN_BRIEF, &[&run.0, &again]).await?;
    }
    exec(tx, BRIEF_AGAIN, &[&run.0, &task.0]).await?;
    Ok(again)
}

/// The brief reached the run's node with the claim, and the run starts from it.
pub(super) async fn claimed(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    exec(tx, CLAIMED, &[&run.0]).await
}

/// Hands each running run of `runs` whose tool takes notes the answers of its task it has neither in its brief nor
/// got under its claim. Each answer is handed once per claim.
pub(super) async fn hand(tx: &Transaction<'_>, runs: &[Uuid]) -> Result<Vec<Handed>, StoreError> {
    let noted: Vec<Uuid> = query_map(tx, TOOLS, &[&runs], |r| (r.get(0), r.get::<_, String>(1)))
        .await?
        .into_iter()
        .filter(|(_, tool)| node_tools::takes_notes(tool))
        .map(|(run, _)| run)
        .collect();
    if noted.is_empty() {
        return Ok(Vec::new());
    }
    query_map(tx, HAND, &[&noted], |r| Handed {
        run: RunId(r.get(0)),
        receipt: r.get(1),
        words: format!(
            "{}- {} -> {}",
            super::drive::BRIEF_ANSWERS.trim_start(),
            r.get::<_, &str>(2),
            r.get::<_, &str>(3)
        ),
    })
    .await
}

/// The node says the run took in the notes with these receipts.
pub(super) async fn read(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    receipts: &[Uuid],
) -> Result<(), StoreError> {
    if receipts.is_empty() {
        return Ok(());
    }
    exec(tx, READ, &[&run.0, &claim.0, &receipts]).await
}

/// The question of each answer the person gave after the run's brief was written that the run has not read.
pub(crate) async fn unread(tx: &Transaction<'_>, run: RunId) -> Result<Vec<String>, StoreError> {
    query_map(tx, UNREAD, &[&run.0], |r| r.get(0)).await
}

/// Whether the person answered on the run's task since its brief was written.
pub(super) async fn since_brief(tx: &Transaction<'_>, run: RunId) -> Result<bool, StoreError> {
    query_col(tx, NOT_IN_BRIEF, &[&run.0]).await
}
