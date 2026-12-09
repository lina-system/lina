//! The end of a goal (lina#1758). The goal session writes its finish report in the goal's own conversation, which no
//! screen draws, so the end opens one turn of the keeper's app conversation, where the keeper tells the person in its
//! own words. The core writes no sentence the person reads: the turn's first message is for the model only.

use serde_json::json;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::drive::PENDING;
use crate::events;
use crate::goal::{bullets, section};
use crate::store::{self, AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Opener, Turn};

macro_rules! endable {
    () => {
        "state IN ('done', 'stopped') AND task_id IS NULL AND NOT (state = 'done' AND state_why = 'person')
      AND state_at > now() - interval '1 day'"
    };
}

/// The ends to tell. A linked goal's end is told by the first goal's own session, and the person needs no word of the
/// end they marked themself. The day's bound keeps the first deploy from telling every goal that ended before it, and
/// bounds what a restart catches up on. `end` is the id of the end's one turn: a goal that resumes and ends again gets
/// a new `state_at`, so a new id.
const ENDS: &str = concat!(
    "SELECT goal_id, agent FROM work.goals WHERE ",
    endable!(),
    " ORDER BY state_at, goal_id"
);

/// Re-reads the goal inside the locked transaction so a goal resumed or settled since [`ENDS`] is skipped, and any
/// updated fields (`state`, `state_why`, `line`, `end`) are fresh.
const END: &str = concat!(
    r#"SELECT goal_id, conversation_id, title, state, state_why, line,
        md5(goal_id::text || '/' || extract(epoch FROM state_at)::text)::uuid AS "end"
    FROM work.goals
    WHERE goal_id = $1 AND "#,
    endable!()
);

const TOLD: &str = "SELECT EXISTS (SELECT FROM memory.turns WHERE turn_id = $1)";

/// The files of the runs the goal's session may rely on, each with the ref `open` reads it by.
const FILES: &str = "SELECT a.name || ': open file:' || a.run_id || '/' || a.name
    FROM work.artifacts a JOIN work.runs r USING (run_id) JOIN work.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('proven', 'accepted')
    ORDER BY t.n, r.attempt, a.name";

const REPORTS: &str = "SELECT v.title || ' (report ' || r.report_id || '): ' || v.summary, v.body
    FROM reports.report r JOIN reports.report_version v ON v.report_id = r.report_id AND v.version = r.version
    WHERE r.goal = $1
    ORDER BY r.created_at, r.report_id";

/// What the session said in the last turn of its conversation `$1` that completed.
const FINISH: &str = "SELECT content FROM memory.messages
    WHERE turn_id = (SELECT turn_id FROM memory.turns WHERE conversation_id = $1 AND state = 'complete'
                     ORDER BY seq DESC LIMIT 1)
      AND role = 'assistant' AND content <> ''
    ORDER BY message_id";

const WHY: &str = "Why you are woken: this goal ended. Tell the person in your own words, at most a few sentences: \
    point to its files and reports above; write no result, comparison or table of your own (lina#1698), and say \
    nothing of earlier replies the chat does not hold.";

/// Admits the turn of each end not yet told. Returns them for the caller to run in their conversations' queues. An
/// error in one end is reported and the next is still told.
pub(crate) async fn admit(store: &Store) -> Vec<Turn> {
    let ends = store
        .shared(async |transaction| Ok(transaction.query(ENDS, &[]).await?))
        .await;
    let ends = match ends {
        Ok(ends) => ends,
        Err(error) => {
            store::report(&error);
            return Vec::new();
        }
    };
    let mut turns = Vec::new();
    for end in &ends {
        let goal: Uuid = end.get("goal_id");
        let agent = AgentId::new(end.get::<_, String>("agent"));
        let told = store
            .scoped(&agent, async |transaction| {
                tell(transaction, &agent, goal).await
            })
            .await;
        match told {
            Ok(turn) => turns.extend(turn),
            Err(error) => store::report(&error),
        }
    }
    turns
}

/// The turn of one end, in its keeper's transaction; none while the goal's session still has a turn to end, since its
/// last one holds the finish report.
async fn tell(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
) -> Result<Option<Turn>, StoreError> {
    transaction.execute(events::LOCK, &[]).await?;
    let Some(row) = talk::agent(transaction, agent).await? else {
        return Ok(None);
    };
    let Some(end) = transaction.query_opt(END, &[&goal]).await? else {
        return Ok(None);
    };
    let session: Uuid = end.get("conversation_id");
    let id: Uuid = end.get("end");
    if transaction.query_one(PENDING, &[&session]).await?.get(0)
        || transaction.query_one(TOLD, &[&id]).await?.get(0)
    {
        return Ok(None);
    }
    let material = material(transaction, &end).await?;
    let conversation = talk::app_conversation(transaction, agent, &row).await?;
    let mut turn = talk::queue_turn(transaction, agent, &row, conversation, id).await?;
    turn.content = talk::insert_message(
        transaction,
        &turn,
        &turn.message,
        row.get("timezone"),
        Opener::Goal,
        &material,
        &[],
        Some(json!({"ended": {"goal": goal.to_string()}})),
    )
    .await?;
    Ok(Some(turn))
}

/// What the keeper reads of the end: the goal, its files, its reports and its session's finish report.
async fn material(transaction: &Transaction<'_>, end: &Row) -> Result<String, StoreError> {
    let goal: Uuid = end.get("goal_id");
    let (title, state, why, line): (&str, &str, &str, &str) = (
        end.get("title"),
        end.get("state"),
        end.get("state_why"),
        end.get("line"),
    );
    let ended = if state == "stopped" {
        format!("stopped - {why}")
    } else {
        state.to_owned()
    };
    let mut lines = vec![format!("{title} (goal {goal}) ended: {ended}")];
    if !line.is_empty() {
        lines.push(format!("Line: {line}"));
    }
    let files: Vec<String> = transaction
        .query(FILES, &[&goal])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    section(&mut lines, "Files:", bullets(&files));
    let mut reports = Vec::new();
    for row in transaction.query(REPORTS, &[&goal.to_string()]).await? {
        reports.extend(bullets(&[row.get(0)]));
        reports.extend(
            row.get::<_, &str>(1)
                .lines()
                .map(|line| format!("  {line}")),
        );
    }
    section(&mut lines, "Reports:", reports);
    let finish = transaction
        .query(FINISH, &[&end.get::<_, Uuid>("conversation_id")])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    section(&mut lines, "Finish report:", finish);
    Ok(format!("{}\n\n{WHY}", lines.join("\n")))
}
