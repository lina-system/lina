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
        let cards = tx
            .query(
                "SELECT w.todo_id FROM goals.todos w JOIN goals.goals g USING(goal_id)
            WHERE g.conversation_id=$1 AND w.state='open' AND w.once_key LIKE 'outward:%'",
                &[&conv],
            )
            .await?;
        for card in cards {
            super::todo_close(
                tx,
                super::TodoId(card.get(0)),
                None,
                super::EndedBy::Core,
                Some("The goal changed hands. Ask again before acting."),
            )
            .await?;
        }
    }
    tx.batch_execute("RELEASE take_goal").await?;
    Ok(())
}

pub(super) async fn outstanding(
    tx: &Transaction<'_>,
    conversation: Uuid,
    lines: &mut Vec<String>,
) -> Result<(), StoreError> {
    let checks: Vec<String> = tx
        .query_one(
            "SELECT ARRAY(SELECT jsonb_array_elements_text(goals.current_handoff($1)->'pending'))",
            &[&conversation],
        )
        .await?
        .get(0);
    if !checks.is_empty() {
        lines.push(format!(
            "Outstanding checks: {}. Report any still open. Do not infer missing evidence.",
            checks.join(", ")
        ));
    }
    Ok(())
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
