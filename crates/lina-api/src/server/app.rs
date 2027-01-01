// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The routes of LINA's own clients: conversations, goals, approvals, the event stream and
//! the messages of the messengers. They stay when Psyche takes over the other routes.

use std::io::{self, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use lina_talk::sdk::STARTED_EVENT;

use super::{Answer, Shared, actions, not_found};
use crate::backend::Uuid;
use crate::digest::{hex, sha256};
use crate::engine::{
    Accepted, Core, EditState, Edited, End, Engine, Phase, Refusal, now, unknown_notice,
};
use crate::http::{BODY, Request};
use crate::ids::random_token;
use crate::json::Json;
use crate::views::{self, ItemFilter, Needle};
use crate::ws::{self, Frame};

const TICKET_LIFE: Duration = Duration::from_secs(60);
/// An idle event stream gets an empty batch this often.
const IDLE: Duration = Duration::from_secs(3);
/// Changes close together go out in one batch.
const GAP: Duration = Duration::from_millis(50);
const TEXT_LIMIT: usize = 4000;

/// The request is already admitted and the core is ready.
pub(super) fn route(
    shared: &Shared,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
) -> Result<Answer, Refusal> {
    match path {
        ["events", "ticket"] => {
            request.expect("POST")?;
            issue(shared).map(Answer::Json)
        }
        ["events"] => {
            request.expect("GET")?;
            events(shared, request, reader, out)
        }
        ["agents"] => {
            request.expect("GET")?;
            let agents = shared.engine.core().agents();
            Ok(tagged(request, agents))
        }
        ["notices"] => {
            request.expect("GET")?;
            let notices = shared.engine.core().notices(request.query("before"));
            notices.map(Answer::Json).ok_or_else(unknown_notice)
        }
        ["notices", "read"] => {
            request.expect("POST")?;
            let body = request.body(reader, BODY)?;
            let through = body.text_at(&["through"]).and_then(Uuid::parse);
            let through = through.ok_or_else(unknown_notice)?;
            shared.engine.read_notices(through).map(Answer::Json)
        }
        ["notices", notice, "read"] => {
            request.expect("POST")?;
            let notice = Uuid::parse(notice).ok_or_else(unknown_notice)?;
            shared.engine.read_notice(notice).map(Answer::Json)
        }
        ["talk", "search"] => {
            request.expect("POST")?;
            let needle = needle(&request.body(reader, BODY)?)?;
            Ok(Answer::Json(shared.engine.core().search_talk(&needle)))
        }
        ["goals", "search"] => {
            request.expect("POST")?;
            let needle = needle(&request.body(reader, BODY)?)?;
            Ok(Answer::Json(shared.engine.core().search_work(&needle)))
        }
        ["decisions"] => {
            request.expect("GET")?;
            decisions(&shared.engine.core(), request).map(Answer::Json)
        }
        ["decisions", decision] => {
            request.expect("GET")?;
            let id = decision.parse().ok();
            let decision = id.and_then(|id| shared.engine.core().decision(id));
            decision
                .map(Answer::Json)
                .ok_or_else(|| Refusal::new(404, "unknown_decision", "there is no such decision"))
        }
        ["reports"] => {
            request.expect("GET")?;
            let reports = shared.engine.core().report_list(request.query("item"));
            Ok(Answer::Json(reports))
        }
        ["reports", report] => {
            request.expect("GET")?;
            let invalid = || {
                let message = "version is a whole number from 1";
                Refusal::new(400, "invalid_version", message)
            };
            let version = request.query("version").map(|text| {
                let version = text.parse().ok().filter(|version| *version > 0);
                version.ok_or_else(invalid)
            });
            let version = version.transpose()?;
            let report = Uuid::parse(report);
            let report = report.and_then(|id| shared.engine.core().report(id, version));
            report.map(Answer::Json).ok_or_else(|| {
                let message = "no report or version has this id";
                Refusal::new(404, "unknown_report", message)
            })
        }
        ["agents", agent, "talk", rest @ ..] => {
            if *agent != shared.engine.core().config.agent.as_str() {
                return Err(Refusal::new(404, "unknown_agent", "no such agent"));
            }
            talk(shared, request, rest, reader, out)
        }
        ["goals", "items"] if request.method == "POST" => {
            client(request)?;
            let body = request.body(reader, BODY)?;
            add(shared, &body)
        }
        ["goals", "items", "check"] => {
            request.expect("POST")?;
            let first = actions::check(&request.body(reader, BODY)?)?;
            shared.engine.check_off(first).map(Answer::Json)
        }
        ["goals", "items"] => {
            request.expect("GET")?;
            items(&shared.engine.core(), request).map(Answer::Json)
        }
        ["goals", "items", item] => {
            request.expect("GET")?;
            let id = item_id(item)?;
            let item = shared.engine.core().item(id);
            item.map(Answer::Json).ok_or_else(unknown_item)
        }
        ["goals", "items", item, "sources"] => {
            request.expect("GET")?;
            let goal = item_id(item)?;
            let instruction = request.query("instruction");
            if instruction.is_some_and(|id| Uuid::parse(id).is_none()) {
                let message = "the goal or selected source is unavailable";
                return Err(Refusal::new(404, "goal_source_unavailable", message));
            }
            let sources = shared.engine.core().goal_sources(goal);
            sources.map(Answer::Json).ok_or_else(unknown_item)
        }
        ["goals", "items", item, "answer"] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader, BODY)?;
            answer(shared, item_id(item)?, &body).map(Answer::Json)
        }
        ["goals", "items", item, "title"] => {
            request.expect("POST")?;
            client(request)?;
            let title = actions::title(&request.body(reader, BODY)?)?;
            let goal = item_id(item)?;
            shared.engine.rename_goal(goal, &title).map(Answer::Json)
        }
        ["goals", "items", item, "area"] => {
            request.expect("POST")?;
            let area = actions::area(&request.body(reader, BODY)?)?;
            let goal = item_id(item)?;
            shared.engine.file_goal(goal, &area).map(Answer::Json)
        }
        ["goals", "items", item, "done"] => {
            request.expect("POST")?;
            let goal = item_id(item)?;
            shared.engine.mark_goal_done(goal).map(Answer::Json)
        }
        ["goals", "items", item, "undo"] => {
            request.expect("POST")?;
            let goal = item_id(item)?;
            shared.engine.undo_goal_done(goal).map(Answer::Json)
        }
        ["goals", "items", item, "seen"] => {
            request.expect("POST")?;
            shared.engine.see_goal(item_id(item)?).map(Answer::Json)
        }
        ["goals", "items", item, "hold"] => {
            request.expect("POST")?;
            actions::hold(&request.body(reader, BODY)?)?;
            shared.engine.hold(item_id(item)?).map(Answer::Json)
        }
        ["goals", "items", item, "reopen"] => {
            request.expect("POST")?;
            shared.engine.reopen(item_id(item)?).map(Answer::Json)
        }
        ["channels", path @ ..] => {
            let body = |limit| request.bytes(reader, limit);
            let answer = shared.engine.messengers.answer(request, path, body);
            answer.ok_or_else(not_found)?.map(Answer::Json)
        }
        _ => Err(not_found()),
    }
}

/// The client keeps the answer and asks whether it still holds.
fn tagged(request: &Request, body: Json) -> Answer {
    let etag = format!("\"{}\"", hex(&sha256(body.to_string().as_bytes())));
    let body = (!request.holds(&etag)).then_some(body);
    Answer::Tagged(etag, body)
}

fn needle(body: &Json) -> Result<Needle, Refusal> {
    body.text_at(&["query"])
        .and_then(Needle::new)
        .ok_or_else(|| Refusal::new(400, "invalid_search", "Enter 1 to 256 characters."))
}

fn decisions(core: &Core, request: &Request) -> Result<Json, Refusal> {
    const KINDS: [&str; 11] = [
        "kept",
        "undone",
        "removed",
        "refused",
        "act",
        "routine",
        "withdrawn",
        "approval_answer",
        "allowed",
        "blocked",
        "guarded",
    ];
    let invalid = |message| Refusal::new(400, "invalid_filter", message);
    let conversation = request
        .query("conversation")
        .map(|id| Uuid::parse(id).ok_or_else(|| invalid("conversation is a UUID")));
    let conversation = conversation.transpose()?;
    let kind = request.query("kind");
    if kind.is_some_and(|kind| !KINDS.contains(&kind)) {
        return Err(invalid("kind is a kind of decision"));
    }
    let limit = match request.query("limit") {
        None => 50,
        Some(text) => number(text, 200).map_err(|_| invalid("limit is 1 to 200"))?,
    };
    let agent = request.query("agent");
    // So far the core records no other kind.
    let has = agent.is_none_or(|agent| agent == core.config.agent.as_str())
        && conversation.is_none_or(|id| id == core.session)
        && kind.is_none_or(|kind| kind == "approval_answer");
    let decisions = if has { core.decisions(limit) } else { vec![] };
    Ok(Json::object([("decisions", decisions.into())]))
}

fn unknown_item() -> Refusal {
    Refusal::new(404, "unknown_item", "no such item")
}

fn item_id(text: &str) -> Result<Uuid, Refusal> {
    Uuid::parse(text).ok_or_else(unknown_item)
}

pub(super) const CLIENTS: [&str; 6] = [
    "web", "desktop", "mobile", "glasses", "telegram", "terminal",
];

fn client(request: &Request) -> Result<(), Refusal> {
    match request.header("x-lina-client") {
        Some(name) if CLIENTS.contains(&name) => Ok(()),
        _ => Err(Refusal::new(
            400,
            "invalid_client",
            "X-Lina-Client is required",
        )),
    }
}

fn talk(
    shared: &Shared,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
) -> Result<Answer, Refusal> {
    let engine = &shared.engine;
    match path {
        [] if request.method == "GET" => {
            let limit = request
                .query("limit")
                .map(|text| number(text, 500))
                .transpose()?;
            let history = engine.core().history(limit, request.query("before"));
            history
                .map(Answer::Json)
                .ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))
        }
        [] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader, BODY)?;
            let (id, text) = message(&body, &["id", "parts", "after_this"])?;
            let id = match id {
                Some(id) => id,
                None => Uuid::random()
                    .map_err(|error| Refusal::new(503, "transient", error.to_string()))?,
            };
            let after_this = match body.get("after_this") {
                None => false,
                Some(Json::Bool(after_this)) => *after_this,
                Some(_) => return Err(invalid_talk("after_this is true or false")),
            };
            let accepted = engine.ask(id, &text, None, None, after_this)?;
            stream(engine, &accepted, out);
            Ok(Answer::Streamed)
        }
        ["sources"] => {
            request.expect("GET")?;
            let pages = engine.read_pages()?;
            let agent = engine.core().config.agent.as_str().to_owned();
            Ok(Answer::Json(views::pages(&agent, &pages)))
        }
        ["references"] => {
            request.expect("GET")?;
            let files = engine.work_files(request.query("q").unwrap_or_default());
            let files = files.into_iter();
            let files = files.map(|path| Json::object([("path", path.into())]));
            let files = files.collect::<Vec<_>>();
            Ok(Answer::Json(Json::object([("files", files.into())])))
        }
        ["messages", old, "correct"] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader, BODY)?;
            let (id, text) = message(&body, &["id", "parts"])?;
            let id = id.ok_or_else(|| invalid_talk("a correction needs an id"))?;
            let accepted = engine.ask(id, &text, Some(old), None, false)?;
            stream(engine, &accepted, out);
            Ok(Answer::Streamed)
        }
        ["messages", message, "edit", "hold"] => {
            request.expect("POST")?;
            let text = request.text(reader, BODY)?;
            let body = match text.as_str() {
                "" => Json::object([]),
                text => crate::http::json(text)?,
            };
            let edit = match edit_id(&body, &["edit_id"])? {
                Some(edit) => edit.to_owned(),
                None => Uuid::random()
                    .map_err(|error| Refusal::new(503, "transient", error.to_string()))?
                    .to_string(),
            };
            engine.hold_message(message, &edit).map(edited)
        }
        ["messages", message, "edit", "save"] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader, BODY)?;
            let edit = edit_id(&body, &["edit_id", "parts"])?.ok_or_else(no_edit)?;
            engine
                .save_message(message, edit, &words(&body)?)
                .map(edited)
        }
        ["messages", message, "edit", "cancel"] => {
            request.expect("POST")?;
            let body = request.body(reader, BODY)?;
            let edit = edit_id(&body, &["edit_id"])?.ok_or_else(no_edit)?;
            engine.release_message(message, edit).map(edited)
        }
        ["stop"] => {
            request.expect("POST")?;
            engine.stop(request.query("message_id"))?;
            Ok(Answer::Empty)
        }
        _ => Err(not_found()),
    }
}

pub(super) fn number(text: &str, most: usize) -> Result<usize, Refusal> {
    text.parse()
        .ok()
        .filter(|number| (1..=most).contains(number))
        .ok_or_else(|| Refusal::new(400, "invalid_query", "a number is out of range"))
}

fn invalid_talk(message: impl Into<String>) -> Refusal {
    Refusal::new(400, "invalid_talk_body", message)
}

fn no_edit() -> Refusal {
    Refusal::new(400, "invalid_edit_body", "edit_id is missing")
}

fn edit_id<'a>(body: &'a Json, fields: &[&str]) -> Result<Option<&'a str>, Refusal> {
    actions::only(body, fields, "invalid_edit_body")?;
    let Some(edit) = body.get("edit_id") else {
        return Ok(None);
    };
    let visible = |text: &&str| {
        (1..=128).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
    };
    edit.text().filter(visible).map(Some).ok_or_else(|| {
        let message = "edit_id takes 1 to 128 visible ASCII characters without spaces";
        Refusal::new(400, "invalid_edit_body", message)
    })
}

fn edited(edited: Edited) -> Answer {
    let state = match edited.state {
        EditState::Held => "held",
        EditState::Saved => "saved",
        EditState::Cancelled => "cancelled",
    };
    let mut body = Json::object([
        ("state", state.into()),
        ("message_id", edited.message.into()),
        ("edit_id", edited.edit.into()),
    ]);
    if let Some(text) = edited.text {
        body = body.with("content", text.as_str()).with("text", text);
    }
    if edited.state != EditState::Held {
        body = body.with("replayed", edited.replayed);
    }
    Answer::Json(body)
}

/// Text is all this core takes so far. It refuses the contract's other fields,
/// because dropping one silently would change what the person asked.
fn message(body: &Json, fields: &[&str]) -> Result<(Option<Uuid>, String), Refusal> {
    let Json::Object(given) = body else {
        return Err(invalid_talk("an object is required"));
    };
    if let Some((name, _)) = given.iter().find(|(name, _)| !fields.contains(&&**name)) {
        return Err(invalid_talk(format!("{name} is not supported yet")));
    }
    let id = body
        .get("id")
        .map(|id| {
            id.text()
                .and_then(Uuid::parse)
                .ok_or_else(|| invalid_talk("id is not a UUID"))
        })
        .transpose()?;
    Ok((id, words(body)?))
}

/// The text of a message from its parts.
fn words(body: &Json) -> Result<String, Refusal> {
    let mut texts = vec![];
    for part in body.get("parts").map(Json::list).unwrap_or_default() {
        match (part, part.text_at(&["type"]), part.text_at(&["text"])) {
            (Json::Object(fields), Some("text"), Some(text)) if fields.len() == 2 => {
                texts.push(text);
            }
            _ => return Err(invalid_talk("only text parts are supported yet")),
        }
    }
    let text = texts.join("\n");
    if text.trim().is_empty() {
        return Err(invalid_talk("a message needs text"));
    }
    if text.chars().count() > TEXT_LIMIT {
        return Err(Refusal::new(
            413,
            "too_long",
            "a message has at most 4000 characters",
        ));
    }
    Ok(text)
}

fn add(shared: &Shared, body: &Json) -> Result<Answer, Refusal> {
    let (agent, todo) = actions::new_item(body)?;
    if agent.is_some_and(|agent| agent != shared.engine.core().config.agent.as_str()) {
        return Err(Refusal::new(404, "unknown_agent", "no such agent"));
    }
    let (item, opened) = shared.engine.add_todo(todo)?;
    Ok(if opened {
        Answer::Created(item)
    } else {
        Answer::Json(item)
    })
}

fn answer(shared: &Shared, item: Uuid, body: &Json) -> Result<Json, Refusal> {
    let bad = |code, message: &str| Refusal::new(400, code, message);
    let Json::Object(fields) = body else {
        return Err(bad("invalid_answer", "an object is required"));
    };
    if shared.engine.core().todo(item).is_some() {
        let words = actions::words(body)?;
        let item = shared.engine.answer_todo(item, words)?;
        return Ok(Json::object([("items", vec![item].into())]));
    }
    if fields
        .iter()
        .any(|(name, _)| name == "text" || name == "rest")
    {
        return Err(bad("not_an_option", "an approval takes approve or reject"));
    }
    if fields
        .iter()
        .any(|(name, _)| name != "option" && name != "target")
    {
        return Err(bad(
            "invalid_answer",
            "only option and target are supported yet",
        ));
    }
    let approve = match body.text_at(&["option"]) {
        Some("approve") => true,
        Some("reject") => false,
        _ => return Err(bad("not_an_option", "an approval takes approve or reject")),
    };
    let view = shared.engine.core().item(item).ok_or_else(unknown_item)?;
    let Some(target) = view.text_at(&["todo", "approval", "target"]) else {
        return Err(bad("not_an_option", "this item takes no answer"));
    };
    if let Some(seen) = body.get("target")
        && seen.text() != Some(target)
    {
        return Err(Refusal::new(
            409,
            "approval_changed",
            "the approval is for another target",
        ));
    }
    shared.engine.decide(item, approve)?;
    let item = shared.engine.core().item(item);
    Ok(Json::object([(
        "items",
        item.into_iter().collect::<Vec<_>>().into(),
    )]))
}

fn items(core: &Core, request: &Request) -> Result<Json, Refusal> {
    let flag = |name| match request.query(name) {
        None => Ok(None),
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(Refusal::new(
            400,
            "invalid_query",
            format!("{name} is true or false"),
        )),
    };
    let kind = request.query("kind");
    if kind.is_some_and(|kind| !["goal", "task", "todo"].contains(&kind)) {
        return Err(Refusal::new(
            400,
            "invalid_query",
            "kind is goal, task or todo",
        ));
    }
    let elsewhere = request
        .query("agent")
        .is_some_and(|agent| agent != core.config.agent.as_str())
        || request
            .query("conversation")
            .is_some_and(|id| Uuid::parse(id) != Some(core.session));
    let filter = ItemFilter {
        kind: kind.map(str::to_owned),
        on_person: flag("on_person")?,
        ended: flag("final")?,
        in_conversation: request.query("conversation").is_some(),
        limit: match request.query("limit") {
            None => 50,
            Some(text) => number(text, usize::MAX)?,
        },
    };
    let items = if elsewhere {
        vec![]
    } else {
        core.items(&filter)
    };
    Ok(Json::object([("items", items.into())]))
}

/// The events of one reply, in the frames of `AgentTalkEvent`.
struct Frames<'a> {
    out: &'a mut TcpStream,
    run: String,
    session: String,
    seq: i64,
}

impl Frames<'_> {
    fn send(&mut self, event: &str, data: Json) -> io::Result<()> {
        write!(self.out, "event: {event}\ndata: {data}\n\n")
    }

    fn run_event(&mut self, event: &str, fields: &[(&str, Json)]) -> io::Result<()> {
        self.seq += 1;
        let mut data = Json::object([
            ("session_id", self.session.as_str().into()),
            ("run_id", self.run.as_str().into()),
            ("seq", Json::Int(self.seq)),
            ("ts", Json::Float(now() as f64 / 1000.0)),
        ]);
        for (name, value) in fields {
            data = data.with(name, value.clone());
        }
        self.send(event, data)
    }
}

/// A reader that leaves stops nothing: the reply goes on and history has it.
fn stream(engine: &Engine, accepted: &Accepted, out: &mut TcpStream) {
    let _ = follow(engine, accepted, out);
}

fn follow(engine: &Engine, accepted: &Accepted, out: &mut TcpStream) -> io::Result<()> {
    out.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
    )?;
    let core = engine.core();
    let message = core.message_id(accepted.request);
    let agent = core.config.agent.as_str().to_owned();
    let session = core.session.to_string();
    drop(core);
    let mut started = Json::object([
        ("agent", agent.into()),
        ("session_id", session.as_str().into()),
        ("message_id", message.as_str().into()),
    ]);
    let as_joined = started.clone().with("delivery", "steered");
    if accepted.duplicate {
        started = started.with("delivery", "duplicate");
    } else if accepted.queued {
        started = started.with("delivery", "queued");
    }
    let mut frames = Frames {
        out,
        run: accepted.request.to_string(),
        session,
        seq: 0,
    };
    frames.send(STARTED_EVENT, started)?;
    if accepted.duplicate {
        return frames.run_event("done", &[]);
    }
    let reply = format!("{message}:reply");
    let id = || ("message_id", Json::from(reply.as_str()));
    let (mut runs, mut seen) = (0, 0);
    // A client puts the pieces together, and those of a reply that began again do not belong to
    // the ones it has. It gets the whole answer at the end.
    let mut in_pieces = true;
    loop {
        let progress = engine.progress(accepted.turn, runs, seen);
        if progress.runs != runs {
            in_pieces &= seen == 0;
            seen = 0;
        }
        if progress.runs > 0 && runs == 0 {
            // It can have been edited while it waited.
            let text = engine.core().turns[accepted.turn].text.clone();
            let user = Json::object([("role", "user".into()), ("content", text.into())]);
            frames.run_event("run.started", &[("user_message", user)])?;
            let assistant =
                Json::object([("id", reply.as_str().into()), ("role", "assistant".into())]);
            frames.run_event("message.started", &[("message", assistant)])?;
        }
        runs = progress.runs;
        seen += progress.deltas.len();
        for delta in progress.deltas.into_iter().filter(|_| in_pieces) {
            frames.run_event("assistant.delta", &[id(), ("delta", delta.into())])?;
        }
        let Some(end) = progress.end else {
            continue;
        };
        match end {
            End::Answered(content) => {
                frames.run_event("assistant.completed", &[id(), ("content", content.into())])?;
                frames.run_event("run.completed", &[id()])?;
            }
            End::Joined => frames.send(STARTED_EVENT, as_joined)?,
            End::Cancelled => frames.run_event("run.cancelled", &[id()])?,
            End::Failed(cause, fault) => {
                let fields = [
                    ("cause", cause.into()),
                    ("fault", fault.kind.code().into()),
                    ("message", fault.message.into()),
                ];
                frames.run_event("error", &fields)?;
                frames.run_event("run.failed", &[id()])?;
            }
        }
        return frames.run_event("done", &[]);
    }
}

/// Browsers cannot set a header on a WebSocket, so a ticket opens one stream.
fn issue(shared: &Shared) -> Result<Json, Refusal> {
    let ticket =
        random_token().map_err(|error| Refusal::new(503, "transient", error.to_string()))?;
    let now = Instant::now();
    let mut tickets = shared.tickets.lock().expect("tickets");
    tickets.retain(|_, until| now < *until);
    tickets.insert(ticket.clone(), now + TICKET_LIFE);
    Ok(Json::object([
        ("ticket", ticket.into()),
        ("expires_in", Json::Int(TICKET_LIFE.as_secs() as i64)),
    ]))
}

pub(super) fn redeem(shared: &Shared, ticket: &str) -> bool {
    let until = shared.tickets.lock().expect("tickets").remove(ticket);
    until.is_some_and(|until| Instant::now() < until)
}

fn events(
    shared: &Shared,
    request: &Request,
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
) -> Result<Answer, Refusal> {
    let asks = |name: &str, wanted: &str| {
        request.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|v| v.trim().eq_ignore_ascii_case(wanted))
        })
    };
    let key = request
        .header("sec-websocket-key")
        .filter(|_| {
            asks("upgrade", "websocket")
                && asks("connection", "upgrade")
                && asks("sec-websocket-version", "13")
        })
        .ok_or_else(|| Refusal::new(400, "invalid_request", "a WebSocket upgrade is required"))?;
    // A write of either thread is one whole frame.
    let writer = Mutex::new(out);
    let gone = AtomicBool::new(false);
    let _ = thread::scope(|scope| -> io::Result<()> {
        {
            let mut out = writer.lock().expect("event stream");
            write!(
                out,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                ws::accept_key(key)
            )?;
            out.set_read_timeout(None)?;
        }
        scope.spawn(|| {
            loop {
                match ws::read(reader, true) {
                    Ok(Frame::Ping(data)) => {
                        if ws::pong(*writer.lock().expect("event stream"), &data, false).is_err() {
                            break;
                        }
                    }
                    Ok(Frame::Text(_) | Frame::Pong) => {}
                    Ok(Frame::Close) | Err(_) => break,
                }
            }
            gone.store(true, Ordering::SeqCst);
        });
        let result = tell(&shared.engine, request.query("since"), &writer, &gone);
        let mut out = writer.lock().expect("event stream");
        let _ = ws::write(*out, &Frame::Close, false);
        // This also ends the reading thread.
        let _ = out.shutdown(Shutdown::Both);
        result
    });
    Ok(Answer::Streamed)
}

fn tell(
    engine: &Engine,
    since: Option<&str>,
    writer: &Mutex<&mut TcpStream>,
    gone: &AtomicBool,
) -> io::Result<()> {
    let (mut at, mut news) = engine.core().feed.open(since);
    loop {
        let text = news.json().to_string();
        ws::write(
            *writer.lock().expect("event stream"),
            &Frame::Text(text),
            false,
        )?;
        let until = Instant::now() + IDLE;
        let mut core = engine.core();
        loop {
            if core.closing || core.phase != Phase::Ready || gone.load(Ordering::SeqCst) {
                return Ok(());
            }
            let left = until.saturating_duration_since(Instant::now());
            if core.feed.last() != at || left.is_zero() {
                break;
            }
            core = engine.wait(core, left);
        }
        drop(core);
        thread::sleep(GAP);
        (at, news) = engine.core().feed.after(at);
    }
}
