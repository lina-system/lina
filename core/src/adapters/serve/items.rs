//! Goals board view, reports and notices: `/agents`, `/goals/items*`, `/runs/{run}/cancel`, `/reports*`, and `/notices*`.

use std::{
    collections::{BTreeMap, HashMap},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::IntoResponse,
    routing::{get, post},
};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    App, AppState, JsonRes, Refusal, Res,
    gate::{Asker, Device, Lookup, refusal},
    json_trimmed, parse_uuid, passkeys, query, tagged, talk,
};
use crate::{
    goals::{
        self, Answer, Answered, AreaSet, External, ExternalState, Filter, GoalId, GoalTitle,
        HoldSet, Item, Marked, Moved, Needs, NewTask, NewTodo, OpenedBy, Renamed, Reopened, RunId,
        StandaloneShellRun, TaskId, TaskKind, TaskNeeds, TodoId, TodosChecked, Undone, drive,
        handoff::{self, Handed},
        node_tools,
    },
    permissions::{
        ask::{
            grant,
            todo::{APPROVE, AnswerGate, KEEP, Key, Kind, REJECT, Setting, is_approval},
        },
        mcp_oauth::registration,
        passkey::{self, Assertion, Method, Purpose},
        redact,
    },
    store::{AgentId, StoreError, Transaction},
    talk::{
        self as chat, Said,
        input::{Client, Input},
    },
};

const FINISHED: i64 = 50;
const NOT_OPEN: &str = "not_open";
const NO_ANSWER: &str = "no_answer";
const NOT_REOPENABLE: &str = "not_reopenable";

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
    ") FROM goals.report_items WHERE version = newest AND ($1::text IS NULL OR item_id = $1) ORDER BY updated_at DESC, report_id"
);
const REPORT_ONE: &str = concat!(
    "SELECT jsonb_build_object(", report_summary!(),
    ", 'body', body, 'shownVersion', version, 'versions', (
        SELECT jsonb_agg(jsonb_build_object('version', w.version, 'at', extract(epoch FROM w.at)::bigint, 'title', w.title, 'summary', w.summary) ORDER BY w.version)
        FROM goals.report_items w WHERE w.report_id = r.report_id))
    FROM goals.report_items r WHERE report_id = $1 AND version = coalesce($2::bigint, newest)"
);

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents", get(agents))
        .route("/goals/board", get(board))
        .route("/goals/items", get(list).post(add))
        .route("/goals/shell-runs", post(add_shell_run))
        .route("/goals/shell-runs/{id}", get(shell_run))
        .route("/goals/items/check", post(check))
        .route("/goals/items/{id}", get(one))
        .route("/goals/items/{id}/budget", post(budget))
        .route("/goals/items/{id}/answer", post(answer))
        .route("/goals/items/{id}/hold", post(hold))
        .route("/goals/items/{id}/done", post(done))
        .route("/goals/items/{id}/seen", post(seen))
        .route("/goals/items/{id}/title", post(title))
        .route("/goals/items/{id}/area", post(area))
        .route("/goals/items/{id}/reopen", post(reopen))
        .route("/goals/items/{id}/undo", post(undo))
        .route("/goals/items/{id}/take-over", post(take_over))
        .route("/goals/items/{id}/hand-back", post(hand_back))
        .route("/runs/{run}/activity", get(activity))
        .route("/runs/{run}/cancel", post(cancel))
        .route("/reports", get(reports))
        .route("/reports/{id}", get(report))
        .route("/reports/{id}/images/{position}", get(report_image))
}

fn invalid_filter() -> Refusal {
    Refusal::bad_request(
        "invalid_filter",
        "conversation must be a uuid and limit a whole number above 0",
    )
}
pub(crate) fn unknown_item() -> Refusal {
    unknown("goal, task or to-do")
}
fn unknown(what: &str) -> Refusal {
    Refusal::not_found("unknown_item", format!("no {what} has this id"))
}

fn refused(answered: Answered) -> Refusal {
    match answered {
        Answered::Unknown => unknown_item(),
        Answered::NotOpen => Refusal::conflict(NOT_OPEN, "the item is not an open to-do"),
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
        Answered::WaitsForRead => Refusal::conflict(
            "waits_for_read",
            "this ends once the agent has read through the connection, not by an answer",
        ),
        Answered::Refused(reason) => Refusal::conflict("answer_refused", reason),
        Answered::Ended(_) => unreachable!("an answer that ended to-dos is not refused"),
    }
}

pub(super) async fn load_item(
    tx: &Transaction<'_>,
    id: Uuid,
    hold: Duration,
) -> Result<Item, StoreError> {
    Ok(goals::item(tx, id, hold)
        .await?
        .expect("an updated goal or to-do is an item"))
}

async fn load_items(
    tx: &Transaction<'_>,
    todos: &[TodoId],
    hold: Duration,
) -> Result<Vec<Item>, StoreError> {
    let mut items = Vec::with_capacity(todos.len());
    for &ended in todos {
        items.push(load_item(tx, ended.0, hold).await?);
    }
    Ok(items)
}

/// Completes goal items with what only the person's side knows (lina#59): each worker's model from the usage ledger,
/// and whether a due day passed on the person's calendar.
///
/// A run's calls are rows of its goal's agent, so each agent's runs are read in that agent's own scope, as the usage
/// read does (`/usage/agents`): no transaction reads one agent's rows in another's scope, and a goal item's model never
/// comes from another agent's calls. The person's date is read in their time zone ([`drive::person_zone`], UTC when
/// none is set), as the to-do hold rule and the usage read do, never as the database session's date.
async fn for_the_person(app: &App, items: &mut [Item]) -> Result<(), Refusal> {
    let mut by_agent: BTreeMap<String, Vec<Uuid>> = BTreeMap::new();
    for item in items.iter() {
        if let Some(agent) = item.agent().filter(|_| !item.worker_runs().is_empty()) {
            by_agent
                .entry(agent.as_str().to_owned())
                .or_default()
                .extend(item.worker_runs());
        }
    }
    let mut models = HashMap::new();
    for (agent, runs) in &by_agent {
        let agent = AgentId::new(agent.clone());
        models.extend(
            app.scoped(&agent, async |tx| crate::model::run_models(tx, runs).await)
                .await?,
        );
    }
    let today = if items.iter().any(Item::has_due) {
        let zone = drive::person_zone(&app.services.store)
            .await
            .map_err(Refusal::store)?;
        let start_hour = app
            .shared(async |tx| crate::settings::day_start_hour(tx).await)
            .await?;
        let today = crate::day::person_day_in(crate::outgoing::now_utc(), &zone, start_hour);
        Some(today)
    } else {
        None
    };
    for item in items {
        item.set_models(&models);
        if let Some(today) = today {
            item.set_today(today);
        }
    }
    Ok(())
}

/// Marks the questions that name an act, which each agent's own scope alone can read. [`accepts`] needs it.
async fn mark_acts(app: &App, items: &mut [Item]) -> Result<(), Refusal> {
    let mut by_agent: BTreeMap<String, Vec<(&mut Item, Key)>> = BTreeMap::new();
    for item in items {
        let key = item.question().and_then(Key::parse);
        if let (Some(key), Some(keeper)) = (key, item.agent()) {
            let keeper = keeper.as_str().to_owned();
            by_agent.entry(keeper).or_default().push((item, key));
        }
    }
    for (keeper, questions) in by_agent {
        app.scoped(&AgentId::new(keeper), async |tx| {
            for (item, key) in questions {
                if chat::tool_calls::named_act(tx, Some(&key)).await?.is_some() {
                    item.set_names_act();
                }
            }
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// Says on each to-do which answers the device that asks may give, and whether it may open the to-do again (lina#1770).
fn accepts(asking: &Lookup, items: &mut [Item]) {
    for item in items {
        let Some(card) = item.card() else { continue };
        let refused = |gate| refusal(gate, asking).and(asking.reason());
        item.set_accepts(if !card.open {
            Some(NOT_OPEN)
        } else if !card.answerable {
            Some(NO_ANSWER)
        } else {
            refused(card.gate)
        });
        item.set_reopen(if card.reopenable {
            refused(card.reopen_gate())
        } else {
            Some(NOT_REOPENABLE)
        });
    }
}

/// [`accepts`] for a request that has not named its device yet: whois runs once, and only when a card needs it.
async fn accepts_from(app: &App, asker: &Asker, items: &mut [Item]) -> Result<(), Refusal> {
    mark_acts(app, items).await?;
    let gated = items.iter().filter_map(Item::card).any(|card| {
        (card.open && card.answerable && card.gate != AnswerGate::Anyone)
            || (card.reopenable && card.reopen_gate() != AnswerGate::Anyone)
    });
    let asking = if gated {
        asker.device(&app.owner).await
    } else {
        Lookup::Unknown
    };
    accepts(&asking, items);
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Deciding {
    Answer,
    Reopen,
}

/// The item as it stands and the device that asks, when that device may decide on its card: answer it, or take an answer
/// back. Every answer asks whois, since its goal and an act it names go on only from an owner device; a reopening asks only
/// for a card behind a gate.
async fn decided_by(
    app: &App,
    asker: &Asker,
    id: Uuid,
    deciding: Deciding,
) -> Result<(Option<Item>, Lookup), Refusal> {
    let mut found = app
        .shared(async |tx| goals::item(tx, id, app.hold).await)
        .await?;
    mark_acts(app, found.as_mut_slice()).await?;
    let (answer, reopen) = found
        .as_ref()
        .and_then(Item::card)
        .map_or((AnswerGate::Anyone, AnswerGate::Anyone), |card| {
            (card.gate, card.reopen_gate())
        });
    let asking = if deciding == Deciding::Reopen && reopen == AnswerGate::Anyone {
        Lookup::Unknown
    } else {
        asker.device(&app.owner).await
    };
    let gate = match deciding {
        Deciding::Answer => answer,
        Deciding::Reopen => reopen,
    };
    match refusal(gate, &asking) {
        Some(refusal) => Err(refusal),
        None => Ok((found, asking)),
    }
}

async fn agents(State(app): AppState, headers: HeaderMap) -> Res {
    let agents = app.shared(async |tx| goals::agents(tx).await).await?;
    Ok(tagged(&headers, &json!({"agents": agents})))
}

async fn list(State(app): AppState, asker: Asker, uri: Uri, headers: HeaderMap) -> Res {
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
    let kind = query(&uri, "kind");
    if !matches!(kind.as_deref(), None | Some("goal" | "task" | "todo")) {
        return Err(Refusal::bad_request(
            "invalid_filter",
            "Use goal, task or todo for the kind of item to list.",
        ));
    }
    let filter = Filter {
        kind: kind.as_deref(),
        on_person: query(&uri, "on_person").as_deref() == Some("true"),
        agent: agent.as_ref(),
        conversation,
        finished: (query(&uri, "final").as_deref() == Some("true")).then_some(limit),
        hold: app.hold,
        desk: app.services.forge.is_some(),
    };
    let contacts = app.reports.lock().await.timestamps();
    let mut items = app
        .shared(async |tx| goals::items_with_contacts(tx, &filter, Some(&contacts)).await)
        .await?;
    for_the_person(&app, &mut items).await?;
    accepts_from(&app, &asker, &mut items).await?;
    super::receipt::attach(&app.services.store, &mut items)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"items": items})))
}

async fn board(State(app): AppState, asker: Asker, headers: HeaderMap) -> Res {
    let contacts = app.reports.lock().await.timestamps();
    let desk = app.services.forge.is_some();
    let now = crate::outgoing::now_utc();
    let mut board = app
        .shared(async |tx| goals::board(tx, now, app.hold, desk, Some(&contacts)).await)
        .await?;
    for_the_person(&app, &mut board.items).await?;
    accepts_from(&app, &asker, &mut board.items).await?;
    super::receipt::attach(&app.services.store, &mut board.items)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &board.grouped()))
}

async fn one(
    State(app): AppState,
    asker: Asker,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Res {
    let id = parse_uuid(&id, unknown_item)?;
    let id_str = id.to_string();
    let contacts = app.reports.lock().await.timestamps();
    let mut item = app
        .shared(async |tx| {
            let found = goals::item_for_board(
                tx,
                id,
                app.hold,
                app.services.forge.is_some(),
                Some(&contacts),
            )
            .await?;
            if found.is_some() {
                crate::outgoing::seen_for_items(tx, "todo", &[&id_str]).await?;
                crate::outgoing::seen_for_items(tx, "goal", &[&id_str]).await?;
            }
            Ok(found)
        })
        .await?
        .ok_or_else(unknown_item)?;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    accepts_from(&app, &asker, std::slice::from_mut(&mut item)).await?;
    super::receipt::attach(&app.services.store, std::slice::from_mut(&mut item))
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!(item)))
}

#[derive(Default, Deserialize)]
struct NewItem {
    agent: Option<String>,
    text: Option<String>,
    due: Option<String>,
    once_key: Option<String>,
    external_ref: Option<String>,
    external_state: Option<ExternalState>,
    external_revision: Option<i64>,
    milestone: Option<String>,
    labels: Option<Vec<String>>,
}

fn invalid_external(message: &str) -> Refusal {
    Refusal::bad_request("invalid_external", message)
}

/// A tracker's text as the core keeps it: trimmed, with secrets masked as in the person's own text.
pub(super) fn external_text(text: &str, most: usize) -> Result<String, Refusal> {
    if text.chars().count() > most {
        return Err(invalid_external(
            "external_ref takes 2,048 characters, a milestone and a label 256",
        ));
    }
    Ok(redact::stored(text.trim()))
}

pub(super) fn external_ref(text: &str) -> Result<String, Refusal> {
    external_text(text, 2048)
}

pub(super) fn milestone(text: &str) -> Result<String, Refusal> {
    external_text(text, 256)
}

pub(super) fn labels(labels: &[String]) -> Result<Vec<String>, Refusal> {
    let labels: Vec<String> = labels
        .iter()
        .map(|label| external_text(label, 256))
        .collect::<Result<_, _>>()?;
    if labels.len() > 100 || labels.iter().any(String::is_empty) {
        return Err(invalid_external(
            "labels takes at most 100, none of them empty",
        ));
    }
    Ok(labels)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewShellRun {
    agent: Option<String>,
    title: String,
    purpose: Option<String>,
    direction: Option<String>,
    done_when: String,
    script: String,
    area: Option<String>,
    #[serde(default)]
    needs: Needs,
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
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default)]
    decision_id: Option<i64>,
    /// The passkey's answer to the card's challenge. Read only while an approval needs one (lina#84).
    #[serde(default)]
    passkey: Option<Assertion>,
}
#[derive(Clone, Debug, Default)]
struct ExpectedBinding {
    action: Option<String>,
    target: Option<String>,
    revision: Option<String>,
    decision_id: Option<i64>,
}
impl ExpectedBinding {
    fn any(&self) -> bool {
        self.action.is_some()
            || self.target.is_some()
            || self.revision.is_some()
            || self.decision_id.is_some()
    }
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

/// An answer as the core holds it, built once in [`answer`]. `kept` is what the store and the follow-up turn hold,
/// with secrets masked. `typed` is the text as the owner sent it, empty unless the answer is text. Only a skill's
/// variable and the `secret_too_short` check read it, because a value masked as a key is no longer the value.
#[derive(Clone, Copy)]
struct Given<'a> {
    kept: Answer<'a>,
    typed: &'a str,
    passkey: Option<&'a Assertion>,
}

async fn add(State(app): AppState, asker: Asker, client: Client, body: Bytes) -> Res {
    let new: NewItem = serde_json::from_slice(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_item",
            "a field of the item has a value it cannot take",
        )
    })?;
    if new
        .once_key
        .as_deref()
        .is_some_and(|key| key.trim().is_empty() || key.chars().count() > 512 || key.contains('\0'))
    {
        return Err(invalid_external(
            "once_key takes 1 to 512 characters, not all spaces",
        ));
    }
    if new.external_revision.is_some() && new.once_key.is_none() {
        return Err(invalid_external(
            "external_revision needs the once_key of the item it is a revision of",
        ));
    }
    let external_ref = new.external_ref.as_deref().map(external_ref).transpose()?;
    let milestone = new.milestone.as_deref().map(milestone).transpose()?;
    let labels = labels(&new.labels.unwrap_or_default())?;
    let external = External {
        once_key: new.once_key.as_deref(),
        revision: new.external_revision,
        reference: external_ref.as_deref().filter(|r| !r.is_empty()),
        state: new.external_state,
        milestone: milestone.as_deref().filter(|m| !m.is_empty()),
        labels: &labels,
    };
    let text = new.text.unwrap_or_default();
    let text = text.trim();
    if text.is_empty() {
        return Err(Refusal::bad_request("empty_text", "text is empty"));
    }
    let text = Input::from_words(client, text);
    let due = new
        .due
        .map(|d| NaiveDate::parse_from_str(&d, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| Refusal::bad_request("invalid_due", "due must be a date as YYYY-MM-DD"))?;
    let named = new.agent.map(AgentId::new);
    let (mut item, opened) = app
        .shared(async |tx| {
            let kept = match &named {
                Some(_) => named.clone(),
                None => goals::cards::keeper(tx).await?,
            };
            let Some(agent) = kept else {
                return Ok(Err(Refusal::bad_request(
                    "no_agent",
                    "name an agent, or set lina_agent",
                )));
            };
            if !goals::agent_served(tx, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            let new = NewTodo {
                goal: None,
                task: None,
                what: text.words(),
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
            let (todo, opened) = goals::todo_import(tx, &agent, new, external).await?;
            if opened && named.is_none() {
                goals::todo_assign(tx, todo, &agent).await?;
            }
            Ok(goals::item(tx, todo.0, app.hold)
                .await?
                .map(|item| (item, opened))
                .ok_or_else(|| Refusal::unknown_agent(&agent)))
        })
        .await??;
    accepts_from(&app, &asker, std::slice::from_mut(&mut item)).await?;
    let status = if opened {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(item)).into_response())
}

async fn add_shell_run(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let new: NewShellRun = serde_json::from_slice(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_shell_run",
            "Supply title, done_when, and script for the standalone shell run.",
        )
    })?;
    let title = new.title.trim();
    if title.is_empty() {
        return Err(Refusal::bad_request("empty_title", "the title is empty"));
    }
    let goal_title = GoalTitle::parse(title)
        .map_err(|bucket| Refusal::bad_request("invalid_title", bucket.to_string()))?;
    let done_when = new.done_when.trim();
    if done_when.is_empty() {
        return Err(Refusal::bad_request(
            "empty_done_when",
            "done_when is empty",
        ));
    }
    if new.script.trim().is_empty() {
        return Err(Refusal::bad_request("empty_script", "script is empty"));
    }
    let area = match new.area.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(name)
            if name == crate::forge::INBOX
                || name == crate::forge::BRAIN
                || !goals::valid_area(name) =>
        {
            return Err(Refusal::bad_request(
                "invalid_area",
                "area must be a valid non-reserved area name",
            ));
        }
        Some(name) => Some(name),
    };
    let purpose = new
        .purpose
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let direction = new
        .direction
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let task_needs = TaskNeeds::standalone_shell(new.needs)
        .map_err(|msg| Refusal::bad_request("invalid_needs", msg))?;
    let agent = match new
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => AgentId::new(id),
        None => {
            app.shared(async |tx| {
                Ok(goals::person(tx)
                    .await?
                    .lina_agent
                    .map(AgentId::new)
                    .ok_or_else(|| {
                        Refusal::bad_request("no_agent", "name an agent, or set lina_agent")
                    }))
            })
            .await??
        }
    };
    let task = NewTask {
        title: title.to_owned(),
        purpose: purpose.to_owned(),
        done_when: done_when.to_owned(),
        kind: TaskKind::Other { doer: None },
        brief: new.script,
        skills: Vec::new(),
        tool: Some(node_tools::SHELL.to_owned()),
        after: Vec::new(),
        needs: task_needs,
        secrets: Vec::new(),
        proof: Vec::new(),
        outward: Vec::new(),
    };
    let created = app
        .scoped(&agent, async |tx| {
            let Some(taker) = handoff::taker(tx, &agent).await? else {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            };
            let handed = Handed {
                title: goal_title,
                direction,
                purpose: Some(purpose),
                area,
            };
            let goal = handoff::hand(tx, &taker, handed).await?;
            let task_title = task.title.clone();
            let added = goals::plan_change(tx, goal, &[task], &[]).await?;
            if let Some(task_id) = added.first() {
                goals::ledger::sync_added_task(tx, goal, *task_id, &task_title, None).await?;
            }
            let run = goals::standalone_shell_run(tx, goal)
                .await?
                .expect("a newly created standalone shell run exists");
            Ok(Ok(run))
        })
        .await??;
    Ok((StatusCode::CREATED, Json(created)).into_response())
}

async fn shell_run(State(app): AppState, Path(id): Path<String>) -> JsonRes<StandaloneShellRun> {
    let id = parse_uuid(&id, unknown_item)?;
    let run = app
        .shared(async |tx| goals::standalone_shell_run(tx, GoalId(id)).await)
        .await?
        .ok_or_else(unknown_item)?;
    Ok(Json(run))
}

async fn budget(
    State(app): AppState,
    device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let goal = GoalId(parse_uuid(&id, unknown_item)?);
    let proposal = serde_json::from_slice(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_budget",
            "Supply a goal budget, a standing budget or spending limits.",
        )
    })?;
    let mut card = app
        .shared(async |tx| {
            let Some(todo) = goals::spend::propose(tx, goal, proposal).await? else {
                return Ok(Err(Refusal::conflict(
                    "budget_unavailable",
                    "The goal cannot accept this budget.",
                )));
            };
            Ok(Ok(load_item(tx, todo.0, app.hold).await?))
        })
        .await??;
    accepts(&Lookup::Owner(device), std::slice::from_mut(&mut card));
    Ok(Json(card))
}

/// An answer runs detached from its request: a client that disconnects cannot stop what it approved half way.
async fn answer(
    State(app): AppState,
    client: Client,
    asker: Asker,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes {
    let id = parse_uuid(&id, unknown_item)?;
    tokio::spawn(take_answer(app, client, asker, id, body))
        .await
        .map_err(|error| {
            eprintln!("lina-core: an answer failed: {error}");
            Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "answer_failed",
                "the answer failed",
            )
        })?
}

async fn take_answer(
    app: Arc<App>,
    client: Client,
    asker: Asker,
    id: Uuid,
    body: Bytes,
) -> JsonRes {
    let Json(body) = Json::<AnswerBody>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_answer",
            "the body holds exactly one of option, text and rest: as_recommended",
        )
    })?;
    let words;
    let (given, expected) = match &body {
        AnswerBody::Option(b) => (
            Given {
                kept: Answer::Option(&b.option),
                typed: "",
                passkey: b.passkey.as_ref(),
            },
            ExpectedBinding {
                action: b.action.clone(),
                target: b.target.clone(),
                revision: b.revision.clone(),
                decision_id: b.decision_id,
            },
        ),
        AnswerBody::Text(b) if b.text.trim().is_empty() => (
            Given {
                kept: Answer::Text(""),
                typed: "",
                passkey: None,
            },
            ExpectedBinding::default(),
        ),
        AnswerBody::Text(b) => {
            words = Input::from_words(client, &b.text);
            (
                Given {
                    kept: Answer::Text(words.words()),
                    typed: &b.text,
                    passkey: None,
                },
                ExpectedBinding::default(),
            )
        }
        AnswerBody::Rest(RestBody {
            rest: AsRecommended::AsRecommended,
        }) => (
            Given {
                kept: Answer::Rest,
                typed: "",
                passkey: None,
            },
            ExpectedBinding::default(),
        ),
    };
    let todo = TodoId(id);
    let (found, asking) = decided_by(&app, &asker, id, Deciding::Answer).await?;
    let card = found.as_ref().and_then(Item::card);
    let spend = card.is_some_and(|c| c.gate == AnswerGate::Spending);
    let resume = card.is_some_and(|c| c.gate == AnswerGate::Resume);
    let keeper = found
        .filter(|_| card.is_some())
        .and_then(|item| item.agent());
    if let Some(keeper) = keeper.as_ref().filter(|_| !spend && !resume) {
        return answer_todo(&app, todo, given, expected, keeper, client, asking).await;
    }
    let mut items = app
        .shared(async |tx| {
            // Before the card is read, so no writer changes what it asks for between this check and the answer.
            tx.execute(crate::events::LOCK, &[]).await?;
            let told = goals::todo_went(tx, todo).await?;
            if let Some(refusal) = misbound(tx, told.as_ref(), &expected, given.kept).await? {
                return Ok(Err(refusal));
            }
            let method =
                match confirmed(tx, &app, todo, told.as_ref(), given, asking.device()).await? {
                    Ok(method) => method,
                    Err(refusal) => return Ok(Err(refusal)),
                };
            tx.batch_execute("SAVEPOINT answered").await?;
            let todos = match goals::todo_answer(tx, todo, given.kept).await? {
                Answered::Ended(todos) => todos,
                r => return Ok(Err(refused(r))),
            };
            if (spend || resume) && todos.contains(&todo) {
                if spend {
                    let by = asking
                        .device()
                        .map(Device::by)
                        .expect("only an owner device answers a spending card");
                    if let Err(faults) = goals::spend::answered(tx, todo, &by).await? {
                        // The answer alone is undone: a passkey's challenge that was used for it stays used.
                        tx.batch_execute("ROLLBACK TO SAVEPOINT answered").await?;
                        return Ok(Err(super::settings::invalid_settings(&faults)));
                    }
                } else {
                    goals::resume_answered(tx, todo).await?;
                }
                if let (Some(keeper), Answer::Option(choice @ (APPROVE | REJECT))) =
                    (&keeper, given.kept)
                {
                    let by = asking.device().map(Device::by);
                    crate::store::within(tx, keeper, async || {
                        grant::record_card(tx, keeper, todo.0, None, choice, by.as_ref(), &method)
                            .await
                    })
                    .await?;
                }
            }
            Ok(Ok(load_items(tx, &todos, app.hold).await?))
        })
        .await??;
    accepts(&asking, &mut items);
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckBody {
    items: Vec<Uuid>,
}

async fn check(State(app): AppState, asker: Asker, body: Bytes) -> JsonRes {
    let todos: Vec<TodoId> = serde_json::from_slice::<CheckBody>(&body)
        .ok()
        .filter(|b| !b.items.is_empty())
        .ok_or_else(|| {
            Refusal::bad_request(
                "invalid_check",
                "the body holds items: the ids of the to-dos to check off",
            )
        })?
        .items
        .into_iter()
        .map(TodoId)
        .collect();
    let mut items = app
        .shared(async |tx| {
            Ok(match goals::todos_check(tx, &todos).await? {
                TodosChecked::Ended(ended) => Ok(load_items(tx, &ended, app.hold).await?),
                TodosChecked::Refused(todo) => Err(Refusal::conflict(
                    "no_evidence",
                    format!(
                        "{} is not an open to-do with evidence that the person checks off; none was ended",
                        todo.0
                    ),
                )),
            })
        })
        .await??;
    accepts_from(&app, &asker, &mut items).await?;
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldBody {
    hold: bool,
}

/// The person puts an open question on hold, or lifts the hold (lina#607).
async fn hold(
    State(app): AppState,
    device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let todo = TodoId(parse_uuid(&id, || unknown("to-do"))?);
    let HoldBody { hold } = serde_json::from_slice(&body)
        .map_err(|_| Refusal::bad_request("invalid_hold", "the body holds hold: true or false"))?;
    let keeper = app
        .shared(async |tx| goals::todo_keeper(tx, todo).await)
        .await?
        .ok_or_else(|| unknown("to-do"))?;
    let mut waiting = app.waiting.lock().await;
    let (mut item, turn) = app
        .scoped(&keeper, async |tx| {
            tx.execute(crate::memory::forget::LOCK, &[]).await?;
            let ahead = match goals::todo_hold(tx, todo, hold).await? {
                HoldSet::Changed(goal) => goal,
                HoldSet::Unchanged => None,
                HoldSet::Unknown => return Ok(Err(unknown("to-do"))),
                HoldSet::Refused => {
                    return Ok(Err(Refusal::conflict(
                        "not_holdable",
                        "only an open question that goes ahead by itself is put on hold",
                    )));
                }
            };
            let turn = match ahead {
                Some(goal) => drive::hold_told(tx, todo, goal, hold).await?,
                None => None,
            };
            Ok(Ok((load_item(tx, todo.0, app.hold).await?, turn)))
        })
        .await??;
    if let Some(turn) = turn {
        talk::push_quiet(&app, &mut waiting, turn);
    }
    drop(waiting);
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    accepts(&Lookup::Owner(device), std::slice::from_mut(&mut item));
    Ok(Json(item))
}

async fn reopen(State(app): AppState, asker: Asker, Path(id): Path<String>) -> JsonRes<Item> {
    let id = parse_uuid(&id, || unknown("to-do"))?;
    let (_, asking) = decided_by(&app, &asker, id, Deciding::Reopen).await?;
    let mut item = app
        .shared(async |tx| {
            // Reopening takes the answer back, and with it an approval that was not used yet. The lock comes before the
            // card is read, so no writer changes what it asks for between the check and the reopening.
            tx.execute(crate::events::LOCK, &[]).await?;
            let told = goals::todo_went(tx, TodoId(id)).await?;
            let act = match &told {
                Some(told) => {
                    let key = told.once_key.as_deref().and_then(Key::parse);
                    crate::store::within(tx, &told.keeper, async || {
                        chat::tool_calls::named_act(tx, key.as_ref()).await
                    })
                    .await?
                }
                None => None,
            };
            // The card can have changed since the device was checked.
            let gate = if told.as_ref().is_some_and(asks_approval) {
                AnswerGate::Approval
            } else if act.is_some() {
                AnswerGate::Act
            } else {
                AnswerGate::Anyone
            };
            if let Some(refusal) = refusal(gate, &asking) {
                return Ok(Err(refusal));
            }
            Ok(match goals::todo_reopen(tx, TodoId(id)).await? {
                Reopened::Open => {
                    if let (Some(told), Some((conversation, act))) = (&told, &act) {
                        crate::store::within(tx, &told.keeper, async || {
                            grant::revoke_act(tx, *conversation, &act.key).await
                        })
                        .await?;
                    }
                    Ok(load_item(tx, id, app.hold).await?)
                }
                Reopened::Unknown if goals::goal_known(tx, GoalId(id)).await? => {
                    Err(Refusal::conflict(
                        "goal_not_reopenable",
                        "a goal is never opened again: once it is done, say what is still wanted and a new goal that follows it is opened; an open or stopped goal takes what is still wanted as it is",
                    ))
                }
                Reopened::Unknown => Err(unknown("to-do")),
                Reopened::Refused => Err(Refusal::conflict(
                    NOT_REOPENABLE,
                    "the to-do is open, or an answer or the core ended it",
                )),
            })
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    mark_acts(&app, std::slice::from_mut(&mut item)).await?;
    accepts(&asking, std::slice::from_mut(&mut item));
    Ok(Json(item))
}

/// Undoes the person's own done mark on a goal within ten minutes of it (lina#54).
async fn undo(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes<Item> {
    let id = parse_uuid(&id, || unknown("goal"))?;
    let mut item = app
        .shared(async |tx| {
            Ok(match goals::goal_undo_done(tx, GoalId(id)).await? {
                Undone::Open => Ok(load_item(tx, id, app.hold).await?),
                Undone::Unknown => Err(unknown("goal")),
                Undone::NotTheirs => Err(Refusal::conflict(
                    "not_undoable",
                    "the goal's last end is not the owner's done mark",
                )),
                Undone::WentOn => Err(Refusal::conflict(
                    "not_undoable",
                    "its result already went on: a goal follows it, or it was handed back to the goal it is a part of",
                )),
                Undone::Expired => Err(Refusal::conflict(
                    "undo_expired",
                    "more than 10 minutes have passed since it was marked done",
                )),
            })
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

/// The person takes a code task's branch to work on it on their own Mac, or hands it back (lina#600).
/// `handed` is the commit a hand-back says the person pushed their branch at; `None` takes the branch over.
async fn branch_move(app: &App, id: &str, handed: Option<&str>) -> JsonRes<Item> {
    let unknown_task = || unknown("task");
    let id = parse_uuid(id, unknown_task)?;
    let mut item = app
        .shared(async |tx| {
            let moved = match handed {
                Some(head) => goals::branch_hand_back(tx, TaskId(id), head).await?,
                None => goals::branch_take_over(tx, TaskId(id)).await?,
            };
            Ok(match moved {
                Moved::Moved => Ok(load_item(tx, id, app.hold).await?),
                Moved::Unknown => Err(unknown_task()),
                Moved::Refused if handed.is_some() => Err(Refusal::conflict(
                    "branch_not_held",
                    "the person does not hold the branch, the task is no longer planned, its goal is not open, \
                     a run of the task is still live, or the goal's agent has no model to run with",
                )),
                Moved::Refused => Err(Refusal::conflict(
                    "branch_not_held",
                    "the task has no repository, is no longer planned, or the person holds its branch already",
                )),
            })
        })
        .await??;
    for_the_person(app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

async fn take_over(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes<Item> {
    branch_move(&app, &id, None).await
}

async fn hand_back(
    State(app): AppState,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let head = json_trimmed(Ok(body), "head")
        .filter(|h| goals::branch::commit(h))
        .ok_or_else(|| {
            Refusal::bad_request(
                "invalid_head",
                "head is the commit id the person pushed their branch at, 40 or 64 lowercase hex digits",
            )
        })?;
    branch_move(&app, &id, Some(&head)).await
}

async fn done(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes<Item> {
    let id = parse_uuid(&id, unknown_item)?;
    let mut item = app
        .shared(async |tx| {
            Ok(match goals::goal_done_by_person(tx, GoalId(id)).await? {
                Marked::Done => Ok(load_item(tx, id, app.hold).await?),
                Marked::Unknown => Err(unknown_item()),
                Marked::Refused => Err(Refusal::conflict(
                    "not_done",
                    "the goal is not open, or a task is planned or a run has no verdict",
                )),
            })
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

/// The person opened a goal (lina#384). It takes no owner device: it grants nothing.
async fn seen(State(app): AppState, Path(id): Path<String>) -> JsonRes<Item> {
    let id = parse_uuid(&id, || unknown("goal"))?;
    let mut item = app
        .shared(async |tx| {
            Ok(if goals::goal_seen(tx, GoalId(id)).await? {
                Ok(load_item(tx, id, app.hold).await?)
            } else {
                Err(unknown("goal"))
            })
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

async fn title(
    State(app): AppState,
    _device: Device,
    client: Client,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let id = parse_uuid(&id, || unknown("goal"))?;
    let title = json_trimmed(Ok(body), "title")
        .ok_or_else(|| Refusal::bad_request("empty_title", "the title is empty"))?;
    let title = Input::from_words(client, &title);
    let mut item = app
        .shared(async |tx| {
            Ok(
                match goals::goal_rename_by_person(tx, GoalId(id), title.words()).await? {
                    Renamed::Changed | Renamed::Unchanged => Ok(load_item(tx, id, app.hold).await?),
                    Renamed::Unknown => Err(unknown("goal")),
                },
            )
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

async fn area(
    State(app): AppState,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> JsonRes<Item> {
    let id = parse_uuid(&id, || unknown("goal"))?;
    let area = json_trimmed(Ok(body), "area")
        .ok_or_else(|| Refusal::bad_request("empty_area", "the area is empty"))?;
    if area == crate::forge::INBOX || area == crate::forge::BRAIN {
        let msg = if area == crate::forge::INBOX {
            "inbox is the repository of a goal with no area"
        } else {
            "brain is the wiki repository, not an area"
        };
        return Err(Refusal::bad_request("reserved_area", msg));
    }
    let invalid =
        || Refusal::bad_request("invalid_area", "the area must be a single repository name");
    if !goals::valid_area(&area) {
        return Err(invalid());
    }
    let mut item = app
        .shared(async |tx| {
            Ok(
                match goals::goal_area_by_person(tx, GoalId(id), &area).await? {
                    AreaSet::Changed | AreaSet::Unchanged => Ok(load_item(tx, id, app.hold).await?),
                    AreaSet::Unknown => Err(unknown("goal")),
                    AreaSet::NotOpen => Err(Refusal::conflict("not_open", "the goal is not open")),
                    AreaSet::Invalid => Err(invalid()),
                },
            )
        })
        .await??;
    for_the_person(&app, std::slice::from_mut(&mut item)).await?;
    Ok(Json(item))
}

async fn activity(State(app): AppState, Path(run): Path<String>, uri: Uri) -> JsonRes {
    let run = RunId(parse_uuid(&run, || unknown("run"))?);
    let after = query(&uri, "after")
        .map_or(Some(0), |n| n.parse::<i64>().ok().filter(|n| *n >= 0))
        .ok_or_else(|| {
            Refusal::bad_request(
                "invalid_cursor",
                "The cursor must be a nonnegative integer.",
            )
        })?;
    app.shared(async |tx| goals::activity::after(tx, run, after).await)
        .await?
        .map(Json)
        .ok_or_else(|| unknown("run"))
}

async fn cancel(
    State(app): AppState,
    _device: Device,
    Path(run): Path<String>,
    uri: Uri,
) -> Res<StatusCode> {
    let recover = query(&uri, "retry_silent").as_deref() == Some("true");
    let refused: fn() -> Refusal = if recover {
        || Refusal::conflict("not_silent", "the run is not silent")
    } else {
        || Refusal::conflict("not_running", "the run is not running")
    };
    let run = RunId(parse_uuid(&run, refused)?);
    let cancelled = app
        .shared(async |tx| {
            if recover {
                goals::run_cancel_silent(tx, run, app.hold).await
            } else {
                goals::run_cancel(tx, run).await
            }
        })
        .await?;
    if !cancelled {
        return Err(refused());
    }
    Ok(StatusCode::NO_CONTENT)
}

const SAVED: &str = "The MCP registration was saved. The owner still needs to sign in.";
const NOT_SAVED: &str = "The MCP registration was not saved. Access did not change. Check existing connections and request a new approval before retrying.";
const UNCONFIRMED: &str = "The MCP registration is unconfirmed. Do not repeat the action or ask for another approval. Check the existing connection first.";
const CLOSE_RESULT: &str = "UPDATE permissions.mcp_results SET pending=false WHERE registration_id=$1 AND pending RETURNING answer_id,client";

// A completed or stale delivery must never be reconstructed from missing conversation history.
async fn deliver_registration(
    tx: &Transaction<'_>,
    app: &App,
    keeper: &AgentId,
    card: Uuid,
) -> Result<Option<chat::Turn>, StoreError> {
    let Some(pending) = tx.query_opt(CLOSE_RESULT, &[&card]).await? else {
        return Ok(None);
    };
    let answer: i64 = pending.get(0);
    let Some(client) = Client::parse(pending.get(1)) else {
        return Ok(None);
    };
    let sql = "SELECT d.conversation_id, d.evidence, w.approval->'data'
        FROM permissions.decisions d
        JOIN permissions.mcp_registrations r ON r.registration_id=$1 AND r.agent_id=d.agent_id AND r.revoked_at IS NULL
        JOIN world.agents a ON a.agent_id=r.agent_id AND a.deleted_at IS NULL AND r.route=ANY(a.mcp_servers)
        JOIN goals.todos w ON w.todo_id=r.registration_id AND w.keeper=d.agent_id
        WHERE d.decision_id=$2 AND d.kind='approval_answer' AND d.choice='approve' AND d.agent_id=$3
          AND d.evidence->>'card'=$1::uuid::text AND d.evidence->>'method' IN ('button','passkey')
          AND w.state='done' AND w.ended_by='person' AND w.answer='approve' AND w.approval->>'code'='mcp_connect'
          AND w.once_key='question:'||d.conversation_id::text||':approval:'||(d.evidence->>'version')
          AND w.approval#>>'{data,route}'=r.route AND w.approval#>>'{data,account}'=r.account
          AND w.approval#>>'{data,url}'=r.url AND w.approval#>'{data,oauth}'=r.oauth";
    let Some(origin) = tx
        .query_opt(sql, &[&card, &answer, &keeper.as_str()])
        .await?
    else {
        return Ok(None);
    };
    let conversation_id: Uuid = origin.get(0);
    let evidence: Value = origin.get(1);
    let data: Value = origin.get(2);
    if !asked_in(tx, keeper, conversation_id, card, &evidence).await?
        || !still_admitted(app, &evidence, &data)
    {
        return Ok(None);
    }
    let Some(row) = chat::agent(tx, keeper).await? else {
        return Ok(None);
    };
    // The app shows this message as the answered card, without its words, so the owner gets the link from the agent's
    // reply. It is finished Markdown because the app draws a bare address as plain text.
    let link = app
        .services
        .mcp_oauth
        .as_ref()
        .and_then(|oauth| oauth.relay.sign_in_link(card))
        .map(|link| {
            let route = data["route"].as_str().unwrap_or_default();
            format!(
                " This link starts the sign-in on any owner device. Give it to the owner in your reply, unchanged: [Sign in to {route}]({link})"
            )
        })
        .unwrap_or_default();
    let mut input = Input::from_words(
        client,
        &format!("My answer to the MCP connection request: {APPROVE}.\n\n{SAVED}{link}"),
    );
    input.owner_device = true;
    let native = json!({"answers":card,"approval_answer_id":answer});
    queue_answer(tx, keeper, &row, origin.get(0), &input, Some(native))
        .await
        .map(Some)
}

/// Whether the conversation that showed the card is still there to hear the result.
async fn asked_in(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    conversation: Uuid,
    card: Uuid,
    evidence: &Value,
) -> Result<bool, StoreError> {
    let live = match chat::queries::conversation_kind(tx, conversation, keeper.as_str())
        .await?
        .as_deref()
    {
        Some("app") => true,
        Some("goal") => tx
            .query_opt(
                "SELECT 1 FROM goals.goals WHERE conversation_id = $1 AND agent = $2",
                &[&conversation, &keeper.as_str()],
            )
            .await?
            .is_some(),
        _ => false,
    };
    Ok(live
        && chat::queries::core_item_message_exists(
            tx,
            conversation,
            card,
            &evidence["request_turn"],
        )
        .await?)
}

/// Whether the device that approved is still the owner's, and the proposal is the one it approved.
fn still_admitted(app: &App, evidence: &Value, data: &Value) -> bool {
    let by = &evidence["by"];
    matches!((by["principal"].as_str(), by["device"].as_str()),
        (Some(login), Some(device)) if app.owner.admits(login, device))
        && evidence["version"]
            == crate::permissions::ask::todo::content_version("mcp_connection", data)
}

/// An approved connection whose registration still has to be saved and reported.
struct Approved {
    card: Uuid,
    answer: i64,
    conversation: Uuid,
    client: Client,
    /// Whether the device that approved is an owner's device now.
    owner_device: bool,
    data: Value,
}

impl Approved {
    async fn install(
        &self,
        app: &App,
        keeper: &AgentId,
    ) -> Result<crate::services::mcp::Installation, Refusal> {
        super::oauth::install(
            app,
            keeper,
            self.card,
            self.answer,
            self.client,
            self.data.clone(),
        )
        .await
    }

    /// Queues the one message that tells the conversation how the installation ended, and closes what recovery would redo.
    /// A connection the person removed meanwhile gets no message: it was neither saved for them nor did anything fail.
    async fn report(
        &self,
        app: &App,
        keeper: &AgentId,
        installed: Result<crate::services::mcp::Installation, Refusal>,
    ) -> Result<(Option<chat::Turn>, Result<(), Refusal>), Refusal> {
        use crate::services::mcp::Installation;
        let (status, result) = match installed {
            // What an earlier try saved can still be unreported, and the delivery finds nothing after a removal.
            Ok(Installation::Saved | Installation::Closed) => {
                let turn = app
                    .scoped(keeper, async |tx| {
                        tx.execute(crate::events::LOCK, &[]).await?;
                        deliver_registration(tx, app, keeper, self.card).await
                    })
                    .await?;
                return Ok((turn, Ok(())));
            }
            Ok(Installation::Unconfirmed) => (
                UNCONFIRMED,
                Err(Refusal::conflict("connection_unconfirmed", UNCONFIRMED)),
            ),
            Err(error) => (NOT_SAVED, Err(error)),
        };
        let words = format!("My answer to the MCP connection request: {APPROVE}.\n\n{status}");
        let mut input = Input::from_words(self.client, &words);
        input.owner_device = self.owner_device;
        let native = json!({"answers": self.card, "approval_answer_id": self.answer});
        app.scoped(keeper, async |tx| {
            tx.execute(crate::events::LOCK, &[]).await?;
            let mut closed = registration::close_install(tx, self.card).await?;
            if status == UNCONFIRMED {
                closed |= tx.execute(CLOSE_RESULT, &[&self.card]).await? == 1;
                if registration::removed(tx, self.card).await? {
                    return Ok((None, Ok(())));
                }
            }
            // A removal or a later approval closed it, so there is no fault to report.
            if !closed {
                return Ok((None, Ok(())));
            }
            let Some(row) = chat::agent(tx, keeper).await? else {
                return Ok((None, result));
            };
            let turn = queue_answer(
                tx,
                keeper,
                &row,
                self.conversation,
                &input,
                Some(native.clone()),
            )
            .await?;
            Ok((Some(turn), result))
        })
        .await
    }
}

/// Finishes the connections that were approved before a stop and never saved.
async fn recover_installs(app: &Arc<App>, waiting: &mut talk::Queues) {
    // Refusal::store has reported each failure; the open row is tried again at the next start.
    let Ok(rows) = app
        .shared(async |tx| registration::open_installs(tx).await)
        .await
    else {
        return;
    };
    for row in rows {
        let Some(client) = Client::parse(&row.client) else {
            continue;
        };
        let (keeper, evidence) = (row.agent, row.evidence);
        let approved = Approved {
            card: row.approval,
            answer: row.answer,
            conversation: row.conversation,
            client,
            owner_device: still_admitted(app, &evidence, &row.proposal),
            data: row.proposal,
        };
        let asked = app
            .scoped(&keeper, async |tx| {
                let asked =
                    asked_in(tx, &keeper, approved.conversation, approved.card, &evidence).await?;
                if !asked {
                    registration::close_install(tx, approved.card).await?;
                }
                Ok(asked)
            })
            .await;
        if !matches!(asked, Ok(true)) {
            continue;
        }
        let installed = if approved.owner_device {
            approved.install(app, &keeper).await
        } else {
            Err(Refusal::conflict("connection_not_saved", NOT_SAVED))
        };
        if let Ok((Some(turn), _)) = approved.report(app, &keeper, installed).await {
            talk::push_quiet(app, waiting, turn);
        }
    }
}

pub(super) async fn recover_registrations(app: &Arc<App>) {
    let store = &app.services.store;
    let pending=store.shared(async |tx|Ok(tx.query("SELECT p.registration_id,d.agent_id FROM permissions.mcp_results p
        JOIN permissions.decisions d ON d.decision_id=p.answer_id AND d.evidence->>'card'=p.registration_id::text
        WHERE p.pending AND d.kind='approval_answer' AND d.choice='approve' ORDER BY p.answer_id",&[]).await?)).await;
    let rows = match pending {
        Ok(rows) => rows,
        Err(error) => {
            crate::store::report(&error);
            return;
        }
    };
    let mut waiting = app.waiting.lock().await;
    recover_installs(app, &mut waiting).await;
    for row in rows {
        let keeper = AgentId::new(row.get::<_, String>(1));
        match store
            .scoped(&keeper, async |tx| {
                tx.execute(crate::events::LOCK, &[]).await?;
                deliver_registration(tx, app, &keeper, row.get(0)).await
            })
            .await
        {
            Ok(Some(turn)) => talk::push_quiet(app, &mut waiting, turn),
            Ok(None) => {}
            Err(error) => crate::store::report(&error),
        }
    }
}

async fn queue_answer(
    tx: &Transaction<'_>,
    keeper: &AgentId,
    row: &tokio_postgres::Row,
    conversation: Uuid,
    input: &Input,
    native: Option<Value>,
) -> Result<chat::Turn, StoreError> {
    let id = Uuid::new_v4();
    match crate::goals::session::of_conversation(tx, conversation).await? {
        Some(goal) => crate::goals::session::admit_words(tx, &goal, row, id, input, native).await,
        None => {
            chat::queue(
                tx,
                keeper,
                row,
                conversation,
                id,
                Said::Owner(input),
                native,
            )
            .await
        }
    }
}

/// Why an answer does not fit the approval the card asks for now, if it does not: it names another action, target,
/// decision or revision, or approves under a decision withdrawn since.
async fn misbound(
    tx: &Transaction<'_>,
    told: Option<&goals::Told>,
    expected: &ExpectedBinding,
    answer: Answer<'_>,
) -> Result<Option<Refusal>, StoreError> {
    let approves = matches!(answer, Answer::Option(APPROVE));
    if !expected.any() && !approves {
        return Ok(None);
    }
    let binding = told.and_then(|told| {
        crate::permissions::ask::todo::approval_binding(
            told.approval.as_ref(),
            told.once_key.as_deref(),
        )
    });
    let differs = |want: &Option<String>, is: &str| want.as_deref().is_some_and(|want| want != is);
    if expected.any() {
        let Some(binding) = &binding else {
            return Ok(Some(Refusal::conflict(
                "approval_mismatch",
                "The item carries no matching approval request.",
            )));
        };
        if differs(&expected.action, &binding.action)
            || differs(&expected.target, &binding.target)
            || expected
                .decision_id
                .is_some_and(|want| Some(want) != binding.decision_id)
        {
            return Ok(Some(Refusal::conflict(
                "approval_mismatch",
                "The approval request does not match the expected action, target, or decision.",
            )));
        }
        if differs(&expected.revision, &binding.revision) {
            return Ok(Some(Refusal::conflict(
                "approval_stale",
                "The approval request revision does not match the current request.",
            )));
        }
    }
    if approves
        && let Some(decision_id) = expected
            .decision_id
            .or_else(|| binding.and_then(|b| b.decision_id))
        && !crate::permissions::decision::standing_exists(tx, decision_id).await?
    {
        return Ok(Some(Refusal::conflict(
            "decision_withdrawn",
            "The decision referenced by this approval request is no longer standing.",
        )));
    }
    Ok(None)
}

fn asks_approval(told: &goals::Told) -> bool {
    is_approval(told.approval.as_ref(), told.once_key.as_deref())
}

/// How the owner confirmed this answer. While the option is on (lina#84), any answer to an approval card but a reject
/// needs a passkey that signed what the card asks for now.
async fn confirmed(
    tx: &Transaction<'_>,
    app: &App,
    todo: TodoId,
    told: Option<&goals::Told>,
    given: Given<'_>,
    device: Option<&Device>,
) -> Result<Result<Method, Refusal>, StoreError> {
    let Some(told) = told.filter(|told| asks_approval(told)) else {
        return Ok(Ok(Method::Button));
    };
    if matches!(given.kept, Answer::Option(REJECT)) {
        return Ok(Ok(Method::Button));
    }
    let digest = passkey::digest(&told.what, told.once_key.as_deref(), told.approval.as_ref());
    let purpose = Purpose::Approve {
        todo: todo.0,
        digest: &digest,
    };
    let device = device.map(Device::owner_identity);
    let site = app.owner.passkey_site();
    Ok(
        passkey::check(tx, site, purpose, device.as_deref(), given.passkey)
            .await?
            .map_err(passkeys::refused),
    )
}

/// Answers a to-do in its keeper's scope; ended questions, decisions, or keeper-opened to-dos get a follow-up turn
/// (`keep` on a decision and empty text on an outside-goal to-do start no turn).
async fn answer_todo(
    app: &Arc<App>,
    todo: TodoId,
    given: Given<'_>,
    expected: ExpectedBinding,
    keeper: &AgentId,
    client: Client,
    asking: Lookup,
) -> JsonRes {
    let Given {
        kept: answer,
        typed,
        ..
    } = given;
    let mut waiting = app.waiting.lock().await;
    let (mut items, mut turns, settings, registration) = app
        .scoped(keeper, async |tx| {
            // Before the card is read, so no writer changes what it asks for between the check and the answer.
            tx.execute(crate::events::LOCK, &[]).await?;
            let row = crate::talk::agent(tx, keeper).await?;
            let proposal = tx.query_opt(
                "SELECT approval->'data' FROM goals.todos
                 WHERE todo_id=$1 AND keeper=$2 AND approval->>'code'='mcp_connect'",
                &[&todo.0, &keeper.as_str()],
            ).await?;
            // Any to-do, since a goal's card that asks for a write in a folder has no once key.
            let pre_told = goals::todo_went(tx, todo).await?;
            // The card can have changed since the device was checked.
            if pre_told.as_ref().is_some_and(asks_approval)
                && let Some(refusal) = refusal(AnswerGate::Approval, &asking)
            {
                return Ok(Err(refusal));
            }
            if let Some(refusal) = misbound(tx, pre_told.as_ref(), &expected, answer).await? {
                return Ok(Err(refusal));
            }
            let method = match confirmed(tx, app, todo, pre_told.as_ref(), given, asking.device()).await? {
                Ok(method) => method,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let mut registration = None;
            if let Answer::Text(_) = answer
                && let Some(told) = &pre_told
                && let Some(once_key) = told.once_key.as_deref()
                && Setting::of(once_key, typed).is_some_and(|s| !s.long_enough())
            {
                return Ok(Err(Refusal::bad_request(
                    "secret_too_short",
                    format!(
                        "a value for a skill's variable needs at least {} characters, so that it can be masked \
                         wherever a command shows it; the card stays open",
                        crate::permissions::secrets::SHORTEST
                    ),
                )));
            }
            // An answer that starts no turn has no message whose end would take an excluded detail out of it.
            let starts_no_turn = row.is_none()
                || pre_told
                    .as_ref()
                    .and_then(|told| told.once_key.as_deref())
                    .is_some_and(|key| Key::parse(key).is_none());
            let kept;
            let answer = match answer {
                Answer::Text(words) if starts_no_turn => {
                    kept = crate::memory::exclusion::without(tx, words, None).await?;
                    Answer::Text(&kept)
                }
                other => other,
            };
            let todos = match goals::todo_answer(tx, todo, answer).await? {
                Answered::Ended(todos) => todos,
                r => return Ok(Err(refused(r))),
            };
            // A chat's approval is recorded below with the turn that asked for it.
            if let (Some(told), Answer::Option(choice @ (APPROVE | REJECT))) = (&pre_told, answer)
                && told.approval.is_some()
                && !matches!(told.once_key.as_deref().and_then(Key::parse), Some(Key::Question { .. }))
            {
                let by = asking.device().map(Device::by);
                grant::record_card(tx, keeper, todo.0, told.once_key.as_deref(), choice, by.as_ref(), &method).await?;
            }
            let (mut turns, mut settings) = (Vec::new(), Vec::new());
            for &ended in &todos {
                let Some(told) = goals::todo_told(tx, ended).await? else { continue };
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
                let mut reply = json!({"answers": ended.0});
                if let (
                    true,
                    Some(Key::Question { kind: Kind::Approval, conversation, content_version, .. }),
                    Answer::Option(choice @ (APPROVE | REJECT)),
                ) = (ended == todo, &key, answer)
                {
                    let connection = proposal.as_ref().filter(|_| choice == APPROVE).map(|p| p.get::<_, Value>(0));
                    if let Some(data) = &connection
                        && *content_version != crate::permissions::ask::todo::content_version("mcp_connection", data)
                    {
                        return Ok(Err(Refusal::conflict("connection_changed", "The connection request changed.")));
                    }
                    let (request_turn, forget) = crate::talk::approval::origin(tx, *conversation, todo.0, content_version).await?;
                    let forget = forget || told.approval.as_ref().and_then(|a| a.pointer("/data/action")).and_then(Value::as_str) == Some("forget");
                    let id = grant::record(tx, *conversation, choice, method.record(json!({
                        "card": todo.0, "version": content_version, "by": asking.device().map(Device::by),
                        "request_turn": request_turn, "forget": forget
                    }))).await?;
                    reply["approval_answer_id"] = json!(id);
                    if choice == REJECT {
                        crate::memory::corrections::declined(tx, *conversation, id, told.approval.as_ref(), &told.what).await?;
                    }
                    if let Some(data) = connection {
                        registration::open_install(tx, keeper, todo.0, id, client.as_str(), &data).await?;
                        registration = Some(Approved {
                            card: todo.0,
                            answer: id,
                            conversation: *conversation,
                            client,
                            owner_device: asking.device().is_some(),
                            data,
                        });
                        continue;
                    }
                    if choice == APPROVE {
                        grant::grant(tx, keeper, *conversation, content_version, &told.what, Some(id)).await?;
                    }
                }
                let native = Some(reply);
                let act = chat::tool_calls::named_act(tx, key.as_ref()).await?;
                grant::grant_act(tx, keeper, &told.answer, act, asking.device().is_some()).await?;
                let Some(row) = &row else { continue };
                let conversation = match &key {
                    Some(Key::Question { conversation, .. }) => *conversation,
                    Some(Key::Decision { .. }) | None => crate::talk::app_conversation(tx, keeper, row).await?,
                };
                // Secret answers go only to the conversation's shell so the follow-up turn does not quote the value.
                let setting = match (told.once_key.as_deref(), answer) {
                    (Some(k), Answer::Text(_)) => Setting::of(k, typed),
                    (Some(k), Answer::Option(_)) => Setting::declined(k),
                    _ => None,
                };
                let said = match (setting, answer) {
                    (Some(s), Answer::Option(option)) => { settings.push(s); option.to_owned() }
                    (Some(s), _) => {
                        let msg = format!("given. {} is set for this conversation's commands; its value is not shown", s.variable);
                        settings.push(s);
                        msg
                    }
                    (None, _) => told.answer.clone(),
                };
                let words = format!(
                    "My answer to \"{}\": {said}\n\nThe to-do is done. Say nothing about the to-do itself; act on the answer.",
                    told.what
                );
                let words = if ended == todo && proposal.is_some() {
                    format!("My answer to the MCP connection request: {said}.")
                } else { words };
                let mut input = Input::from_words(client, &words);
                input.owner_device = asking.device().is_some();
                turns.push(queue_answer(tx, keeper, row, conversation, &input, native).await?);
            }
            let items = load_items(tx, &todos, app.hold).await?;
            Ok(Ok((items, turns, settings, registration)))
        })
        .await??;
    let installed = match registration {
        Some(approved) => {
            let installed = approved.install(app, keeper).await;
            let (turn, installed) = approved.report(app, keeper, installed).await?;
            turns.extend(turn);
            installed
        }
        None => Ok(()),
    };
    for setting in settings {
        match &setting.value {
            Some(value) => app
                .services
                .shells
                .set(setting.conversation, &setting.variable, value),
            None => app
                .services
                .shells
                .decline(setting.conversation, &setting.variable),
        }
    }
    for turn in turns {
        talk::push_quiet(app, &mut waiting, turn);
    }
    installed?;
    mark_acts(app, &mut items).await?;
    accepts(&asking, &mut items);
    Ok(Json(json!({"items": items})))
}

async fn reports(State(app): AppState, uri: Uri) -> JsonRes {
    Ok(Json(
        json!({"reports": app.shared_json(REPORTS_LIST, &[&query(&uri, "item")]).await?}),
    ))
}

fn report_version(uri: &Uri) -> Result<Option<i64>, Refusal> {
    query(uri, "version")
        .map(|t| match t.parse::<i64>() {
            Ok(v) if v >= 1 => Ok(v),
            _ => Err(Refusal::bad_request(
                "invalid_version",
                "version must be a whole number from 1",
            )),
        })
        .transpose()
}

async fn report_image(
    State(app): AppState,
    Path((id, position)): Path<(String, String)>,
    uri: Uri,
) -> Res {
    let missing = || Refusal::not_found("unknown_image", "no such picture in this report version");
    let position = position.parse::<i32>().map_err(|_| missing())?;
    let version = report_version(&uri)?;
    let (media, bytes): (String, Vec<u8>) = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT media, bytes FROM goals.report_item_images
                 WHERE report_id = $1 AND version = coalesce($2::bigint, newest) AND position = $3",
                    &[&id, &version, &position],
                )
                .await?
                .map(|row| (row.get(0), row.get(1))))
        })
        .await?
        .ok_or_else(missing)?;
    Ok((
        [
            (header::CONTENT_TYPE, media),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        bytes,
    )
        .into_response())
}

async fn report(State(app): AppState, Path(id): Path<String>, uri: Uri) -> JsonRes {
    let version = report_version(&uri)?;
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
