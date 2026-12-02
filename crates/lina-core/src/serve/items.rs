//! The work view: its reads, the agents, the list of items and one item, each with an ETag so a view that reads again
//! on every event gets a 304 when nothing it shows changed; and its two writes, adding an item and answering a wait.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, Refusal, query};
use crate::store::AgentId;
use crate::work::{self, Answer, Answered, Filter, NewWait, WaitId};

/// How many finished items a list holds when it names no `limit`.
const FINISHED: i64 = 50;

pub(super) async fn agents(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let agents = app
        .store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"agents": agents})))
}

pub(super) async fn list(
    State(app): State<Arc<App>>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let agent = query(&uri, "agent").map(AgentId::new);
    let conversation = query(&uri, "conversation")
        .map(|value| value.parse::<Uuid>())
        .transpose()
        .map_err(|_| Refusal::InvalidFilter)?;
    // A limit below 1 is refused here, not by the store as an error.
    let limit = query(&uri, "limit")
        .map(|value| value.parse::<NonZeroU32>())
        .transpose()
        .map_err(|_| Refusal::InvalidFilter)?
        .map_or(FINISHED, |limit| i64::from(limit.get()));
    let filter = Filter {
        on_person: query(&uri, "on_person").as_deref() == Some("true"),
        agent: agent.as_ref(),
        conversation,
        finished: (query(&uri, "final").as_deref() == Some("true")).then_some(limit),
    };
    let items = app
        .store
        .shared(async |transaction| work::items(transaction, &filter).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"items": items})))
}

pub(super) async fn one(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| Refusal::UnknownItem)?;
    let item = app
        .store
        .shared(async |transaction| work::item(transaction, id).await)
        .await
        .map_err(Refusal::store)?
        .ok_or(Refusal::UnknownItem)?;
    Ok(tagged(&headers, &json!(item)))
}

/// The contract's `NewItem`. As talk does, a body that does not parse is an empty one.
#[derive(Default, Deserialize)]
struct NewItem {
    agent: Option<String>,
    text: Option<String>,
    due: Option<String>,
}

/// The contract's `Answer`: exactly one of three bodies, each with no other field, so a null or a stray field is not
/// read as absent.
#[derive(Deserialize)]
#[serde(untagged)]
enum AnswerBody {
    Option(OptionBody),
    Text(TextBody),
    Rest(RestBody),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionBody {
    option: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextBody {
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestBody {
    rest: AsRecommended,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AsRecommended {
    AsRecommended,
}

impl AnswerBody {
    fn answer(&self) -> Answer<'_> {
        match self {
            Self::Option(body) => Answer::Option(&body.option),
            Self::Text(body) => Answer::Text(&body.text),
            Self::Rest(RestBody {
                rest: AsRecommended::AsRecommended,
            }) => Answer::Rest,
        }
    }
}

pub(super) async fn add(State(app): State<Arc<App>>, body: Bytes) -> Result<Response, Refusal> {
    let Json(new) = Json::<NewItem>::from_bytes(&body).unwrap_or_default();
    let text = new.text.unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Err(Refusal::EmptyText);
    }
    let due = new
        .due
        .map(|due| NaiveDate::parse_from_str(&due, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| Refusal::InvalidDue)?;
    let agent = AgentId::new(new.agent.unwrap_or_default());
    let added = app
        .store
        .shared(async |transaction| {
            if !work::agent_served(transaction, &agent).await? {
                return Ok(None);
            }
            let new = NewWait {
                goal: None,
                task: None,
                what: text,
                why: "",
                recommend: "",
                material: "",
                awaited: None,
                once_key: None,
                options: &[],
                due,
            };
            let wait = work::wait_open(transaction, &agent, new)
                .await?
                .expect("a wait with no once_key always opens");
            work::item(transaction, wait.0).await
        })
        .await
        .map_err(Refusal::store)?;
    let item = added.ok_or(Refusal::UnknownAgent(agent))?;
    Ok((StatusCode::CREATED, Json(item)).into_response())
}

pub(super) async fn answer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| Refusal::UnknownItem)?;
    let Json(body) = Json::<AnswerBody>::from_bytes(&body).map_err(|_| Refusal::InvalidAnswer)?;
    let answer = body.answer();
    let answered = app
        .store
        .shared(async |transaction| {
            let waits = match work::wait_answer(transaction, WaitId(id), answer).await? {
                Answered::Ended(waits) => waits,
                Answered::Unknown => return Ok(Err(Refusal::UnknownItem)),
                Answered::NotOpen => return Ok(Err(Refusal::NotOpen)),
                Answered::NotAnOption => return Ok(Err(Refusal::NotAnOption)),
                Answered::NoRecommendation => return Ok(Err(Refusal::NoRecommendation)),
            };
            let mut items = Vec::new();
            for wait in waits {
                items.push(
                    work::item(transaction, wait.0)
                        .await?
                        .expect("a wait it ended is an item"),
                );
            }
            Ok(Ok(items))
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"items": answered?})).into_response())
}

/// The body with its ETag, or 304 with no body when the request already holds that ETag.
fn tagged(headers: &HeaderMap, body: &Value) -> Response {
    let body = body.to_string();
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let etag = format!("\"{:016x}\"", hasher.finish());
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|held| held.as_bytes() == etag.as_bytes())
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/json".to_owned()),
            (header::ETAG, etag),
        ],
        body,
    )
        .into_response()
}
