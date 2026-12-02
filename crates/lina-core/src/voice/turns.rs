//! The agents a check makes and the turns it asks them. A turn goes the real path, `turn::admit` then `turn::run`, so
//! its request is built from the stored conversation as every turn's is, and a change there reaches the check.

use tokio::sync::{Notify, mpsc};
use tokio_postgres::Client;
use uuid::Uuid;

use super::set::Agent;
use crate::frames::Frame;
use crate::point::{Pointer, PointerKind};
use crate::store::AgentId;
use crate::turn::{self, Admission, Services, Target};

const AGENT: &str = "INSERT INTO memory.agents (agent_id, model, reasoning_effort, persona, display_name, specialty)
    VALUES ($1, $2, $3, $4, $5, $6)";

const WINDOW: &str = "UPDATE memory.agents SET context_window = $2 WHERE agent_id = $1";

const ASKED: &str = "the agent asked the person a question, which nobody answers in a voice check, so the turn was stopped";

const OPENED: &str = "the agent opened a to-do or a goal, which a voice check must not make, so the turn was stopped; the row stays";

/// Writes the row of `id` with the set's agent settings, this persona and, when given, this context window. Through the
/// owner's connection: `lina_app` cannot write `memory.agents`.
pub async fn make(
    owner: &Client,
    id: &AgentId,
    agent: &Agent,
    persona: &str,
    window: Option<i32>,
) -> Result<(), tokio_postgres::Error> {
    owner
        .execute(
            AGENT,
            &[
                &id.as_str(),
                &agent.model,
                &agent.reasoning_effort,
                &persona,
                &agent.name,
                &agent.specialty,
            ],
        )
        .await?;
    if let Some(window) = window {
        owner.execute(WINDOW, &[&id.as_str(), &window]).await?;
    }
    Ok(())
}

/// The answer of one turn of `agent` to `words`: the text of every message it said, joined by a blank line. Err says
/// why there is none. A question to the person would wait its limit and become a to-do nobody answers, so it stops the
/// turn; so does a to-do or a goal the turn opens, which is committed before its card streams and so stays.
pub async fn ask(services: &Services, agent: &AgentId, words: &str) -> Result<String, String> {
    // The agent's app conversation, as the talk route's own turn.
    let target = Target {
        conversation: None,
        item: None,
    };
    let admitted = turn::admit(&services.store, agent, target, Uuid::new_v4(), words, &[])
        .await
        .map_err(turn::stored)?;
    let Admission::Admitted(admitted) = admitted else {
        return Err("the store does not serve the agent the check made".to_owned());
    };
    let (frames, mut received) = mpsc::unbounded_channel();
    let asked = Notify::new();
    let mut said = Vec::new();
    let mut ended = Ok(());
    // The turn drops its sender when it ends, which ends the loop.
    tokio::join!(
        turn::run(services, admitted, frames, asked.notified()),
        async {
            while let Some(frame) = received.recv().await {
                match frame {
                    Frame::AssistantCompleted { content, .. } => said.push(content),
                    Frame::Error { message } => ended = Err(message),
                    Frame::ApprovalRequest(_) | Frame::ClarifyRequest { .. } => {
                        ended = Err(ASKED.to_owned());
                        asked.notify_one();
                    }
                    // Only goal_open and todo_open stream a card that points at an item.
                    Frame::MessageStarted {
                        pointer:
                            Some(Pointer {
                                kind: PointerKind::Item,
                                ..
                            }),
                        ..
                    } => {
                        ended = Err(OPENED.to_owned());
                        asked.notify_one();
                    }
                    _ => {}
                }
            }
        }
    );
    ended.map(|()| said.join("\n\n"))
}
