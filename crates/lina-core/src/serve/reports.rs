//! The reports' reads: the list of the newest version of each, and one report with its versions. The core has one
//! token, the owner's, so a private report is served to whoever holds it, and no other token reaches a handler.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::Uri;
use serde_json::{Value, json};

use super::{App, Refusal, query};

/// A report's fields without its body, from one row of `work.reports`.
macro_rules! summary {
    () => {
        "'id', report_id, 'title', title, 'summary', summary, 'agent', agent, 'item_id', item_id,
         'private', private, 'version', newest, 'createdAt', extract(epoch FROM created_at)::bigint,
         'updatedAt', extract(epoch FROM updated_at)::bigint"
    };
}

const LIST: &str = concat!(
    "SELECT jsonb_build_object(",
    summary!(),
    ") FROM work.reports
    WHERE version = newest AND ($1::text IS NULL OR item_id = $1)
    ORDER BY updated_at DESC, report_id"
);

/// The shown version's title and summary replace the newest's, and `versions` lists every version, oldest first.
const ONE: &str = concat!(
    "SELECT jsonb_build_object(",
    summary!(),
    ", 'body', body, 'shownVersion', version, 'versions', (
        SELECT jsonb_agg(jsonb_build_object('version', w.version, 'at', extract(epoch FROM w.at)::bigint, 'title', w.title, 'summary', w.summary)
            ORDER BY w.version)
        FROM work.reports w WHERE w.report_id = r.report_id))
    FROM work.reports r WHERE report_id = $1 AND version = coalesce($2::bigint, newest)"
);

pub(super) async fn list(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let item = query(&uri, "item");
    let reports: Vec<Value> = app
        .store
        .shared(async |transaction| {
            let rows = transaction.query(LIST, &[&item]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"reports": reports})))
}

pub(super) async fn one(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Json<Value>, Refusal> {
    let version = match query(&uri, "version") {
        None => None,
        Some(text) => match text.parse::<i64>() {
            Ok(version) if version >= 1 => Some(version),
            _ => return Err(Refusal::InvalidVersion),
        },
    };
    let report: Option<Value> = app
        .store
        .shared(async |transaction| {
            let row = transaction.query_opt(ONE, &[&id, &version]).await?;
            Ok(row.map(|row| row.get(0)))
        })
        .await
        .map_err(Refusal::store)?;
    report.map(Json).ok_or(Refusal::UnknownReport)
}
