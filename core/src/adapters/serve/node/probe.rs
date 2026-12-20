//! The node's report of a probe the owner asked of it (lina#1032).

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use uuid::Uuid;

use super::Machine;
use crate::nodes::{self, ProbeReport};
use crate::serve::{AppState, Refusal, Res};

pub(super) async fn end(
    State(app): AppState,
    Machine(machine): Machine,
    Path(probe): Path<Uuid>,
    report: Result<Json<ProbeReport>, JsonRejection>,
) -> Res<StatusCode> {
    let invalid = || {
        Refusal::bad_request(
            "invalid_probe",
            "send passed, elapsed_ms and a short reason code exactly when the probe failed",
        )
    };
    let Json(report) = report.map_err(|_| invalid())?;
    if !report.valid() {
        return Err(invalid());
    }
    if !app
        .shared(async |tx| nodes::probe_end(tx, machine, probe, &report).await)
        .await?
    {
        return Err(Refusal::conflict(
            "stale_probe",
            "the probe is not open for this node",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}
