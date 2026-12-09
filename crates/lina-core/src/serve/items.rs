//! The work view: its reads, the agents, the list of items and one item, each with an ETag so a view that reads again
//! on every event gets a 304 when nothing it shows changed; and its writes: marking a goal done, renaming a goal,
//! giving a goal an area, opening again a to-do the person ended, cancelling a silent run, adding an item and
//! answering a to-do, which for a question that became the person's to-do (crate::ask::todo), a decision a goal's end
//! opened, or a to-do an agent opened outside a goal, and for each to-do of that kind the answer also ends as the same
//! decision, starts the turn that carries the answer. `keep` on a decision's to-do ends it and starts no turn. Empty
//! text on a to-do an agent opened outside a goal ends it and starts no turn.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::gate::Device;
use super::{App, Refusal, query, talk};
use crate::ask::grant;
use crate::ask::todo::{APPROVE, KEEP, Key, Kind, Setting};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::Opener;
use crate::work::{
    self, Answer, Answered, AreaSet, Filter, GoalId, Item, Marked, NewTodo, OpenedBy, Renamed,
    Reopened, RunId, TodoId,
};

/// How many finished items a list holds when it names no `limit`.
const FINISHED: i64 = 50;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents", get(agents))
        .route("/work/items", get(list).post(add))
        .route("/work/items/{id}", get(one))
        .route("/work/items/{id}/answer", post(answer))
        .route("/work/items/{id}/done", post(done))
        .route("/work/items/{id}/title", post(title))
        .route("/work/items/{id}/area", post(area))
        .route("/work/items/{id}/reopen", post(reopen))
        .route("/runs/{run}/cancel", post(cancel))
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
        Answered::Judgement => {
            bad_request("judgement", "a judgement takes the person's own answer")
        }
        Answered::NotEndable => bad_request("not_endable", "this to-do needs an answer"),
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
        hold: app.hold,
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
        .shared(async |transaction| work::item(transaction, id, app.hold).await)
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

/// The contract's `NewTitle`. A body that does not parse is an empty title.
#[derive(Default, Deserialize)]
struct NewTitle {
    title: Option<String>,
}

/// The contract's `NewArea`. A body that does not parse is an empty area.
#[derive(Default, Deserialize)]
struct NewArea {
    area: Option<String>,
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
    enum Added {
        Item(Item),
        UnknownAgent(AgentId),
        NoAgent,
    }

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
    let named = new.agent;
    let added = app
        .services
        .store
        .shared(async |transaction| {
            let agent = match named {
                Some(id) => AgentId::new(id),
                None => match work::person(transaction).await?.lina_agent {
                    Some(id) => AgentId::new(id),
                    None => return Ok(Added::NoAgent),
                },
            };
            if !work::agent_served(transaction, &agent).await? {
                return Ok(Added::UnknownAgent(agent));
            }
            let new = NewTodo {
                goal: None,
                task: None,
                what: text,
                why: "",
                recommend: "",
                material: "",
                once_key: None,
                options: &[],
                due,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Person,
            };
            let todo = work::todo_open(transaction, &agent, new)
                .await?
                .expect("a to-do with no once_key always opens");
            Ok(match work::item(transaction, todo.0, app.hold).await? {
                Some(item) => Added::Item(item),
                None => Added::UnknownAgent(agent),
            })
        })
        .await
        .map_err(Refusal::store)?;
    match added {
        Added::Item(item) => Ok((StatusCode::CREATED, Json(item)).into_response()),
        Added::UnknownAgent(agent) => Err(Refusal::unknown_agent(&agent)),
        Added::NoAgent => Err(bad_request("no_agent", "name an agent, or set lina_agent")),
    }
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
    let answer = match body.answer() {
        Answer::Text(words) if words.trim().is_empty() => Answer::Text(""),
        other => other,
    };
    let todo = TodoId(id);
    let keeper = app
        .services
        .store
        .shared(async |transaction| work::todo_keeper(transaction, todo).await)
        .await
        .map_err(Refusal::store)?;
    if let Some(keeper) = keeper {
        return answer_todo(&app, todo, answer, &keeper).await;
    }
    let answered = app
        .services
        .store
        .shared(async |transaction| {
            let todos = match work::todo_answer(transaction, todo, answer).await? {
                Answered::Ended(todos) => todos,
                refusal => return Ok(Err(refused(refusal))),
            };
            Ok(Ok(ended(transaction, todos, app.hold).await?))
        })
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({"items": answered?})).into_response())
}

async fn reopen(State(app): State<Arc<App>>, Path(id): Path<String>) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_todo())?;
    let item = app
        .services
        .store
        .shared(async |transaction| {
            Ok(match work::todo_reopen(transaction, TodoId(id)).await? {
                Reopened::Open => Ok(work::item(transaction, id, app.hold)
                    .await?
                    .expect("a reopened to-do is an item")),
                Reopened::Unknown => Err(unknown_todo()),
                Reopened::Refused => Err(Refusal::new(
                    StatusCode::CONFLICT,
                    "not_reopenable",
                    "the to-do is open, or an answer or the core ended it",
                )),
            })
        })
        .await
        .map_err(Refusal::store)??;
    Ok(Json(item).into_response())
}

fn unknown_todo() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_item",
        "no to-do has this id",
    )
}

/// The person marks a goal done, which accepts every file of its runs. It answers the goal's item.
async fn done(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(id): Path<String>,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let item = app
        .services
        .store
        .shared(async |transaction| {
            Ok(
                match work::goal_done_by_person(transaction, GoalId(id)).await? {
                    Marked::Done => Ok(work::item(transaction, id, app.hold)
                        .await?
                        .expect("a goal is an item")),
                    Marked::Unknown => Err(unknown_item()),
                    Marked::Refused => Err(Refusal::new(
                        StatusCode::CONFLICT,
                        "not_done",
                        "the goal is not open, or a task is planned or a run has no verdict",
                    )),
                },
            )
        })
        .await
        .map_err(Refusal::store)??;
    Ok(Json(item).into_response())
}

fn unknown_goal() -> Refusal {
    Refusal::new(StatusCode::NOT_FOUND, "unknown_item", "no goal has this id")
}

/// The person renames a goal. An empty title is refused before the store, and the earlier title stays.
async fn title(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_goal())?;
    let Json(new) = Json::<NewTitle>::from_bytes(&body).unwrap_or_default();
    let title = new.title.unwrap_or_default();
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(bad_request("empty_title", "the title is empty"));
    }
    let item = app
        .services
        .store
        .shared(async |transaction| {
            Ok(
                match work::goal_rename_by_person(transaction, GoalId(id), &title).await? {
                    Renamed::Changed | Renamed::Unchanged => {
                        Ok(work::item(transaction, id, app.hold)
                            .await?
                            .expect("a goal is an item"))
                    }
                    Renamed::Unknown => Err(unknown_goal()),
                },
            )
        })
        .await
        .map_err(Refusal::store)??;
    Ok(Json(item).into_response())
}

/// The person gives a goal an area, or changes the area it has. An empty area is refused before the store,
/// and so are the names `inbox` and `brain`: `inbox` is where a goal with no area keeps its files, and
/// `brain` is the wiki repository.
async fn area(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_goal())?;
    let Json(new) = Json::<NewArea>::from_bytes(&body).unwrap_or_default();
    let area = new.area.unwrap_or_default();
    let area = area.trim().to_owned();
    if area.is_empty() {
        return Err(bad_request("empty_area", "the area is empty"));
    }
    if area == crate::forge::INBOX || area == crate::forge::BRAIN {
        let message = if area == crate::forge::INBOX {
            "inbox is the repository of a goal with no area"
        } else {
            "brain is the wiki repository, not an area"
        };
        return Err(bad_request("reserved_area", message));
    }
    if !work::valid_area(&area) {
        return Err(bad_request(
            "invalid_area",
            "the area must be a single repository name",
        ));
    }
    let item = app
        .services
        .store
        .shared(async |transaction| {
            Ok(
                match work::goal_area_by_person(transaction, GoalId(id), &area).await? {
                    AreaSet::Changed | AreaSet::Unchanged => {
                        Ok(work::item(transaction, id, app.hold)
                            .await?
                            .expect("a goal is an item"))
                    }
                    AreaSet::Unknown => Err(unknown_goal()),
                    AreaSet::NotOpen => Err(Refusal::new(
                        StatusCode::CONFLICT,
                        "not_open",
                        "the goal is not open",
                    )),
                    AreaSet::Invalid => Err(bad_request(
                        "invalid_area",
                        "the area must be a single repository name",
                    )),
                },
            )
        })
        .await
        .map_err(Refusal::store)??;
    Ok(Json(item).into_response())
}

/// The person cancels a run whose machine is silent; its task's next attempt is queued at once.
async fn cancel(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(run): Path<String>,
) -> Result<StatusCode, Refusal> {
    let not_silent = || Refusal::new(StatusCode::CONFLICT, "not_silent", "the run is not silent");
    let run = RunId(Uuid::parse_str(&run).map_err(|_| not_silent())?);
    let cancelled = app
        .services
        .store
        .shared(async |transaction| work::run_cancel_silent(transaction, run, app.hold).await)
        .await
        .map_err(Refusal::store)?;
    if !cancelled {
        return Err(not_silent());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Answers a to-do in its keeper's scope. Each to-do the answer ends that is a question that became the person's to-do,
/// a decision a goal's end opened, or a to-do the keeper opened outside a goal, gets a new turn of the owner's that
/// carries its answer, in the conversation its key names or else in the keeper's conversation, in the same commit; the
/// turn joins its conversation's queue as a talk turn does. `keep` on a decision's to-do ends it and starts no turn.
/// Empty text on a to-do the keeper opened outside a goal ends it and starts no turn. With the keeper no longer
/// served, the answer starts no turn. An approval given here lets the call it was asked for run once without asking
/// again.
async fn answer_todo(
    app: &Arc<App>,
    todo: TodoId,
    answer: Answer<'_>,
    keeper: &AgentId,
) -> Result<Response, Refusal> {
    let mut waiting = app.waiting.lock().await;
    let answered = app
        .services
        .store
        .scoped(keeper, async |transaction| {
            let row = crate::talk::agent(transaction, keeper).await?;
            if let Answer::Text(words) = answer
                && let Some(told) = work::todo_told(transaction, todo).await?
                && let Some(once_key) = told.once_key.as_deref()
                && Setting::of(once_key, words).is_some_and(|setting| !setting.long_enough())
            {
                return Ok(Err(bad_request(
                    "secret_too_short",
                    &format!(
                        "a value for a skill's variable needs at least {} characters, so that it can be masked \
                         wherever a command shows it; the card stays open",
                        crate::work::secrets::SHORTEST
                    ),
                )));
            }
            let todos = match work::todo_answer(transaction, todo, answer).await? {
                Answered::Ended(todos) => todos,
                refusal => return Ok(Err(refused(refusal))),
            };
            let (mut turns, mut settings) = (Vec::new(), Vec::new());
            for &ended in &todos {
                let Some(told) = work::todo_told(transaction, ended).await? else {
                    continue;
                };
                // A once_key that names no question and no decision is the core's own raise, which no agent waits on.
                let key = match told.once_key.as_deref().map(Key::parse) {
                    None => None,
                    Some(None) => continue,
                    Some(key) => key,
                };
                if matches!(
                    (&key, answer),
                    (Some(Key::Decision { .. }), Answer::Option(KEEP))
                ) {
                    continue;
                }
                if key.is_none() && matches!(answer, Answer::Text("")) {
                    continue;
                }
                if let (
                    true,
                    Some(Key::Question {
                        kind: Kind::Approval,
                        conversation,
                        content_version,
                        ..
                    }),
                    Answer::Option(APPROVE),
                ) = (ended == todo, &key, answer)
                {
                    // The turns read the stored grant. The keeper is the agent of
                    // the key's conversation, as the grant's foreign key needs: only Todo::open writes a question's key,
                    // with a turn's agent and conversation, and memory.turns ties the two.
                    grant::grant(transaction, keeper, *conversation, content_version, &told.what)
                        .await?;
                    // A card that names an `ssh` machine is approved for its rule there until the conversation
                    // ends (crate::policy::command_card).
                    let lasting = told
                        .approval
                        .as_ref()
                        .map(|approval| crate::policy::lasting_keys_of(&approval["data"]))
                        .unwrap_or_default();
                    for key in lasting {
                        grant::grant(transaction, keeper, *conversation, &key, &told.what).await?;
                    }
                }
                let Some(row) = &row else { continue };
                let conversation = match &key {
                    Some(Key::Question { conversation, .. }) => *conversation,
                    Some(Key::Decision { .. }) | None => {
                        crate::talk::app_conversation(transaction, keeper, row).await?
                    }
                };
                // A secret answer goes only to the conversation's shell, so the turn it starts does not quote it. An
                // option of its card, Skip, gives no value, and the skill is not asked for it again.
                let setting = match (told.once_key.as_deref(), answer) {
                    (Some(once_key), Answer::Text(value)) => Setting::of(once_key, value),
                    (Some(once_key), Answer::Option(_)) => Setting::declined(once_key),
                    _ => None,
                };
                let said = match (setting, answer) {
                    (Some(setting), Answer::Option(option)) => {
                        settings.push(setting);
                        option.to_owned()
                    }
                    (Some(setting), _) => {
                        let said = format!(
                            "given. {} is set for this conversation's commands; its value is not shown",
                            setting.variable
                        );
                        settings.push(setting);
                        said
                    }
                    (None, _) => told.answer.clone(),
                };
                let words = format!(
                    "My answer to \"{}\": {said}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer.",
                    told.what
                );
                let native = Some(json!({"answers": ended.0}));
                // A goal's session starts each turn with no stored lines, so its turn carries the goal's digest.
                let turn = match crate::goal::of_conversation(transaction, conversation).await? {
                    Some(goal) => {
                        crate::goal::admit_words(
                            transaction,
                            &goal,
                            row,
                            Uuid::new_v4(),
                            &words,
                            &[],
                            native,
                        )
                        .await?
                    }
                    None => {
                        crate::talk::queue(
                            transaction,
                            keeper,
                            row,
                            conversation,
                            Uuid::new_v4(),
                            Opener::Owner,
                            &words,
                            &[],
                            native,
                        )
                        .await?
                    }
                };
                turns.push(turn);
            }
            Ok(Ok((
                ended(transaction, todos, app.hold).await?,
                turns,
                settings,
            )))
        })
        .await
        .map_err(Refusal::store)?;
    let (items, turns, settings) = answered?;
    for setting in settings {
        setting.set(&app.services.shells);
    }
    for turn in turns {
        // An answer has no client to read the turn's frames.
        let (frames, _) = mpsc::unbounded_channel();
        talk::push(app, &mut waiting, (turn, frames, app.stops.subscribe()));
    }
    Ok(Json(json!({"items": items})).into_response())
}

/// The items of the to-dos an answer ended.
async fn ended(
    transaction: &Transaction<'_>,
    todos: Vec<TodoId>,
    hold: Duration,
) -> Result<Vec<Item>, StoreError> {
    let mut items = Vec::new();
    for todo in todos {
        items.push(
            work::item(transaction, todo.0, hold)
                .await?
                .expect("a to-do it ended is an item"),
        );
    }
    Ok(items)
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
