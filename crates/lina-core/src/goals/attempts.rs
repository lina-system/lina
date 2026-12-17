//! The plan changes a goal's turn saved, and the tasks they added whose newest run was verified (lina#827). A plan
//! change names the turn that saved it (`added_turn`, `dropped_turn`, `turn_id`, written in its own transaction), so it
//! either stands with that turn's id or was never saved. Which turns read one instruction is the talk domain's to say
//! (crate::talk::attempts).

use serde_json::{Value, json};
use uuid::Uuid;

use super::check::{Condition, fingerprint, parse_condition};
use crate::store::{StoreError, Transaction};

// A successful observation of a private working copy alone says nothing about an upload.
// Match it to the same file on the latest attempt, and discard superseded revisions.
const STEERING: &str = concat!("SELECT t.state = 'dropped' OR newer.task_id IS NOT NULL,
        t.done_when, r.run_id, r.state, c.fingerprint, c.observation->>'sha256',
        ARRAY(SELECT a.name FROM goals.artifacts a WHERE a.run_id = r.run_id
         AND encode(a.sha256,'hex') = lower(c.observation->>'sha256') AND a.name = ANY(",
        super::artifact::output_names!("$3"),
        ")), g.state
    FROM goals.tasks t JOIN goals.goals g USING (goal_id)
    LEFT JOIN goals.tasks newer ON newer.goal_id = t.goal_id AND newer.needs->>'replaces' = t.n::text
    LEFT JOIN LATERAL (SELECT run_id,state FROM goals.runs WHERE task_id=t.task_id ORDER BY attempt DESC LIMIT 1) r ON true
    LEFT JOIN goals.run_checks c USING (run_id)
    WHERE t.goal_id=$1 AND t.needs->>'instruction'=$2 AND t.added_turn=ANY($4)
      AND (newer.needs->>'instruction'=$2 AND newer.added_turn=ANY($4)) IS NOT TRUE
    ORDER BY t.n");

pub(crate) async fn steering(
    tx: &Transaction<'_>,
    goal: Uuid,
    message: i64,
    completed: &[Uuid],
    desk: bool,
) -> Result<(&'static str, Option<Value>), StoreError> {
    let mut proof = None;
    for row in tx
        .query(STEERING, &[&goal, &message.to_string(), &desk, &completed])
        .await?
    {
        if row.get::<_, bool>(0) {
            return Ok(("superseded", None));
        }
        let state = row.get::<_, Option<&str>>(3);
        if row.get::<_, &str>(7) == "stopped" || matches!(state, Some("cancelled" | "rejected")) {
            return Ok(("stopped", None));
        }
        let spec: &str = row.get(1);
        let Ok(Some(Condition::File { path, json, sha256 })) = parse_condition(spec) else {
            return Ok(("read", None));
        };
        if state != Some("proven")
            || (json.is_none() && sha256.is_none())
            || row.get::<_, Option<&str>>(4) != Some(fingerprint(spec).as_str())
            || !row.get::<_, Vec<String>>(6).contains(&path)
        {
            return Ok(("read", None));
        }
        proof = Some(json!({"run":row.get::<_,Uuid>(2),"file":path,"sha256":row.get::<_,&str>(5)}));
    }
    Ok((if proof.is_some() { "applied" } else { "read" }, proof))
}

const ADDED: &str =
    "SELECT n, title FROM goals.tasks WHERE goal_id = $1 AND added_turn = $2 ORDER BY n";
const DROPPED: &str =
    "SELECT n FROM goals.tasks WHERE goal_id = $1 AND dropped_turn = $2 ORDER BY n";
const DECIDED: &str = "SELECT coalesce(sentence, data::text) FROM goals.decisions WHERE goal_id = $1 AND turn_id = $2 ORDER BY decision_id";
/// A task those turns added whose newest run was verified and keeps files.
const RESULTS: &str = concat!(
    "SELECT t.n, t.title, ",
    super::artifact::output_names!("$3"),
    " FROM goals.tasks t CROSS JOIN LATERAL (SELECT run_id, state FROM goals.runs WHERE task_id = t.task_id ORDER BY attempt DESC LIMIT 1) r
    WHERE t.goal_id = $1 AND t.added_turn = ANY($2) AND r.state IN ('proven', 'accepted')
      AND t.state='done' AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id=t.goal_id AND newer.needs->>'replaces'=t.n::text)
    ORDER BY t.n"
);

/// The plan changes one turn saved in a goal.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    pub added: Vec<(i32, String)>,
    pub dropped: Vec<i32>,
    pub decided: Vec<String>,
}

pub(crate) async fn changes(
    tx: &Transaction<'_>,
    goal: Uuid,
    turn: Uuid,
) -> Result<Changes, StoreError> {
    let added = tx
        .query(ADDED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    let dropped = tx
        .query(DROPPED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let decided = tx
        .query(DECIDED, &[&goal, &turn])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    Ok(Changes {
        added,
        dropped,
        decided,
    })
}

/// The tasks `turns` added whose newest run was verified and keeps files, each with the names of its files.
pub(crate) async fn results(
    tx: &Transaction<'_>,
    goal: Uuid,
    turns: &[Uuid],
    desk: bool,
) -> Result<Vec<Value>, StoreError> {
    Ok(tx
        .query(RESULTS, &[&goal, &turns, &desk])
        .await?
        .iter()
        .filter_map(|r| {
            let files: Vec<String> = r.get(2);
            (!files.is_empty()).then(
                || json!({"n": r.get::<_, i32>(0), "title": r.get::<_, String>(1), "files": files}),
            )
        })
        .collect())
}
