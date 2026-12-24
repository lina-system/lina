// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A small core in this process. It follows the real one where a client can tell: the token gate and its order with the
//! ticket, tickets that work once, the cursor `<boot>.<seq>`, and history windows (`core/src/adapters/serve.rs`,
//! `core/src/platform/events.rs`, `core/src/talk/history.rs`).

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::serve::ListenerExt;
use axum::{Json, Router};
use futures_util::{StreamExt, stream};
use lina_native_client::{Api, ClientName, ClientState, ServerUrl, Session, Timing, Token};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

pub const TOKEN: &str = "device-token";
pub const CODE: &str = "ABCDEFGH";

/// A circuit breaker for a signal that never comes, not a wait.
const LIMIT: Duration = Duration::from_secs(20);

pub const QUICK: Timing = Timing {
    first_retry: Duration::from_millis(1),
    longest_retry: Duration::from_millis(4),
    silence: Duration::from_secs(20),
};

#[derive(Default)]
struct Records {
    boot: u32,
    events: Vec<Value>,
    revoked: bool,
    tickets: HashSet<String>,
    issued: u32,
    agents: Vec<Value>,
    items: Vec<Value>,
    talk: HashMap<String, Vec<Value>>,
    fail_reads: bool,
    refuse_sends: bool,
    lose_answers: bool,
    route_sends: bool,
    give_up_sends: bool,
    /// Messages that wait for the running turn, with their agent.
    steers: Vec<(String, Value)>,
    requests: Vec<String>,
}

impl Records {
    fn cursor(&self, seq: usize) -> String {
        format!("boot{}.{seq}", self.boot)
    }

    fn store(&mut self, agent: &str, message: Value) {
        self.talk.entry(agent.to_owned()).or_default().push(message);
        self.event("talk", "message", agent);
    }

    fn event(&mut self, source: &str, kind: &str, id: &str) {
        self.events
            .push(json!({"source": source, "kind": kind, "id": id, "at": 1_766_000_000}));
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Signal {
    changes: u32,
    /// Sockets opened before this many cuts are gone.
    cuts: u32,
}

struct Core {
    records: Mutex<Records>,
    signal: watch::Sender<Signal>,
    reads_held: watch::Sender<bool>,
    sends_held: watch::Sender<bool>,
    tickets_held: watch::Sender<bool>,
    turn_runs: watch::Sender<bool>,
    /// How many messages reached the core.
    sends: watch::Sender<u32>,
    opened: mpsc::UnboundedSender<Option<String>>,
}

impl Core {
    fn records(&self) -> MutexGuard<'_, Records> {
        self.records.lock().unwrap()
    }
}

pub struct FakeCore {
    pub server: ServerUrl,
    core: Arc<Core>,
    opened: mpsc::UnboundedReceiver<Option<String>>,
}

impl FakeCore {
    /// Serves one agent, `alpha`, with one message.
    pub async fn start() -> Self {
        let (sender, opened) = mpsc::unbounded_channel();
        let core = Arc::new(Core {
            records: Mutex::default(),
            signal: watch::Sender::default(),
            reads_held: watch::Sender::default(),
            sends_held: watch::Sender::default(),
            tickets_held: watch::Sender::default(),
            turn_runs: watch::Sender::default(),
            sends: watch::Sender::default(),
            opened: sender,
        });
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
        let server = ServerUrl::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let router = router(Arc::clone(&core));
        // Else Linux holds the first message back for about 40 ms, until the client confirms the upgrade answer.
        let listener = listener.tap_io(|connection| connection.set_nodelay(true).unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let fake = Self { server, core, opened };
        fake.core.records().agents.push(agent("alpha"));
        fake.write("alpha", "m1", "hello");
        fake
    }

    pub fn api(&self) -> Api {
        Api::new(self.server.clone(), ClientName::Desktop, Token::new(TOKEN).unwrap()).unwrap()
    }

    pub fn session(&self) -> Session {
        Session::start(&Handle::current(), self.api(), None, QUICK)
    }

    /// The cursor the next socket was opened with.
    pub async fn next_socket(&mut self) -> Option<String> {
        timeout(LIMIT, self.opened.recv())
            .await
            .expect("a socket opens")
            .unwrap()
    }

    /// Commits a message and its event together, as the core does.
    pub fn write(&self, conversation: &str, id: &str, text: &str) {
        self.commit(|records| {
            let message = json!({"id": id, "role": "assistant", "content": text, "timestamp": 1.0});
            records.store(conversation, message);
        });
    }

    /// Forgets a reply: it leaves the history, and the event is the one a new message has
    /// (`storage/postgres/migrations/0360_talk_queued_edits.sql`).
    pub fn forget(&self, conversation: &str, id: &str) {
        self.commit(|records| {
            let held = records.talk.get_mut(conversation).unwrap();
            let before = held.len();
            held.retain(|message| message["id"] != id);
            assert_eq!(held.len() + 1, before, "{id} was there");
            records.event("talk", "message", conversation);
        });
    }

    pub fn add_agent(&self, id: &str) {
        self.commit(|records| {
            records.agents.push(agent(id));
            records.event("agents", "agents", id);
        });
    }

    /// Changes the history without an event, as only a restart or a restore can.
    pub fn replace_history(&self, conversation: &str, id: &str, text: &str) {
        let message = json!({"id": id, "role": "assistant", "content": text, "timestamp": 1.0});
        self.core.records().talk.insert(conversation.to_owned(), vec![message]);
    }

    pub fn refuse_sends(&self) {
        self.core.records().refuse_sends = true;
    }

    /// While set, a message is taken but its sender is not told.
    pub fn lose_answers(&self, lose: bool) {
        self.core.records().lose_answers = lose;
    }

    /// From now on a message goes to a to-do, and its conversation never shows it.
    pub fn route_sends(&self) {
        self.core.records().route_sends = true;
    }

    /// From now on a message is let in, and then the turn it was to join is stopped.
    pub fn give_up_sends(&self) {
        self.core.records().give_up_sends = true;
    }

    /// From now on a turn runs. A message waits for it in line, and its sender is only told that the core is there
    /// (`core/src/talk/steer.rs`).
    pub fn start_turn(&self) {
        self.core.turn_runs.send_replace(true);
    }

    /// The turn takes the messages that wait, in the order they came.
    pub fn end_turn(&self) {
        self.commit(|records| {
            for (agent, message) in std::mem::take(&mut records.steers) {
                records.store(&agent, message);
            }
            self.core.turn_runs.send_replace(false);
        });
    }

    /// While set, a message that reached the core is not stored. The core forgets it when its sender goes away.
    pub fn hold_sends(&self, hold: bool) {
        self.core.sends_held.send_replace(hold);
    }

    /// Waits until this many messages reached the core.
    pub async fn reached(&self, sends: u32) {
        let mut reached = self.core.sends.subscribe();
        let reached = timeout(LIMIT, reached.wait_for(|reached| *reached >= sends)).await;
        reached.expect("the message reaches the core").unwrap();
    }

    /// While set, every read is refused with 503. The events socket goes on.
    pub fn fail_reads(&self, fail: bool) {
        self.core.records().fail_reads = fail;
    }

    /// While set, no read is answered. The events socket goes on.
    pub fn hold_reads(&self, hold: bool) {
        self.core.reads_held.send_replace(hold);
    }

    /// While set, no request for a ticket is answered, so nothing connects and no token is judged.
    pub fn hold_tickets(&self, hold: bool) {
        self.core.tickets_held.send_replace(hold);
    }

    /// Cuts every socket. `change` runs first, so nothing can connect in between.
    pub fn cut(&self, change: impl FnOnce(&Self)) {
        change(self);
        self.core.signal.send_modify(|signal| signal.cuts += 1);
    }

    /// Starts a new boot: cursors from before mean nothing to it.
    pub fn restart(&self) {
        self.core.records().boot += 1;
        self.cut(|_| {});
    }

    /// Removes the pairing: open sockets close with a policy code, and the token stops working.
    pub fn revoke(&self) {
        self.commit(|records| records.revoked = true);
    }

    pub fn unused_tickets(&self) -> usize {
        self.core.records().tickets.len()
    }

    pub fn texts(&self, conversation: &str) -> Vec<String> {
        let records = self.core.records();
        records.talk[conversation]
            .iter()
            .map(|m| m["content"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The reads since the last call, without the ones for sockets.
    pub fn take_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.core.records().requests)
    }

    fn commit(&self, change: impl FnOnce(&mut Records)) {
        change(&mut self.core.records());
        self.core.signal.send_modify(|signal| signal.changes += 1);
    }
}

/// Waits until the state is as `wanted`, looking again after each change the session tells of.
pub async fn until(session: &Session, what: &str, wanted: impl Fn(&ClientState) -> bool) {
    let reached = async {
        while !session.read(&wanted) {
            session.changed().await;
            session.drain_changes(usize::MAX);
        }
    };
    if timeout(LIMIT, reached).await.is_err() {
        panic!(
            "never reached: {what}; the state is {:?}",
            session.read(|state| format!("{state:?}"))
        );
    }
}

/// Waits until the session has nothing left to read.
pub async fn settled(session: &Session) {
    timeout(LIMIT, session.settled()).await.expect("the session settles");
}

pub fn texts(state: &ClientState) -> Vec<&str> {
    state
        .conversation()
        .map(|open| open.messages().iter().map(|m| m.shown_text()).collect())
        .unwrap_or_default()
}

fn agent(id: &str) -> Value {
    json!({"id": id, "name": id, "specialty": "", "model": null, "reasoning_effort": null, "color": "#336699"})
}

fn router(core: Arc<Core>) -> Router {
    let api = Router::new()
        .route("/agents", get(agents))
        .route("/agents/{agent}/talk", get(history).post(talk))
        .route("/goals/items", get(items).post(add_item))
        .route("/goals/items/{id}/answer", post(answer))
        .route("/events/ticket", post(ticket))
        .route("/events", get(events))
        .layer(middleware::from_fn_with_state(Arc::clone(&core), gate));
    Router::new()
        .nest("/api/lina", api)
        .route("/api/lina/pair", post(pair))
        .with_state(core)
}

fn refusal(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": {"code": code, "message": "refused"}}))).into_response()
}

/// The token admits first. Only without a good one is a ticket used up.
async fn gate(
    State(core): State<Arc<Core>>,
    Query(query): Query<HashMap<String, String>>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() == "/events/ticket" {
        let mut held = core.tickets_held.subscribe();
        held.wait_for(|held| !held).await.unwrap();
    }
    let admitted = {
        let mut records = core.records();
        let path = request.uri().path().to_owned();
        if !path.starts_with("/events") {
            records.requests.push(format!("{} {path}", request.method()));
        }
        let token = request
            .headers()
            .get("x-lina-token")
            .is_some_and(|token| token == TOKEN);
        let ticket = path == "/events" && !token && query.get("ticket").is_some_and(|t| records.tickets.remove(t));
        !records.revoked && (token || ticket)
    };
    if admitted {
        if request.method() == Method::GET && request.uri().path() != "/events" {
            let mut held = core.reads_held.subscribe();
            held.wait_for(|held| !held).await.unwrap();
            if core.records().fail_reads {
                return refusal(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
            }
        }
        next.run(request).await
    } else {
        refusal(StatusCode::UNAUTHORIZED, "unauthorized")
    }
}

fn names_client(headers: &HeaderMap) -> Result<(), Response> {
    let known = ["web", "desktop", "mobile", "glasses", "telegram", "terminal"];
    let named = headers.get("x-lina-client").and_then(|name| name.to_str().ok());
    if named.is_some_and(|name| known.contains(&name)) {
        Ok(())
    } else {
        Err(refusal(StatusCode::BAD_REQUEST, "unknown_client"))
    }
}

async fn agents(State(core): State<Arc<Core>>) -> Json<Value> {
    Json(json!({"agents": core.records().agents}))
}

async fn items(State(core): State<Arc<Core>>) -> Json<Value> {
    Json(json!({"items": core.records().items}))
}

async fn add_item(
    State(core): State<Arc<Core>>,
    headers: HeaderMap,
    Json(new): Json<Value>,
) -> Result<Response, Response> {
    names_client(&headers)?;
    let item = json!({
        "id": "t1", "kind": "todo", "title": new["text"], "state": "waiting", "detail": [], "since": 1, "line": "",
        "agent": new["agent"], "doer": null, "on_person": true, "goal_id": null, "task_id": null,
        "conversation_id": null, "due": new["due"],
        "todo": {
            "options": [], "reason": "", "material": "", "answer": null, "note": null, "answered_by": null,
            "answer_source": null, "opened_by": "person", "judgement": false, "shown": true, "went_ahead": false,
            "endable": true, "assignedAgent": null, "prepared": null
        }
    });
    let mut records = core.records();
    records.items.push(item.clone());
    records.event("goals", "todo", "t1");
    drop(records);
    core.signal.send_modify(|signal| signal.changes += 1);
    Ok((StatusCode::CREATED, Json(item)).into_response())
}

async fn answer(
    State(core): State<Arc<Core>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(answer): Json<Value>,
) -> Result<Json<Value>, Response> {
    names_client(&headers)?;
    if answer["text"] != "" {
        return Err(refusal(StatusCode::BAD_REQUEST, "not_an_option"));
    }
    let mut records = core.records();
    records.items.retain(|item| item["id"] != id.as_str());
    records.event("goals", "todo", &id);
    let left = json!({"items": records.items});
    drop(records);
    core.signal.send_modify(|signal| signal.changes += 1);
    Ok(Json(left))
}

async fn history(
    State(core): State<Arc<Core>>,
    Path(agent): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let records = core.records();
    let Some(all) = records.talk.get(&agent) else {
        return refusal(StatusCode::NOT_FOUND, "unknown_agent");
    };
    let end = query.get("before").map_or(all.len(), |id| {
        all.iter().position(|m| m["id"] == id.as_str()).unwrap_or(0)
    });
    let start = end.saturating_sub(query["limit"].parse().unwrap());
    let mut page = json!({"agent": agent, "session_id": null, "messages": all[start..end]});
    if 0 < start && start < end {
        page["next_before"] = all[start]["id"].clone();
    }
    Json(page).into_response()
}

async fn talk(
    State(core): State<Arc<Core>>,
    Path(agent): Path<String>,
    headers: HeaderMap,
    Json(sent): Json<Value>,
) -> Result<Response, Response> {
    names_client(&headers)?;
    let id = format!("agent:{agent}:{}", sent["id"].as_str().unwrap().replace('-', ""));
    let mut started = json!({"agent": agent, "session_id": "s1", "message_id": id});
    let is_it = |message: &Value| message["id"] == id.as_str();
    let text = &sent["parts"][0]["text"];
    let message = json!({"id": id, "role": "user", "content": text, "text": text, "timestamp": 2.0});
    if *core.turn_runs.borrow() {
        let waits_already = {
            let mut records = core.records();
            let waits = records.steers.iter().any(|(_, message)| is_it(message));
            if !waits {
                records.steers.push((agent, message));
            }
            waits
        };
        started["delivery"] = json!(if waits_already { "duplicate" } else { "steered" });
        core.sends.send_modify(|sends| *sends += 1);
        return Ok(waits_for_the_turn(&core, started));
    }
    core.sends.send_modify(|sends| *sends += 1);
    let mut held = core.sends_held.subscribe();
    held.wait_for(|held| !held).await.unwrap();
    let mut records = core.records();
    if records.refuse_sends {
        return Err(refusal(StatusCode::CONFLICT, "goal_unavailable"));
    }
    if records.give_up_sends {
        return Ok(event_stream(format!("event: run.cancelled\ndata: {started}\n\n")));
    }
    if records.route_sends {
        started["delivery"] = json!("routed");
        return Ok(event_stream(format!("event: talk.started\ndata: {started}\n\n")));
    }
    if records.talk.get(&agent).is_some_and(|held| held.iter().any(is_it)) {
        started["delivery"] = json!("duplicate");
    } else {
        records.store(&agent, message);
    }
    let lost = records.lose_answers;
    drop(records);
    core.signal.send_modify(|signal| signal.changes += 1);
    if lost {
        return Ok(event_stream(": keepalive\n\n".to_owned()));
    }
    Ok(event_stream(format!(
        ": keepalive\n\nevent: talk.started\ndata: {started}\n\nevent: done\ndata: {{}}\n\n"
    )))
}

fn event_stream(events: impl IntoResponse) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], events).into_response()
}

fn waits_for_the_turn(core: &Core, started: Value) -> Response {
    let mut turn_runs = core.turn_runs.subscribe();
    let taken = stream::once(async move {
        turn_runs.wait_for(|runs| !runs).await.unwrap();
        format!("event: talk.started\ndata: {started}\n\n")
    });
    let events = stream::iter([": keepalive\n\n".to_owned()]).chain(taken);
    event_stream(Body::from_stream(events.map(Ok::<_, Infallible>)))
}

async fn pair(Json(body): Json<Value>) -> Response {
    let code: String = body["code"]
        .as_str()
        .unwrap()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    if code.eq_ignore_ascii_case(CODE) {
        Json(json!({"token": TOKEN, "id": "p1", "name": "desk"})).into_response()
    } else {
        refusal(StatusCode::UNAUTHORIZED, "invalid_code")
    }
}

async fn ticket(State(core): State<Arc<Core>>) -> Json<Value> {
    let mut records = core.records();
    records.issued += 1;
    let ticket = format!("ticket-{}", records.issued);
    records.tickets.insert(ticket.clone());
    Json(json!({"ticket": ticket, "expires_in": 60}))
}

async fn events(
    State(core): State<Arc<Core>>,
    Query(query): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let since = query.get("since").cloned();
    // Before the answer, so a cut the test makes after it sees this socket reaches it.
    let signal = core.signal.subscribe();
    upgrade.on_upgrade(move |socket| stream(socket, core, signal, since))
}

async fn stream(mut socket: WebSocket, core: Arc<Core>, mut signal: watch::Receiver<Signal>, since: Option<String>) {
    let opened_at = signal.borrow_and_update().cuts;
    let (mut seq, first) = {
        let records = core.records();
        let last = records.events.len();
        let prefix = records.cursor(0).trim_end_matches('0').to_owned();
        let held = since
            .as_deref()
            .map(|since| since.strip_prefix(&prefix).and_then(|seq| seq.parse::<usize>().ok()));
        match held {
            None => (last, json!({"cursor": records.cursor(last), "events": []})),
            Some(Some(seq)) => (
                last,
                json!({"cursor": records.cursor(last), "events": records.events[seq..]}),
            ),
            Some(None) => (last, json!({"cursor": records.cursor(last), "resync": true})),
        }
    };
    if socket.send(Message::text(first.to_string())).await.is_err() {
        return;
    }
    core.opened.send(since).unwrap();
    loop {
        tokio::select! {
            changed = signal.changed() => changed.unwrap(),
            message = socket.recv() => match message {
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return,
            },
        }
        if signal.borrow_and_update().cuts != opened_at {
            return;
        }
        let message = {
            let records = core.records();
            if records.revoked {
                Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "pairing removed".into(),
                }))
            } else {
                let events = &records.events[seq..];
                seq = records.events.len();
                Message::text(json!({"cursor": records.cursor(seq), "events": events}).to_string())
            }
        };
        if socket.send(message).await.is_err() {
            return;
        }
    }
}
