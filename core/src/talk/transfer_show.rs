use super::{Opener, Said, Turn};
use crate::store::{self, AgentId, Store, StoreError};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

pub(crate) const PREFIX: &str = "Transfer goal ";
const REVIEW: &str = "Review this goal handoff.";
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    goal: Uuid,
    to: String,
    scope: String,
    needs: [Vec<i64>; 6],
}

pub(crate) async fn dispatch(
    store: &Store,
    agent: &AgentId,
    turn: Uuid,
) -> Result<Option<Turn>, StoreError> {
    store
        .scoped(agent, async |tx| {
            let message = super::opening(agent, turn);
            let Some((typed, _)) =
                super::input::owner_instruction(tx, agent.as_str(), turn, &message).await?
            else {
                return Ok(None);
            };
            let Some(body) = typed.strip_prefix(PREFIX) else {
                return Ok(None);
            };
            let Ok(r) = serde_json::from_str::<Request>(body) else {
                return Ok(None);
            };
            if r.scope != "only listed conclusions"
                || r.needs
                    .iter()
                    .any(|part| part.is_empty() || part.iter().any(|id| *id <= 0))
            {
                return Ok(None);
            }
            let mid: i64 = tx
                .query_one(
                    "SELECT message_id FROM talk.messages WHERE uid=$1",
                    &[&message],
                )
                .await?
                .get(0);
            let rid = Uuid::new_v4();
            let to = AgentId::new(r.to);
            if !crate::goals::transfer::request(tx, mid, r.goal, &to, rid, &typed).await? {
                return Ok(None);
            }
            store::within(tx, &to, async || {
                let Some(row) = super::agent(tx, &to).await? else {
                    return Ok(None);
                };
                let conv = super::app_conversation(tx, &to, &row).await?;
                super::queue(
                    tx,
                    &to,
                    &row,
                    conv,
                    rid,
                    Said::Core(Opener::Note, REVIEW),
                    Some(json!({"review":true})),
                )
                .await
                .map(Some)
            })
            .await
        })
        .await
}

pub(super) fn review(turn: &Turn) -> bool {
    turn.content.starts_with("[LINA note]") && super::words(&turn.content) == REVIEW
}
