//! Goal completion (lina#1758): opens one turn in the keeper's app conversation when a goal ends
//! so the keeper reports it in its own words without exposing the hidden goal conversation.

use std::time::Duration;

use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::events;
use crate::goals::drive::{Cursor, PENDING, shared_or};
use crate::goals::session::{bullets, run_facts, section, section_bullets};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::{self, Opener, Said, Turn};

/// `$desk` is the parameter that says the core commits to a forge. With one, an end is not told while the commit pass
/// still owes the Desk a file of the goal (lina#581), and an end held past its day is told within a day of the commit
/// that saved its last file.
macro_rules! endable {
    ($desk:literal) => {
        concat!(
            "g.state IN ('done', 'stopped') AND g.task_id IS NULL AND NOT (g.state = 'done' AND g.state_why = 'person')
            AND NOT ",
            crate::goals::drive::no_wake_shell!("g.goal_id"),
            " AND (g.state_at > now() - interval '1 day' OR EXISTS (
                SELECT FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
                WHERE t.goal_id = g.goal_id AND a.committed_at > g.state_at
                  AND a.committed_at > now() - interval '1 day'))
            AND NOT (",
            $desk,
            " AND EXISTS (
                SELECT FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
                WHERE t.goal_id = g.goal_id AND ",
            crate::forge::owed!(),
            "))"
        )
    };
}

// 1-day window avoids announcing pre-deploy goals; `end` hash changes if a resumed goal ends again.
const ENDS: &str = concat!(
    "SELECT g.goal_id, g.agent FROM goals.goals g WHERE ",
    endable!("$1"),
    " AND ($2::uuid[] IS NULL OR g.goal_id = ANY($2)) ORDER BY g.state_at, g.goal_id"
);
const END: &str = concat!(
    r#"SELECT g.goal_id, g.conversation_id, g.title, g.state, g.state_why, g.line, g.final_turn, md5(g.goal_id::text || '/' || extract(epoch FROM g.state_at)::text)::uuid AS "end" FROM goals.goals g WHERE g.goal_id = $1 AND g.agent = public.lina_current_agent() AND "#,
    endable!("$2")
);
const TOLD: &str = "SELECT EXISTS (SELECT FROM talk.turns WHERE turn_id = $1)";
const REPORTS: &str = "SELECT v.title || ' (report ' || r.report_id || '): ' || v.summary, v.body FROM goals.reports r JOIN goals.report_versions v ON v.report_id = r.report_id AND v.version = r.version WHERE r.goal = $1 ORDER BY r.created_at, r.report_id";
const FINISH: &str = "WITH turns AS (
        SELECT turn_id, state, seq, usage FROM talk.turns WHERE conversation_id = $1),
    calls AS (
        SELECT m.usage FROM public.model_calls m JOIN turns t USING (turn_id) WHERE $3::uuid IS NOT NULL
        UNION ALL
        SELECT m.usage FROM public.model_calls m JOIN goals.runs r USING (run_id)
            JOIN goals.tasks p USING (task_id) WHERE p.goal_id = $2 AND $3 IS NOT NULL
        UNION ALL
        SELECT t.usage FROM turns t WHERE $3 IS NOT NULL AND NOT EXISTS
            (SELECT FROM public.model_calls m WHERE m.turn_id = t.turn_id)),
    amounts AS (SELECT
        CASE WHEN jsonb_typeof(usage->'total_tokens') = 'number' THEN (usage->>'total_tokens')::numeric
             WHEN jsonb_typeof(usage->'prompt_tokens') = 'number' AND jsonb_typeof(usage->'completion_tokens') = 'number'
             THEN (usage->>'prompt_tokens')::numeric + (usage->>'completion_tokens')::numeric
             WHEN jsonb_typeof(usage->'input_tokens') = 'number' AND jsonb_typeof(usage->'output_tokens') = 'number'
             THEN (usage->>'input_tokens')::numeric + (usage->>'output_tokens')::numeric END AS tokens,
        CASE WHEN jsonb_typeof(usage->'cost') = 'number' THEN (usage->>'cost')::numeric END AS cost FROM calls)
    SELECT sum(tokens)::text, sum(cost)::text, count(*) - count(tokens), count(*) - count(cost),
        ARRAY(SELECT content FROM talk.messages WHERE turn_id = (SELECT turn_id FROM turns
            WHERE state = 'complete' AND ($3 IS NULL OR turn_id = $3) ORDER BY seq DESC LIMIT 1)
            AND role = 'assistant' AND content <> '' ORDER BY message_id) FROM amounts";

const WHY: &str = "Why you are woken: this goal ended. Tell the person in your own words, at most a few sentences: \
    point to its files and reports above; write no result, comparison or table of your own (lina#1698), and say \
    nothing of earlier replies the chat does not hold.";

/// `desk`: the core commits the files of runs to a forge.
pub async fn admit(store: &Store, desk: bool) -> Vec<Turn> {
    selected(store, desk, None, &mut Cursor::default())
        .await
        .unwrap_or_default()
}

pub(super) async fn selected(
    store: &Store,
    desk: bool,
    targets: Option<&[Uuid]>,
    cursor: &mut Cursor,
) -> Option<Vec<Turn>> {
    let mut turns = Vec::new();
    if targets == Some(&[]) {
        return Some(turns);
    }
    let ends = shared_or(store, async |tx| {
        Ok(Some(tx.query(ENDS, &[&desk, &targets]).await?))
    })
    .await?;
    for end in ends {
        let (goal, agent): (Uuid, AgentId) = (
            end.get("goal_id"),
            AgentId::new(end.get::<_, String>("agent")),
        );
        match store
            .scoped(&agent, async |tx| {
                tell(tx, &agent, goal, desk, cursor).await
            })
            .await
        {
            Ok(turn) => turns.extend(turn),
            Err(e) => {
                crate::store::report(&e);
                cursor.retry.insert(goal);
            }
        }
    }
    Some(turns)
}

async fn tell(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
    desk: bool,
    cursor: &mut Cursor,
) -> Result<Option<Turn>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let Some(row) = talk::agent(tx, agent).await? else {
        return Ok(None);
    };
    let Some(end) = tx.query_opt(END, &[&goal, &desk]).await? else {
        return Ok(None);
    };
    let (session, id): (Uuid, Uuid) = (end.get("conversation_id"), end.get("end"));
    if tx.query_one(TOLD, &[&id]).await?.get(0) {
        return Ok(None);
    }
    if tx.query_one(PENDING, &[&session]).await?.get(0) {
        cursor.wait_for_turn(agent, goal);
        return Ok(None);
    }
    let finish = match super::read::item(tx, goal, Duration::ZERO).await? {
        Some(item) => item.finish().clone(),
        None => Value::Null,
    };
    let mat = material(tx, &end, &finish).await?;
    let conv = talk::app_conversation(tx, agent, &row).await?;
    let mut turn = talk::queue_turn(tx, agent, &row, conv, id).await?;
    let native = Some(json!({"ended": {"goal": goal.to_string(), "finish": finish}}));
    turn.content = talk::insert_message(
        tx,
        &turn,
        &turn.message,
        row.get("timezone"),
        Said::Core(Opener::Goal, &mat),
        native,
    )
    .await?;
    Ok(Some(turn))
}

/// What the core proved apart from what the goal's agent accepted on its own judgement, as the finish keeps them (lina#109).
const CHECKED: [(&str, &str); 2] = [
    ("Proven by the core's check of the done-when:", "proven"),
    (
        "Accepted by the goal's agent, not proven by the core:",
        "not_proven",
    ),
];

async fn material(tx: &Transaction<'_>, end: &Row, finish: &Value) -> Result<String, StoreError> {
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
    super::transfer::outstanding(tx, end.get("conversation_id"), &mut lines).await?;
    if !line.is_empty() {
        lines.push(format!("Line: {line}"));
    }
    let (runs, files) = run_facts(tx, goal).await?;
    section_bullets(&mut lines, "Runs:", &runs);
    for (heading, list) in CHECKED {
        let tasks: Vec<String> = finish[list]
            .as_array()
            .into_iter()
            .flatten()
            .map(|task| {
                let (title, when) = (task["title"].as_str(), task["done_when"].as_str());
                format!(
                    "{}. {} (done when: {})",
                    task["n"],
                    title.unwrap_or(""),
                    when.unwrap_or("")
                )
            })
            .collect();
        section_bullets(&mut lines, heading, &tasks);
    }
    section_bullets(&mut lines, "Files:", &files);
    let mut reports = Vec::new();
    for r in tx.query(REPORTS, &[&goal.to_string()]).await? {
        reports.extend(bullets(&[r.get(0)]));
        reports.extend(r.get::<_, &str>(1).lines().map(|l| format!("  {l}")));
    }
    section(&mut lines, "Reports:", reports);
    let session: Uuid = end.get("conversation_id");
    let last: Option<Uuid> = end.get("final_turn");
    let usage = tx.query_one(FINISH, &[&session, &goal, &last]).await?;
    let finish: Vec<String> = usage.get(4);
    if last.is_some() {
        if finish.is_empty() {
            lines.push("The final turn left no report. Use the work record above.".into());
        }
        let amount = |column: usize| match usage.get::<_, Option<&str>>(column) {
            None => "unknown".to_owned(),
            Some(value) => match usage.get::<_, i64>(column + 2) {
                0 => value.to_owned(),
                missing => format!("{value} ({missing} calls unknown)"),
            },
        };
        lines.push(format!(
            "Include the goal's model use in your reply. Tokens: {}. Cost in USD: {}.",
            amount(0),
            amount(1)
        ));
    }
    section(&mut lines, "Finish report:", finish);
    Ok(format!("{}\n\n{WHY}", lines.join("\n")))
}
