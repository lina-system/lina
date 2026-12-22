use super::session;
use crate::store::{AgentId, StoreError, Transaction};
use uuid::Uuid;

pub(crate) async fn request(
    tx: &Transaction<'_>,
    message: i64,
    goal: Uuid,
    to: &AgentId,
    id: Uuid,
    instruction: &str,
) -> Result<bool, StoreError> {
    tx.execute(crate::events::LOCK, &[]).await?;
    Ok(tx
        .query_one(
            "SELECT goals.request_change($1,$2,$3,$4,$5)",
            &[&message, &goal, &to.as_str(), &id, &instruction],
        )
        .await?
        .get(0))
}

pub(crate) async fn display(
    tx: &Transaction<'_>,
    id: Uuid,
) -> Result<Option<serde_json::Value>, StoreError> {
    tx.execute(crate::events::LOCK, &[]).await?;
    Ok(tx
        .query_one("SELECT goals.bound_display($1)", &[&id])
        .await?
        .get(0))
}

async fn as_core<R>(
    tx: &Transaction<'_>,
    work: impl AsyncFnOnce() -> Result<R, StoreError>,
) -> Result<R, StoreError> {
    let was: Option<String> = tx
        .query_one("SELECT current_setting('lina.agent_id', true)", &[])
        .await?
        .get(0);
    tx.query_one("SELECT set_config('lina.agent_id', '', true)", &[])
        .await?;
    let done = work().await;
    let put_back = tx
        .query_one(
            "SELECT set_config('lina.agent_id', $1, true)",
            &[&was.unwrap_or_default()],
        )
        .await;
    let done = done?;
    put_back?;
    Ok(done)
}

pub(crate) async fn finish(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
) -> Result<(), StoreError> {
    let Some(taker) = session::taker(tx, agent).await? else {
        return Ok(());
    };
    tx.execute(crate::events::LOCK, &[]).await?;
    tx.batch_execute("SAVEPOINT take_goal").await?;
    let prompt = session::render_prompt(
        crate::prompt::goal_system,
        agent,
        &taker.row,
        &crate::memory::briefing::Briefing::default(),
        &[],
    );
    let conv = session::fresh_conversation(tx, agent, (prompt, Vec::new())).await?;
    if !tx
        .query_one(
            "SELECT goals.bound_display($1,$2) IS NOT NULL",
            &[&id, &conv],
        )
        .await?
        .get::<_, bool>(0)
    {
        tx.batch_execute("ROLLBACK TO take_goal").await?;
    } else {
        // permissions.write_grants enforces keeper RLS and grants core (NULL) access across keepers;
        // clear lina.agent_id only here so prior-keeper cards and untaken grants close atomically.
        as_core(tx, async || {
            let cards = tx
                .query(
                    "SELECT w.todo_id FROM goals.todos w JOIN goals.goals g USING(goal_id)
                WHERE g.conversation_id=$1 AND w.state='open' AND w.once_key LIKE 'outward:%'",
                    &[&conv],
                )
                .await?;
            let tasks: Vec<Uuid> = tx
                .query(
                    "SELECT t.task_id FROM goals.tasks t JOIN goals.goals g USING(goal_id)
                WHERE g.conversation_id=$1",
                    &[&conv],
                )
                .await?
                .into_iter()
                .map(|r| r.get(0))
                .collect();
            let mut to_close: Vec<Uuid> = cards.into_iter().map(|c| c.get(0)).collect();
            for todo in crate::permissions::write_grant::open_todos(tx, &tasks).await? {
                if !to_close.contains(&todo) {
                    to_close.push(todo);
                }
            }
            for todo in to_close {
                super::todo_close(
                    tx,
                    super::TodoId(todo),
                    None,
                    super::EndedBy::Core,
                    Some("The goal changed hands. Ask again before acting."),
                )
                .await?;
            }
            crate::permissions::write_grant::revoke_untaken(tx, &tasks).await
        })
        .await?;
    }
    tx.batch_execute("RELEASE take_goal").await?;
    Ok(())
}

const UNSETTLED_ACTS: &str = "SELECT t.n, t.state = 'dropped', a.kind, a.state, a.attempt,
        a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = $2 AS retried_after_unknown,
        EXISTS (SELECT FROM goals.act_attempts h
            WHERE h.act_id = a.act_id AND h.state = 'outcome_unknown') AS prior_unknown
    FROM goals.goals g
    JOIN goals.tasks t ON t.goal_id = g.goal_id
    JOIN goals.acts a ON a.task_id = t.task_id
    WHERE g.conversation_id = $1 AND g.agent = public.lina_current_agent()
      AND (
          a.state IN ('started', 'outcome_unknown')
          OR (a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = $2)
          OR (a.state <> 'done' AND EXISTS (SELECT FROM goals.act_attempts h
              WHERE h.act_id = a.act_id AND h.state = 'outcome_unknown'))
      )
    ORDER BY t.n, a.created_at, a.act_id";

const OPEN_OBLIGATIONS: &str = "SELECT kind, count(*) FROM (
        SELECT CASE WHEN starts_with(coalesce(w.once_key, ''), 'act:') THEN 'act_outcome'
                    WHEN starts_with(coalesce(w.once_key, ''), 'outward:') THEN 'outward_approval'
                    WHEN w.judgement THEN 'decision'
                    ELSE 'todo' END AS kind
        FROM goals.goals g
        JOIN goals.todos w ON w.goal_id = g.goal_id
            OR EXISTS (SELECT FROM goals.tasks t WHERE t.task_id = w.task_id AND t.goal_id = g.goal_id)
        WHERE g.conversation_id = $1 AND g.agent = public.lina_current_agent()
          AND w.state = 'open'
    ) o
    GROUP BY kind
    ORDER BY kind";

pub(super) async fn outstanding(
    tx: &Transaction<'_>,
    conversation: Uuid,
    lines: &mut Vec<String>,
) -> Result<(), StoreError> {
    let handoff: Option<serde_json::Value> = tx
        .query_one("SELECT goals.current_handoff($1)", &[&conversation])
        .await?
        .get(0);
    let Some(handoff) = handoff else {
        return Ok(());
    };
    let checks: Vec<&str> = handoff["pending"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect();
    if !checks.is_empty() {
        lines.push(format!(
            "Outstanding checks: {}. Report any still open. Do not infer missing evidence.",
            checks.join(", ")
        ));
    }
    let acts = tx
        .query(
            UNSETTLED_ACTS,
            &[&conversation, &super::acts::BY_PERSON_AGAIN],
        )
        .await?;
    if !acts.is_empty() {
        let described: Vec<String> = acts
            .into_iter()
            .map(|r| {
                let n: i32 = r.get(0);
                let dropped: bool = r.get(1);
                let kind: &str = r.get(2);
                let state: &str = r.get(3);
                let attempt: i32 = r.get(4);
                let retried: bool = r.get(5);
                let prior_unknown: bool = r.get(6);
                let drop_note = if dropped { " (dropped)" } else { "" };
                let label = if retried {
                    "outcome_unknown; retry requested"
                } else if state == "failed" && prior_unknown {
                    "failed after outcome_unknown"
                } else {
                    state
                };
                format!("task {n}{drop_note} {kind} ({label}, attempt {attempt})")
            })
            .collect();
        lines.push(format!(
            "Unsettled outward actions: {}. Do not repeat them without confirmation.",
            described.join(", ")
        ));
    }
    let obligations = tx.query(OPEN_OBLIGATIONS, &[&conversation]).await?;
    if !obligations.is_empty() {
        let summary: Vec<String> = obligations
            .into_iter()
            .map(|r| {
                let kind: &str = r.get(0);
                let count: i64 = r.get(1);
                format!("{count} {kind}")
            })
            .collect();
        lines.push(format!("Open obligations: {}.", summary.join(", ")));
    }
    Ok(())
}

pub(super) async fn received(tx: &Transaction<'_>, conversation: Uuid) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT goals.current_handoff($1) IS NOT NULL",
            &[&conversation],
        )
        .await?
        .get(0))
}

pub(crate) async fn current(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<serde_json::Value>, StoreError> {
    Ok(tx
        .query_one(
            "SELECT goals.current_handoff($1)->'items'",
            &[&conversation],
        )
        .await?
        .get(0))
}
