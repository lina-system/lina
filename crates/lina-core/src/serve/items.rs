//! Work view, reports and notices: `/agents`, `/work/items*`, `/runs/{run}/cancel`, `/reports*`, and `/notices*`.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, Res, json_field, query, tagged, talk};
use crate::ask::grant;
use crate::ask::todo::{APPROVE, KEEP, Key, Kind, Setting};
use crate::store::{AgentId, StoreError, Transaction};
use crate::talk::Opener;
use crate::work::{
    self, Answer, Answered, AreaSet, Filter, GoalId, Item, Marked, NewTodo, NoticeId, NoticeRead,
    OpenedBy, Renamed, Reopened, RunId, TodoId,
};

const FINISHED: i64 = 50;
const NEWEST_NOTICES: i64 = 100;

macro_rules! report_summary {
    () => {
        "'id', report_id, 'title', title, 'summary', summary, 'agent', agent, 'item_id', item_id,
         'private', private, 'version', newest, 'createdAt', extract(epoch FROM created_at)::bigint,
         'updatedAt', extract(epoch FROM updated_at)::bigint"
    };
}
const REPORTS_LIST: &str = concat!(
    "SELECT jsonb_build_object(",
    report_summary!(),
    ") FROM work.reports WHERE version = newest AND ($1::text IS NULL OR item_id = $1) ORDER BY updated_at DESC, report_id"
);
const REPORT_ONE: &str = concat!(
    "SELECT jsonb_build_object(",
    report_summary!(),
    ", 'body', body, 'shownVersion', version, 'versions', (
        SELECT jsonb_agg(jsonb_build_object('version', w.version, 'at', extract(epoch FROM w.at)::bigint, 'title', w.title, 'summary', w.summary) ORDER BY w.version)
        FROM work.reports w WHERE w.report_id = r.report_id))
    FROM work.reports r WHERE report_id = $1 AND version = coalesce($2::bigint, newest)"
);

macro_rules! notice_obj {
    () => {
        "jsonb_build_object('id', notice_id, 'agent', agent, 'kind', kind, 'sentence', coalesce(sentence, ''),
            'data', data, 'item_id', item_id, 'at', extract(epoch FROM at)::bigint, 'read', read_at IS NOT NULL)"
    };
}
const NOTICES_LIST: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM work.notices ORDER BY at DESC, notice_id DESC LIMIT $1"
);
/// Keyset pagination by `(at, notice_id)` so notices sharing `at` are neither skipped nor repeated.
const NOTICES_BEFORE: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM work.notices WHERE (at, notice_id) < (SELECT at, notice_id FROM work.notices WHERE notice_id = $1) ORDER BY at DESC, notice_id DESC LIMIT $2"
);
const NOTICES_UNREAD: &str = "SELECT count(*) FROM work.notices WHERE read_at IS NULL";
const NOTICE_HAS: &str = "SELECT FROM work.notices WHERE notice_id = $1";
const NOTICE_ONE: &str = concat!(
    "SELECT ",
    notice_obj!(),
    " FROM work.notices WHERE notice_id = $1"
);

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
        .route("/reports", get(reports))
        .route("/reports/{id}", get(report))
        .route("/notices", get(notices))
        .route("/notices/read", post(notices_read_through))
        .route("/notices/{id}/read", post(notice_read))
}

fn invalid_filter() -> Refusal {
    Refusal::bad_request(
        "invalid_filter",
        "conversation must be a uuid and limit a whole number above 0",
    )
}
pub(super) fn unknown_item() -> Refusal {
    Refusal::not_found("unknown_item", "no goal, task or to-do has this id")
}
fn unknown_goal() -> Refusal {
    Refusal::not_found("unknown_item", "no goal has this id")
}
fn unknown_notice() -> Refusal {
    Refusal::not_found("unknown_notice", "no notice has this id")
}

fn refused(answered: Answered) -> Refusal {
    match answered {
        Answered::Unknown => unknown_item(),
        Answered::NotOpen => Refusal::conflict("not_open", "the item is not an open to-do"),
        Answered::NotAnOption => {
            Refusal::bad_request("not_an_option", "the to-do offers no such option")
        }
        Answered::NoRecommendation => {
            Refusal::bad_request("no_recommendation", "the to-do has no recommendation")
        }
        Answered::Judgement => {
            Refusal::bad_request("judgement", "a judgement takes the person's own answer")
        }
        Answered::NotEndable => Refusal::bad_request("not_endable", "this to-do needs an answer"),
        Answered::Ended(_) => unreachable!("an answer that ended to-dos is not refused"),
    }
}

async fn load_item(tx: &Transaction<'_>, id: Uuid, hold: Duration) -> Result<Item, StoreError> {
    Ok(work::item(tx, id, hold)
        .await?
        .expect("an updated goal or to-do is an item"))
}

async fn agents(State(app): AppState, headers: HeaderMap) -> Res {
    let agents = app.shared(async |tx| work::agents(tx).await).await?;
    Ok(tagged(&headers, &json!({"agents": agents})))
}

async fn list(State(app): AppState, uri: Uri, headers: HeaderMap) -> Res {
    let agent = query(&uri, "agent").map(AgentId::new);
    let conversation = query(&uri, "conversation")
        .map(|v| v.parse::<Uuid>())
        .transpose()
        .map_err(|_| invalid_filter())?;
    // A limit below 1 is refused here, not by the store as an error.
    let limit = query(&uri, "limit")
        .map(|v| v.parse::<NonZeroU32>())
        .transpose()
        .map_err(|_| invalid_filter())?
        .map_or(FINISHED, |l| i64::from(l.get()));
    let filter = Filter {
        on_person: query(&uri, "on_person").as_deref() == Some("true"),
        agent: agent.as_ref(),
        conversation,
        finished: (query(&uri, "final").as_deref() == Some("true")).then_some(limit),
        hold: app.hold,
    };
    let items = app
        .shared(async |tx| work::items(tx, &filter).await)
        .await?;
    Ok(tagged(&headers, &json!({"items": items})))
}

async fn one(State(app): AppState, Path(id): Path<String>, headers: HeaderMap) -> Res {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let item = app
        .shared(async |tx| work::item(tx, id, app.hold).await)
        .await?
        .ok_or_else(unknown_item)?;
    Ok(tagged(&headers, &json!(item)))
}

#[derive(Default, Deserialize)]
struct NewItem {
    agent: Option<String>,
    text: Option<String>,
    due: Option<String>,
}

/// Exactly one of `option`, `text`, or `rest: as_recommended`, rejecting nulls and stray fields.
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

async fn add(State(app): AppState, body: Bytes) -> Res {
    let Json(new) = Json::<NewItem>::from_bytes(&body).unwrap_or_default();
    let text = new.text.unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Err(Refusal::bad_request("empty_text", "text is empty"));
    }
    let due = new
        .due
        .map(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| Refusal::bad_request("invalid_due", "due must be a date as YYYY-MM-DD"))?;
    let named = new.agent;
    let item = app
        .shared(async |tx| {
            let agent = match named {
                Some(id) => AgentId::new(id),
                None => match work::person(tx).await?.lina_agent {
                    Some(id) => AgentId::new(id),
                    None => {
                        return Ok(Err(Refusal::bad_request(
                            "no_agent",
                            "name an agent, or set lina_agent",
                        )));
                    }
                },
            };
            if !work::agent_served(tx, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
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
            let todo = work::todo_open(tx, &agent, new)
                .await?
                .expect("a to-do with no once_key always opens");
            Ok(work::item(tx, todo.0, app.hold)
                .await?
                .ok_or_else(|| Refusal::unknown_agent(&agent)))
        })
        .await??;
    Ok((StatusCode::CREATED, Json(item)).into_response())
}

async fn answer(State(app): AppState, Path(id): Path<String>, body: Bytes) -> JsonRes {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let Json(body) = Json::<AnswerBody>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_answer",
            "the body holds exactly one of option, text and rest: as_recommended",
        )
    })?;
    let answer = match &body {
        AnswerBody::Option(b) => Answer::Option(&b.option),
        AnswerBody::Text(b) if b.text.trim().is_empty() => Answer::Text(""),
        AnswerBody::Text(b) => Answer::Text(&b.text),
        AnswerBody::Rest(RestBody {
            rest: AsRecommended::AsRecommended,
        }) => Answer::Rest,
    };
    let todo = TodoId(id);
    if let Some(keeper) = app
        .shared(async |tx| work::todo_keeper(tx, todo).await)
        .await?
    {
        return answer_todo(&app, todo, answer, &keeper).await;
    }
    let items = app
        .shared(async |tx| {
            let todos = match work::todo_answer(tx, todo, answer).await? {
                Answered::Ended(todos) => todos,
                r => return Ok(Err(refused(r))),
            };
            let mut items = Vec::with_capacity(todos.len());
            for ended in todos {
                items.push(load_item(tx, ended.0, app.hold).await?);
            }
            Ok(Ok(items))
        })
        .await??;
    Ok(Json(json!({"items": items})))
}

async fn reopen(State(app): AppState, Path(id): Path<String>) -> JsonRes<Item> {
    let unknown = || Refusal::not_found("unknown_item", "no to-do has this id");
    let id = Uuid::parse_str(&id).map_err(|_| unknown())?;
    let item = app
        .shared(async |tx| {
            Ok(match work::todo_reopen(tx, TodoId(id)).await? {
                Reopened::Open => Ok(load_item(tx, id, app.hold).await?),
                Reopened::Unknown => Err(unknown()),
                Reopened::Refused => Err(Refusal::conflict(
                    "not_reopenable",
                    "the to-do is open, or an answer or the core ended it",
                )),
            })
        })
        .await??;
    Ok(Json(item))
}

async fn done(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes<Item> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_item())?;
    let item = app
        .shared(async |tx| {
            Ok(match work::goal_done_by_person(tx, GoalId(id)).await? {
                Marked::Done => Ok(load_item(tx, id, app.hold).await?),
                Marked::Unknown => Err(unknown_item()),
                Marked::Refused => Err(Refusal::conflict(
                    "not_done",
                    "the goal is not open, or a task is planned or a run has no verdict",
                )),
            })
        })
        .await??;
    Ok(Json(item))
}

async fn title(
    State(app): AppState,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_goal())?;
    let title = json_field(Ok(body), "title")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Refusal::bad_request("empty_title", "the title is empty"))?;
    let item = app
        .shared(async |tx| {
            Ok(
                match work::goal_rename_by_person(tx, GoalId(id), &title).await? {
                    Renamed::Changed | Renamed::Unchanged => Ok(load_item(tx, id, app.hold).await?),
                    Renamed::Unknown => Err(unknown_goal()),
                },
            )
        })
        .await??;
    Ok(Json(item))
}

async fn area(
    State(app): AppState,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_goal())?;
    let area = json_field(Ok(body), "area")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Refusal::bad_request("empty_area", "the area is empty"))?;
    if area == crate::forge::INBOX || area == crate::forge::BRAIN {
        let message = if area == crate::forge::INBOX {
            "inbox is the repository of a goal with no area"
        } else {
            "brain is the wiki repository, not an area"
        };
        return Err(Refusal::bad_request("reserved_area", message));
    }
    let invalid =
        || Refusal::bad_request("invalid_area", "the area must be a single repository name");
    if !work::valid_area(&area) {
        return Err(invalid());
    }
    let item = app
        .shared(async |tx| {
            Ok(
                match work::goal_area_by_person(tx, GoalId(id), &area).await? {
                    AreaSet::Changed | AreaSet::Unchanged => Ok(load_item(tx, id, app.hold).await?),
                    AreaSet::Unknown => Err(unknown_goal()),
                    AreaSet::NotOpen => Err(Refusal::conflict("not_open", "the goal is not open")),
                    AreaSet::Invalid => Err(invalid()),
                },
            )
        })
        .await??;
    Ok(Json(item))
}

async fn cancel(State(app): AppState, _device: Device, Path(run): Path<String>) -> Res<StatusCode> {
    let not_silent = || Refusal::conflict("not_silent", "the run is not silent");
    let run = RunId(Uuid::parse_str(&run).map_err(|_| not_silent())?);
    if !app
        .shared(async |tx| work::run_cancel_silent(tx, run, app.hold).await)
        .await?
    {
        return Err(not_silent());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Answers a to-do in its keeper's scope; ended questions, decisions, or keeper-opened to-dos get a follow-up turn
/// (`keep` on a decision and empty text on an outside-goal to-do start no turn).
async fn answer_todo(
    app: &Arc<App>,
    todo: TodoId,
    answer: Answer<'_>,
    keeper: &AgentId,
) -> JsonRes {
    let mut waiting = app.waiting.lock().await;
    let (items, turns, settings) = app
        .scoped(keeper, async |tx| {
            let row = crate::talk::agent(tx, keeper).await?;
            if let Answer::Text(words) = answer
                && let Some(told) = work::todo_told(tx, todo).await?
                && let Some(once_key) = told.once_key.as_deref()
                && Setting::of(once_key, words).is_some_and(|s| !s.long_enough())
            {
                return Ok(Err(Refusal::bad_request(
                    "secret_too_short",
                    format!(
                        "a value for a skill's variable needs at least {} characters, so that it can be masked \
                         wherever a command shows it; the card stays open",
                        crate::work::secrets::SHORTEST
                    ),
                )));
            }
            let todos = match work::todo_answer(tx, todo, answer).await? {
                Answered::Ended(todos) => todos,
                r => return Ok(Err(refused(r))),
            };
            let (mut turns, mut settings) = (Vec::new(), Vec::new());
            for &ended in &todos {
                let Some(told) = work::todo_told(tx, ended).await? else { continue };
                // A once_key that names no question and no decision is the core's own raise, which no agent waits on.
                let key = match told.once_key.as_deref().map(Key::parse) {
                    None => None,
                    Some(None) => continue,
                    Some(key) => key,
                };
                if matches!((&key, answer), (Some(Key::Decision { .. }), Answer::Option(KEEP)))
                    || (key.is_none() && matches!(answer, Answer::Text("")))
                {
                    continue;
                }
                if let (
                    true,
                    Some(Key::Question { kind: Kind::Approval, conversation, content_version, .. }),
                    Answer::Option(APPROVE),
                ) = (ended == todo, &key, answer)
                {
                    grant::grant(tx, keeper, *conversation, content_version, &told.what).await?;
                    // `ssh` cards also grant lasting keys for the conversation.
                    let lasting = told
                        .approval
                        .as_ref()
                        .map(|a| crate::policy::lasting_keys_of(&a["data"]))
                        .unwrap_or_default();
                    for key in lasting {
                        grant::grant(tx, keeper, *conversation, &key, &told.what).await?;
                    }
                }
                let Some(row) = &row else { continue };
                let conversation = match &key {
                    Some(Key::Question { conversation, .. }) => *conversation,
                    Some(Key::Decision { .. }) | None => {
                        crate::talk::app_conversation(tx, keeper, row).await?
                    }
                };
                // Secret answers go only to the conversation's shell so the follow-up turn does not quote the value.
                let setting = match (told.once_key.as_deref(), answer) {
                    (Some(k), Answer::Text(v)) => Setting::of(k, v),
                    (Some(k), Answer::Option(_)) => Setting::declined(k),
                    _ => None,
                };
                let said = match (setting, answer) {
                    (Some(s), Answer::Option(option)) => {
                        settings.push(s);
                        option.to_owned()
                    }
                    (Some(s), _) => {
                        let msg = format!(
                            "given. {} is set for this conversation's commands; its value is not shown",
                            s.variable
                        );
                        settings.push(s);
                        msg
                    }
                    (None, _) => told.answer.clone(),
                };
                let words = format!(
                    "My answer to \"{}\": {said}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer.",
                    told.what
                );
                let native = Some(json!({"answers": ended.0}));
                // Goal sessions start with no stored lines, so goal turns carry the goal digest.
                let turn = match crate::goal::of_conversation(tx, conversation).await? {
                    Some(goal) => {
                        crate::goal::admit_words(tx, &goal, row, Uuid::new_v4(), &words, &[], native).await?
                    }
                    None => {
                        crate::talk::queue(
                            tx, keeper, row, conversation, Uuid::new_v4(), Opener::Owner, &words, &[], native,
                        ).await?
                    }
                };
                turns.push(turn);
            }
            let mut items = Vec::with_capacity(todos.len());
            for ended in todos {
                items.push(load_item(tx, ended.0, app.hold).await?);
            }
            Ok(Ok((items, turns, settings)))
        })
        .await??;
    for setting in settings {
        setting.set(&app.services.shells);
    }
    for turn in turns {
        talk::push_quiet(app, &mut waiting, turn);
    }
    Ok(Json(json!({"items": items})))
}

async fn reports(State(app): AppState, uri: Uri) -> JsonRes {
    let item = query(&uri, "item");
    let reports: Vec<Value> = app
        .shared(async |tx| {
            Ok(tx
                .query(REPORTS_LIST, &[&item])
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect())
        })
        .await?;
    Ok(Json(json!({"reports": reports})))
}

async fn report(State(app): AppState, Path(id): Path<String>, uri: Uri) -> JsonRes {
    let version = match query(&uri, "version") {
        None => None,
        Some(text) => match text.parse::<i64>() {
            Ok(v) if v >= 1 => Some(v),
            _ => {
                return Err(Refusal::bad_request(
                    "invalid_version",
                    "version must be a whole number from 1",
                ));
            }
        },
    };
    let report: Option<Value> = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(REPORT_ONE, &[&id, &version])
                .await?
                .map(|r| r.get(0)))
        })
        .await?;
    report
        .map(Json)
        .ok_or_else(|| Refusal::not_found("unknown_report", "no report or version has this id"))
}

async fn with_sentence(app: &App, mut notice: Value) -> Result<Value, Refusal> {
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
    let reference = app
        .scoped(&agent, async |tx| {
            work::notice_reference(tx, item, &id).await
        })
        .await?;
    notice["sentence"] = json!((speech.sentence)(
        notice.get("data").unwrap_or(&Value::Null),
        &reference
    ));
    Ok(notice)
}

async fn notices(State(app): AppState, uri: Uri) -> JsonRes {
    let before = query(&uri, "before")
        .map(|v| Uuid::parse_str(&v).map_err(|_| unknown_notice()))
        .transpose()?;
    let (notices, unread) = app
        .shared(async |tx| {
            if let Some(id) = before
                && tx.query_opt(NOTICE_HAS, &[&id]).await?.is_none()
            {
                return Ok(None);
            }
            let rows = match before {
                Some(id) => tx.query(NOTICES_BEFORE, &[&id, &NEWEST_NOTICES]).await?,
                None => tx.query(NOTICES_LIST, &[&NEWEST_NOTICES]).await?,
            };
            let notices: Vec<Value> = rows.iter().map(|r| r.get(0)).collect();
            let unread: i64 = tx.query_one(NOTICES_UNREAD, &[]).await?.get(0);
            Ok(Some((notices, unread)))
        })
        .await?
        .ok_or_else(unknown_notice)?;
    let mut spoken = Vec::with_capacity(notices.len());
    for notice in notices {
        spoken.push(with_sentence(&app, notice).await?);
    }
    Ok(Json(json!({"notices": spoken, "unread": unread})))
}

async fn notices_read_through(State(app): AppState, body: Bytes) -> JsonRes {
    let through = json_field(Ok(body), "through")
        .and_then(|s| Uuid::parse_str(&s).ok())
        .ok_or_else(unknown_notice)?;
    let unread = app
        .shared(async |tx| {
            if work::notices_read_through(tx, NoticeId(through)).await? == NoticeRead::Unknown {
                return Ok(None);
            }
            Ok(Some(
                tx.query_one(NOTICES_UNREAD, &[]).await?.get::<_, i64>(0),
            ))
        })
        .await?
        .ok_or_else(unknown_notice)?;
    Ok(Json(json!({"unread": unread})))
}

async fn notice_read(State(app): AppState, Path(id): Path<String>) -> JsonRes {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_notice())?;
    let notice = app
        .shared(async |tx| {
            if work::notice_read(tx, NoticeId(id)).await? == NoticeRead::Unknown {
                return Ok(None);
            }
            Ok(Some(tx.query_one(NOTICE_ONE, &[&id]).await?.get(0)))
        })
        .await?
        .ok_or_else(unknown_notice)?;
    Ok(Json(with_sentence(&app, notice).await?))
}
