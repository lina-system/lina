//! The notices' read and the person's read mark (crate::work::notice_read, notices_read_through). Each change of a
//! notice is one `work` event of kind `notice` on the events socket. A mark through one notice is one such event,
//! not one per notice it marks.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, Refusal, query};
use crate::store::{AgentId, Store, StoreError};
use crate::work::{self, NoticeId, NoticeRead};

/// How many notices the read holds.
const NEWEST: i64 = 100;

/// A notice's fields, from one row of `work.notices`. A sentence not yet come, or never come, reads as "". A tool
/// notice with that empty sentence is filled afterwards, in the agent's own transaction.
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

/// Older than the named notice in the read's order (`at`, then the id), so two notices that share `at` are neither
/// skipped nor repeated.
const LIST_BEFORE: &str = concat!(
    "SELECT ",
    notice!(),
    " FROM work.notices
      WHERE (at, notice_id) < (SELECT at, notice_id FROM work.notices WHERE notice_id = $1)
      ORDER BY at DESC, notice_id DESC LIMIT $2"
);

const UNREAD: &str = "SELECT count(*) FROM work.notices WHERE read_at IS NULL";

const HAS: &str = "SELECT FROM work.notices WHERE notice_id = $1";

const ONE: &str = concat!(
    "SELECT ",
    notice!(),
    " FROM work.notices WHERE notice_id = $1"
);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/read", post(read_through))
        .route("/notices/{id}/read", post(read))
}

/// A tool or channel notice with no kept sentence reads as the sentence the core builds, in the language of the reference only
/// the agent's transaction can see. Every other notice is unchanged.
async fn with_sentence(store: &Store, mut notice: Value) -> Result<Value, StoreError> {
    let Some(speech) = notice
        .get("kind")
        .and_then(Value::as_str)
        .and_then(crate::speech::speech)
    else {
        return Ok(notice);
    };
    if notice.get("sentence").and_then(Value::as_str) != Some("") {
        return Ok(notice);
    }
    let agent = AgentId::new(notice.get("agent").and_then(Value::as_str).unwrap_or(""));
    let item = notice
        .get("item_id")
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok());
    let id = agent.clone();
    let reference = store
        .scoped(&agent, async |transaction| {
            work::notice_reference(transaction, item, &id).await
        })
        .await?;
    let built = (speech.sentence)(notice.get("data").unwrap_or(&Value::Null), &reference);
    notice["sentence"] = json!(built);
    Ok(notice)
}

fn unknown_notice() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_notice",
        "no notice has this id",
    )
}

async fn list(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let before = match query(&uri, "before") {
        None => None,
        Some(value) => Some(Uuid::parse_str(&value).map_err(|_| unknown_notice())?),
    };
    let read = app
        .services
        .store
        .shared(async |transaction| {
            if let Some(id) = before
                && transaction.query_opt(HAS, &[&id]).await?.is_none()
            {
                return Ok(None);
            }
            let rows = match before {
                Some(id) => transaction.query(LIST_BEFORE, &[&id, &NEWEST]).await?,
                None => transaction.query(LIST, &[&NEWEST]).await?,
            };
            let notices: Vec<Value> = rows.iter().map(|row| row.get(0)).collect();
            let unread: i64 = transaction.query_one(UNREAD, &[]).await?.get(0);
            Ok(Some((notices, unread)))
        })
        .await
        .map_err(Refusal::store)?;
    let (notices, unread) = read.ok_or_else(unknown_notice)?;
    let mut spoken = Vec::with_capacity(notices.len());
    for notice in notices {
        spoken.push(
            with_sentence(&app.services.store, notice)
                .await
                .map_err(Refusal::store)?,
        );
    }
    Ok(Json(json!({"notices": spoken, "unread": unread})))
}

/// `{"through": "<notice id>"}`. A body that is not that is the same refusal as an id no notice has.
#[derive(Deserialize)]
struct Through {
    through: String,
}

/// Marks unread notices written at or before `through`, and answers how many notices are still unread.
async fn read_through(State(app): State<Arc<App>>, body: Bytes) -> Result<Json<Value>, Refusal> {
    let through = Json::<Through>::from_bytes(&body)
        .ok()
        .and_then(|Json(body)| Uuid::parse_str(&body.through).ok())
        .ok_or_else(unknown_notice)?;
    let unread = app
        .services
        .store
        .shared(async |transaction| {
            if work::notices_read_through(transaction, NoticeId(through)).await?
                == NoticeRead::Unknown
            {
                return Ok(None);
            }
            let unread: i64 = transaction.query_one(UNREAD, &[]).await?.get(0);
            Ok(Some(unread))
        })
        .await
        .map_err(Refusal::store)?;
    unread
        .map(|unread| Json(json!({"unread": unread})))
        .ok_or_else(unknown_notice)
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
            let row = transaction.query_one(ONE, &[&id]).await?;
            Ok(Some(row.get(0)))
        })
        .await
        .map_err(Refusal::store)?;
    let Some(notice) = notice else {
        return Err(unknown_notice());
    };
    let notice = with_sentence(&app.services.store, notice)
        .await
        .map_err(Refusal::store)?;
    Ok(Json(notice))
}
