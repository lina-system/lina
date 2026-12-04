//! The notices' read and the person's read mark (crate::work::notice_read). Each change of a notice is one `work`
//! event of kind `notice` on the events socket.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, Refusal};
use crate::work::{self, NoticeId, NoticeRead};

/// How many notices the read holds.
const NEWEST: i64 = 100;

/// A notice's fields, from one row of `work.notices`. A sentence not yet come, or never come, reads as "".
macro_rules! notice {
    () => {
        "jsonb_build_object('id', notice_id, 'agent', agent, 'kind', kind, 'sentence', coalesce(sentence, ''),
            'data', data, 'item_id', item_id, 'at', extract(epoch FROM at)::bigint, 'read', read_at IS NOT NULL)"
    };
}

const LIST: &str = concat!(
    "SELECT ",
    notice!(),
    " FROM work.notices ORDER BY at DESC, notice_id DESC LIMIT $1"
);

const UNREAD: &str = "SELECT count(*) FROM work.notices WHERE read_at IS NULL";

const ONE: &str = concat!(
    "SELECT ",
    notice!(),
    " FROM work.notices WHERE notice_id = $1"
);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/{id}/read", post(read))
}

fn unknown_notice() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_notice",
        "no notice has this id",
    )
}

async fn list(State(app): State<Arc<App>>) -> Result<Json<Value>, Refusal> {
    let (notices, unread) = app
        .services
        .store
        .shared(async |transaction| {
            let rows = transaction.query(LIST, &[&NEWEST]).await?;
            let notices: Vec<Value> = rows.iter().map(|row| row.get(0)).collect();
            let unread: i64 = transaction.query_one(UNREAD, &[]).await?.get(0);
            Ok((notices, unread))
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"notices": notices, "unread": unread})))
}

/// Marks a notice read and answers it; a notice read already is answered the same, and nothing is written.
async fn read(State(app): State<Arc<App>>, Path(id): Path<String>) -> Result<Json<Value>, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_notice())?;
    let notice = app
        .services
        .store
        .shared(async |transaction| {
            if work::notice_read(transaction, NoticeId(id)).await? == NoticeRead::Unknown {
                return Ok(None);
            }
            Ok(Some(transaction.query_one(ONE, &[&id]).await?.get(0)))
        })
        .await
        .map_err(Refusal::store)?;
    notice.map(Json).ok_or_else(unknown_notice)
}
