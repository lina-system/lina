//! The work view: its reads, the agents, the list of items and one item, each with an ETag so a view that reads again
//! on every event gets a 304 when nothing it shows changed; and its two writes, adding an item and answering a to-do.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, Refusal, query};
use crate::store::AgentId;
use crate::work::{self, Answer, Answered, Filter, NewTodo, TodoId};

/// How many finished items a list holds when it names no `limit`.
const FINISHED: i64 = 50;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents", get(agents))
        .route("/work/items", get(list).post(add))
        .route("/work/items/{id}", get(one))
        .route("/work/items/{id}/answer", post(answer))
}

fn invalid_filter() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_filter",
        "conversation must be a uuid and limit a whole number above 0",
    )
}

pub(super) fn unknown_item() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_item",
        "no goal, task or to-do has this id",
    )
}

fn bad_request(code: &'static str, message: &str) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, code, message)
}

fn refused(answered: Answered) -> Refusal {
    match answered {
        Answered::Unknown => unknown_item(),
        Answered::NotOpen => Refusal::new(
            StatusCode::CONFLICT,
            "not_open",
            "the item is not an open to-do",
        ),
        Answered::NotAnOption => bad_request("not_an_option", "the to-do offers no such option"),
        Answered::NoRecommendation => {
            bad_request("no_recommendation", "the to-do has no recommendation")
        }
        Answered::Ended(_) => unreachable!("an answer that ended to-dos is not refused"),
    }
}

async fn agents(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Refusal> {
    let agents = app
        .services
        .store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"agents": agents})))
}

async fn list(
    State(app): State<Arc<App>>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let agent = query(&uri, "agent").map(AgentId::new);
    let conversation = query(&uri, "conversation")
        .map(|value| value.parse::<Uuid>())
        .transpose()
        .map_err(|_| invalid_filter())?;
    // A limit below 1 is refused here, not by the store as an error.
    let limit = query(&uri, "limit")
        .map(|value| value.parse::<NonZeroU32>())
        .transpose()
        .map_err(|_| invalid_filter())?
        .map_or(FINISHED, |limit| i64::from(limit.get()));
    let filter = Filter {
        on_person: query(&uri, "on_person").as_deref() == Some("true"),
        agent: agent.as_ref(),
        conversation,
        finished: (query(&uri, "final").as_deref() == Some("true")).then_some(limit),
    };
    let items = app
        .services
        .store
        .shared(async |transaction| work::items(transaction, &filter).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"items": items})))
}

async fn one(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let item = app
        .services
        .store
        .shared(async |transaction| work::item(transaction, id).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(unknown_item)?;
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

async fn add(State(app): State<Arc<App>>, body: Bytes) -> Result<Response, Refusal> {
    let Json(new) = Json::<NewItem>::from_bytes(&body).unwrap_or_default();
    let text = new.text.unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Err(bad_request("empty_text", "text is empty"));
    }
    let due = new
        .due
        .map(|due| NaiveDate::parse_from_str(&due, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| bad_request("invalid_due", "due must be a date as YYYY-MM-DD"))?;
    let agent = AgentId::new(new.agent.unwrap_or_default());
    let added = app
        .services
        .store
        .shared(async |transaction| {
            if !work::agent_served(transaction, &agent).await? {
                return Ok(None);
            }
            let new = NewTodo {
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
            let todo = work::todo_open(transaction, &agent, new)
                .await?
                .expect("a to-do with no once_key always opens");
            work::item(transaction, todo.0).await
        })
        .await
        .map_err(Refusal::store)?;
    let item = added.ok_or_else(|| Refusal::unknown_agent(&agent))?;
    Ok((StatusCode::CREATED, Json(item)).into_response())
}

async fn answer(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let Json(body) = Json::<AnswerBody>::from_bytes(&body).map_err(|_| {
        bad_request(
            "invalid_answer",
            "the body holds exactly one of option, text and rest: as_recommended",
        )
    })?;
    let answer = body.answer();
    let answered = app
        .services
        .store
        .shared(async |transaction| {
            let todos = match work::todo_answer(transaction, TodoId(id), answer).await? {
                Answered::Ended(todos) => todos,
                refusal => return Ok(Err(refused(refusal))),
            };
            let mut items = Vec::new();
            for todo in todos {
                items.push(
                    work::item(transaction, todo.0)
                        .await?
                        .expect("a to-do it ended is an item"),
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
