//! The vault items the core reads, and what the last real read of each found. The answer has titles, times and error
//! lines only, never a value or anything taken from one.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{App, Refusal};

const LIST: &str = "SELECT jsonb_build_object('name', title, 'vault', vault, 'ok', error IS NULL,
        'at', extract(epoch FROM read_at)::bigint, 'error', error)
    FROM work.connections WHERE vault = $1 ORDER BY title";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/connections", get(list))
}

/// The rows of the vault the core started with: a core with secrets off, or started with another vault, does not use
/// the items an earlier start read.
async fn list(State(app): State<Arc<App>>) -> Result<Json<Value>, Refusal> {
    let Some(vault) = app.services.secrets.as_deref() else {
        return Ok(Json(json!({"connections": []})));
    };
    let vault = vault.name();
    let connections: Vec<Value> = app
        .services
        .store
        .shared(async |transaction| {
            let rows = transaction.query(LIST, &[&vault]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"connections": connections})))
}
