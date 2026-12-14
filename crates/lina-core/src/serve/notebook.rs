//! The owner's read of an agent's lab notebook (`crate::memory::notebook`): its entries, and one entry with its tries.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal};
use crate::goals;
use crate::memory::notebook;
use crate::store::AgentId;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}/notebook", get(entries))
        .route("/agents/{agent}/notebook/{id}", get(entry))
}

fn unknown_entry() -> Refusal {
    Refusal::not_found(
        "unknown_notebook_entry",
        "the agent has no notebook entry with this id",
    )
}

async fn served(app: &App, agent: &AgentId) -> Result<(), Refusal> {
    if app
        .shared(async |tx| goals::agent_served(tx, agent).await)
        .await?
    {
        Ok(())
    } else {
        Err(Refusal::unknown_agent(agent))
    }
}

async fn entries(State(app): AppState, Path(agent): Path<String>) -> JsonRes {
    let agent = AgentId::new(agent);
    served(&app, &agent).await?;
    app.scoped(&agent, async |tx| notebook::list(tx, "").await)
        .await
        .map(Json)
}

async fn entry(State(app): AppState, Path((agent, id)): Path<(String, String)>) -> JsonRes {
    let agent = AgentId::new(agent);
    served(&app, &agent).await?;
    let id = Uuid::parse_str(&id).map_err(|_| unknown_entry())?;
    app.scoped(&agent, async |tx| notebook::detail(tx, id).await)
        .await?
        .map(Json)
        .ok_or_else(unknown_entry)
}
