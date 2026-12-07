//! An agent's automations (lina#1900): its routines as one list, and the person's pause, resume, run now and remove of
//! one. Each change is one `work` event of kind `routine`. A pause of a paused routine and a resume of a running one
//! write nothing. A core job has no keeper, so it is never here.

use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::gate::Device;
use super::{App, Refusal, talk};
use crate::store::AgentId;
use crate::talk::Opener;
use crate::work::{self, Automation, Move, RoutineId};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}/automations", get(list))
        .route("/agents/{agent}/automations/{id}", delete(remove))
        .route("/agents/{agent}/automations/{id}/pause", post(pause))
        .route("/agents/{agent}/automations/{id}/resume", post(resume))
        .route("/agents/{agent}/automations/{id}/run", post(run))
}

fn unknown_automation() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_automation",
        "the agent has no automation with this id",
    )
}

/// The routine an id names, which a bad uuid does not.
fn routine(id: &str) -> Result<RoutineId, Refusal> {
    Uuid::parse_str(id)
        .map(RoutineId)
        .map_err(|_| unknown_automation())
}

async fn list(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
) -> Result<Json<Value>, Refusal> {
    let agent = AgentId::new(agent);
    let automations = app
        .services
        .store
        .shared(async |transaction| {
            if !work::agent_served(transaction, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            Ok(Ok(work::automations(transaction, &agent).await?))
        })
        .await
        .map_err(Refusal::store)??;
    Ok(Json(json!({"automations": automations})))
}

/// Moves the routine, then answers its line: from the state the move does not leave, it writes nothing and still
/// answers.
async fn change(app: &App, agent: String, id: &str, change: Move) -> Result<Automation, Refusal> {
    let (agent, id) = (AgentId::new(agent), routine(id)?);
    app.services
        .store
        .shared(async |transaction| {
            if !work::agent_served(transaction, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            if work::automation(transaction, &agent, id).await?.is_none() {
                return Ok(Err(unknown_automation()));
            }
            work::routine_move(transaction, &agent, id, change, SystemTime::now().into()).await?;
            // A removal, or a removal that raced this call, leaves no line.
            Ok(work::automation(transaction, &agent, id)
                .await?
                .ok_or_else(unknown_automation))
        })
        .await
        .map_err(Refusal::store)?
}

async fn pause(
    State(app): State<Arc<App>>,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> Result<Json<Automation>, Refusal> {
    change(&app, agent, &id, Move::Pause).await.map(Json)
}

async fn resume(
    State(app): State<Arc<App>>,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> Result<Json<Automation>, Refusal> {
    change(&app, agent, &id, Move::Resume).await.map(Json)
}

async fn remove(
    State(app): State<Arc<App>>,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> Result<StatusCode, Refusal> {
    remove_routine(&app, agent, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A removal answers no line, so it does not read one back.
async fn remove_routine(app: &App, agent: String, id: &str) -> Result<(), Refusal> {
    let (agent, id) = (AgentId::new(agent), routine(id)?);
    app.services
        .store
        .shared(async |transaction| {
            if !work::agent_served(transaction, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            let moved = work::routine_move(
                transaction,
                &agent,
                id,
                Move::Remove,
                SystemTime::now().into(),
            )
            .await?;
            Ok(if moved {
                Ok(())
            } else {
                Err(unknown_automation())
            })
        })
        .await
        .map_err(Refusal::store)?
}

/// Fires the routine now, in its keeper's scope as the tick does: the fire row, the event and the queued turn commit
/// together, and the turn joins its conversation's queue. The queue lock is taken before the transaction, as an
/// answer takes it, so a queue's order is `seq` order. The routine's next slot stays.
async fn run(
    State(app): State<Arc<App>>,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> Result<Json<Automation>, Refusal> {
    let (agent, id) = (AgentId::new(agent), routine(&id)?);
    let (turn_id, mut waiting) = (Uuid::new_v4(), app.waiting.lock().await);
    let (line, turn) = app
        .services
        .store
        .scoped(&agent, async |transaction| {
            let Some(row) = crate::talk::agent(transaction, &agent).await? else {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            };
            let Some((conversation, prompt)) =
                work::routine_run(transaction, &agent, id, turn_id, SystemTime::now().into())
                    .await?
            else {
                return Ok(Err(unknown_automation()));
            };
            let line = work::automation(transaction, &agent, id)
                .await?
                .expect("a routine that fired is listed");
            let turn = crate::talk::queue(
                transaction,
                &agent,
                &row,
                conversation,
                turn_id,
                Opener::Routine,
                &prompt,
                &[],
                None,
            )
            .await?;
            Ok(Ok((line, turn)))
        })
        .await
        .map_err(Refusal::store)??;
    // A run now has no client to read its frames.
    let (frames, _) = mpsc::unbounded_channel();
    talk::push(&app, &mut waiting, (turn, frames, app.stops.subscribe()));
    Ok(Json(line))
}
