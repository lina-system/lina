//! The owner's reads of typed records (`crate::memory::records`): the declared types, the entries of a type with their
//! day totals, one entry with its revisions, and its photo.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::routing::get;
use axum::{Json, Router};
use chrono::NaiveDate;
use serde_json::json;
use uuid::Uuid;

use super::large_files::large_picture;
use super::{App, AppState, JsonRes, Refusal, Res, etag_hash, query, tagged_bytes};
use crate::large_files::Sha256;
use crate::memory::records::{self, Days};
use crate::store::AgentId;
use crate::talk::picture;

/// A forgotten message takes its photo with it, so a client asks again each time.
const CACHE: &str = "private, no-cache";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/memory/record-types", get(types))
        .route("/memory/records", get(entries))
        .route("/memory/records/{id}", get(entry))
        .route("/memory/records/{id}/photo", get(photo))
}

fn unknown_record() -> Refusal {
    Refusal::not_found("unknown_record", "no record has this id")
}

async fn types(State(app): AppState) -> JsonRes {
    let types = app.shared(records::types).await?;
    Ok(Json(json!({"types": types})))
}

async fn entries(State(app): AppState, uri: Uri) -> JsonRes {
    let day = |name| query(&uri, name).and_then(|day| day.parse::<NaiveDate>().ok());
    let days = day("from")
        .zip(day("to"))
        .and_then(|(from, to)| Days::new(from, to))
        .ok_or_else(|| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "invalid_days",
                "from and to must be dates such as 2026-01-31, in order and at most a year apart",
            )
        })?;
    let name = query(&uri, "record_type").unwrap_or_default();
    let found = app
        .shared(async |tx| {
            let Some(of) = records::type_named(tx, &name).await? else {
                return Ok(None);
            };
            let entries = records::list(tx, &of.record_type, days).await?;
            Ok(Some((
                entries,
                records::totals(tx, &of.record_type, days).await?,
            )))
        })
        .await?;
    let (entries, totals) = found.ok_or_else(|| {
        Refusal::not_found(
            "unknown_record_type",
            "no record type of this name is declared",
        )
    })?;
    Ok(Json(json!({"entries": entries, "totals": totals})))
}

async fn entry(State(app): AppState, Path(id): Path<String>) -> JsonRes {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_record())?;
    let detail = app
        .shared(async |tx| records::detail(tx, id).await)
        .await?
        .ok_or_else(unknown_record)?;
    Ok(Json(json!(detail)))
}

async fn photo(State(app): AppState, Path(id): Path<String>, headers: HeaderMap) -> Res {
    let missing = || Refusal::not_found("unknown_record_photo", "this record has no photo");
    let id = Uuid::parse_str(&id).map_err(|_| missing())?;
    let photo = app
        .shared(async |tx| records::photo(tx, id).await)
        .await?
        .ok_or_else(missing)?;
    if let Some(stored) = photo.stored {
        let sha256: Sha256 = stored.sha256.parse().map_err(|_| missing())?;
        let media = picture::media(&stored.media_type);
        return large_picture(&app, media, &sha256, stored.size.cast_unsigned());
    }
    let agent = AgentId::new(photo.agent);
    let picture = picture::of_part(&app.services.store, &agent, &photo.message, photo.part)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(missing)?;
    Ok(tagged_bytes(
        &headers,
        etag_hash(picture.bytes.as_slice()),
        picture.media,
        picture.bytes,
        Some(CACHE),
    ))
}
