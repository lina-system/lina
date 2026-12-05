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
use crate::work::{self, NoticeId, NoticeRead};

/// How many notices the read holds.
const NEWEST: i64 = 100;

/// A notice's fields, from one row of `work.notices`. A sentence not yet come, or never come, reads as "". A tool
/// notice with that empty sentence is filled in Rust from its data.
macro_rules! notice {
    () => {
        "jsonb_build_object('id', notice_id, 'agent', agent, 'kind', kind, 'sentence', coalesce(sentence, ''),
            'data', data, 'item_id', item_id, 'at', extract(epoch FROM at)::bigint, 'read', read_at IS NOT NULL)"
    };
}

/// The same reference a tool notice's sentence is asked in: the goal's title, else the person's newest words.
macro_rules! reference {
    () => {
        "CASE WHEN kind = 'tool_failing' AND coalesce(sentence, '') = '' THEN coalesce(
            (SELECT g.title FROM work.goals g WHERE g.goal_id = item_id),
            (SELECT left(m.content, 300) FROM memory.messages m
                 JOIN memory.conversations c ON m.conversation_id = c.conversation_id::text
             WHERE c.agent_id = agent AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
             ORDER BY m.message_id DESC LIMIT 1),
            '') ELSE '' END"
    };
}

const LIST: &str = concat!(
    "SELECT ",
    notice!(),
    ", ",
    reference!(),
    " FROM work.notices ORDER BY at DESC, notice_id DESC LIMIT $1"
);

/// Older than the named notice in the read's order (`at`, then the id), so two notices that share `at` are neither
/// skipped nor repeated.
const LIST_BEFORE: &str = concat!(
    "SELECT ",
    notice!(),
    ", ",
    reference!(),
    " FROM work.notices
      WHERE (at, notice_id) < (SELECT at, notice_id FROM work.notices WHERE notice_id = $1)
      ORDER BY at DESC, notice_id DESC LIMIT $2"
);

const UNREAD: &str = "SELECT count(*) FROM work.notices WHERE read_at IS NULL";

const HAS: &str = "SELECT FROM work.notices WHERE notice_id = $1";

const ONE: &str = concat!(
    "SELECT ",
    notice!(),
    ", ",
    reference!(),
    " FROM work.notices WHERE notice_id = $1"
);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/notices", get(list))
        .route("/notices/read", post(read_through))
        .route("/notices/{id}/read", post(read))
}

/// A tool notice with no kept sentence reads as the sentence the core builds. Every other notice is unchanged.
fn show(mut notice: Value, reference: String) -> Value {
    if notice.get("kind").and_then(Value::as_str) == Some("tool_failing")
        && notice.get("sentence").and_then(Value::as_str) == Some("")
    {
        let built =
            crate::tool_notice::sentence(notice.get("data").unwrap_or(&Value::Null), &reference);
        notice["sentence"] = json!(built);
    }
    notice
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
            let notices: Vec<Value> = rows
                .iter()
                .map(|row| show(row.get(0), row.get(1)))
                .collect();
            let unread: i64 = transaction.query_one(UNREAD, &[]).await?.get(0);
            Ok(Some((notices, unread)))
        })
        .await
        .map_err(Refusal::store)?;
    let (notices, unread) = read.ok_or_else(unknown_notice)?;
    Ok(Json(json!({"notices": notices, "unread": unread})))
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
            Ok(Some(show(row.get(0), row.get(1))))
        })
        .await
        .map_err(Refusal::store)?;
    notice.map(Json).ok_or_else(unknown_notice)
}
