//! `lina-core data lines`: writes the session lines of every conversation that has none, the ones from before the
//! engine (docs/core/engine.md). No existing row changes, and a second run writes nothing.

use deadpool_postgres::ClientWrapper;
use lina_core::store::AgentId;
use lina_core::wire::before;
use lina_core::wire::lines::{self, Conversation};

use crate::Error;

const UNLINED: &str = "SELECT c.agent_id, c.conversation_id FROM memory.conversations AS c
    WHERE NOT EXISTS (SELECT FROM memory.session_lines AS l WHERE l.conversation_id = c.conversation_id)
    ORDER BY c.agent_id, c.created_at, c.conversation_id";

pub async fn run(owner: &mut ClientWrapper) -> Result<(), Error> {
    let unlined = owner.query(UNLINED, &[]).await?;
    let (mut written, mut stale) = (0, 0);
    for row in &unlined {
        let session = Conversation {
            agent: AgentId::new(row.get::<_, String>(0)),
            id: row.get(1),
        };
        let transaction = owner.transaction().await?;
        // memory.search and the agent policy read the agent from here, as for every agent's transaction.
        transaction
            .query_one(
                "SELECT set_config('lina.agent_id', $1, true)",
                &[&session.agent.as_str()],
            )
            .await?;
        let image = before::image(&transaction, session.id, None).await?;
        let seeded = lines::seed(&transaction, &session, &image.lines).await?;
        transaction.commit().await?;
        if !seeded {
            continue;
        }
        written += 1;
        stale += usize::from(image.stale);
        let kind = if image.goal { "goal" } else { "app" };
        let start = if image.summary {
            "from the summary block"
        } else {
            "from the start"
        };
        let emptied = match image.emptied {
            0 => String::new(),
            n => format!(", {n} call arguments not a JSON object sent as {{}}"),
        };
        println!(
            "{} {} {kind}: {} lines, {start}{emptied}",
            session.agent.as_str(),
            session.id,
            image.lines.len()
        );
    }
    println!(
        "{written} conversations written, {stale} of them with a stale summary block left out"
    );
    Ok(())
}
