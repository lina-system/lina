//! Capture routes (`contracts/openapi/capture.yaml`): the list of sources, what they keep and when they collected.

use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::Uri;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, query};
use crate::application::capture as registry;
use crate::capture::coverage::{self, Report};
use crate::capture::sources::{self, Kind, NewSource};
use crate::capture::writer::{self, Observation};
use crate::capture::{CaptureError, time};
use crate::store::{StoreError, Transaction};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/capture/sources", get(list).post(register))
        .route("/capture/sources/{id}", patch(change))
        .route("/capture/sources/{id}/originals", post(keep))
        .route("/capture/sources/{id}/coverage", get(covered).post(report))
}

fn bad(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_capture", message)
}

fn refused(error: CaptureError) -> Refusal {
    match error {
        CaptureError::Missing => Refusal::not_found("unknown_capture_source", error.to_string()),
        CaptureError::Taken(_) => Refusal::conflict("capture_source_exists", error.to_string()),
        CaptureError::Invalid(message) => bad(message),
        CaptureError::Store(error) => Refusal::store(error),
    }
}

fn now() -> DateTime<Utc> {
    SystemTime::now().into()
}

fn body<T>(given: Result<Json<T>, JsonRejection>) -> Result<T, Refusal> {
    // The rejection can quote the body, and a body can hold a secret that is not masked yet.
    given
        .map(|Json(value)| value)
        .map_err(|_| bad("the body does not match the contract"))
}

fn id(given: Result<Path<Uuid>, PathRejection>) -> Result<Uuid, Refusal> {
    given
        .map(|Path(id)| id)
        .map_err(|_| refused(CaptureError::Missing))
}

impl App {
    async fn capture<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, CaptureError>,
    ) -> Result<R, Refusal> {
        let done: Result<_, StoreError> = self
            .services
            .store
            .shared_quiet(async |tx| Ok(work(tx).await))
            .await;
        done.map_err(Refusal::store)?.map_err(refused)
    }
}

async fn list(State(app): AppState, _device: Device) -> JsonRes {
    let owner = app.owner_store.client().await.map_err(Refusal::store)?;
    let sources = registry::registry(&app.services.store, &owner, now())
        .await
        .map_err(refused)?;
    Ok(Json(json!({"sources": sources})))
}

async fn register(
    State(app): AppState,
    _device: Device,
    given: Result<Json<NewSource>, JsonRejection>,
) -> JsonRes {
    let new = body(given)?;
    let source = app
        .capture(async |tx| sources::register(tx, &new).await)
        .await?;
    Ok(Json(registry::described(&source)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    enabled: bool,
}

async fn change(
    State(app): AppState,
    _device: Device,
    path: Result<Path<Uuid>, PathRejection>,
    given: Result<Json<Change>, JsonRejection>,
) -> JsonRes {
    let (id, change) = (id(path)?, body(given)?);
    let source = app
        .capture(async |tx| sources::set_enabled(tx, id, change.enabled, now()).await)
        .await?;
    Ok(Json(registry::described(&source)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    items: Vec<Observation>,
    /// The interval of a periodic reader's pass.
    coverage: Option<Report>,
}

async fn keep(
    State(app): AppState,
    _device: Device,
    path: Result<Path<Uuid>, PathRejection>,
    given: Result<Json<Batch>, JsonRejection>,
) -> JsonRes {
    let (id, batch, now) = (id(path)?, body(given)?, now());
    let (items, coverage, enabled) = app
        .capture(async |tx| {
            let source = sources::get(tx, id).await?;
            let (items, coverage) = match (source.kind, batch.items.as_slice(), &batch.coverage) {
                (Kind::Submission, [item], None) => {
                    let kept = writer::submission(tx, &source, item, now).await?;
                    (vec![kept], None)
                }
                (Kind::Periodic, items, Some(pass)) => {
                    let (kept, recorded) = writer::periodic(tx, &source, items, pass, now).await?;
                    (kept, Some(recorded))
                }
                (Kind::Stream, items, None) => {
                    (writer::stream(tx, &source, items, now).await?, None)
                }
                _ => {
                    return Err(CaptureError::Invalid(
                        "a submission is one item, a periodic pass names its coverage, and a stream reports its \
                         coverage by itself"
                            .to_owned(),
                    ));
                }
            };
            // Read after the write, which waits for a switch under way.
            Ok((items, coverage, sources::get(tx, id).await?.enabled))
        })
        .await?;
    Ok(Json(
        json!({"items": items, "coverage": coverage, "enabled": enabled}),
    ))
}

async fn report(
    State(app): AppState,
    _device: Device,
    path: Result<Path<Uuid>, PathRejection>,
    given: Result<Json<Report>, JsonRejection>,
) -> JsonRes {
    let (id, report, now) = (id(path)?, body(given)?, now());
    let (recorded, enabled) = app
        .capture(async |tx| {
            let source = sources::get(tx, id).await?;
            let report = coverage::check(&source, &report, now)?;
            let recorded = coverage::record(tx, &source, &report).await?;
            Ok((recorded, sources::get(tx, id).await?.enabled))
        })
        .await?;
    Ok(Json(json!({"coverage": recorded, "enabled": enabled})))
}

async fn covered(
    State(app): AppState,
    _device: Device,
    path: Result<Path<Uuid>, PathRejection>,
    uri: Uri,
) -> JsonRes {
    let id = id(path)?;
    let bound = |name| time(name, &query(&uri, name).unwrap_or_default()).map_err(refused);
    let (from, until) = (bound("from")?, bound("until")?);
    let (source, intervals) = app
        .capture(async |tx| {
            let source = sources::get(tx, id).await?;
            let intervals = coverage::read(tx, &source, from, until).await?;
            Ok((source, intervals))
        })
        .await?;
    let segments: Vec<_> = coverage::timeline(&intervals, source.stall_after, from, until)
        .iter()
        .map(coverage::Segment::json)
        .collect();
    let dropped: i64 = intervals.iter().map(|interval| interval.dropped).sum();
    Ok(Json(json!({
        "instance": source.instance,
        "device": source.device,
        "segments": segments,
        "dropped": dropped,
    })))
}
