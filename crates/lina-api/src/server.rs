// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The app API over HTTP on a loopback address. `contracts/openapi/` is the
//! source for every route and field here.

use std::collections::HashMap;
use std::io::{self, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lina_talk::sdk::STARTED_EVENT;

use crate::backend::{Channels, Fault, JobEnd, RuntimeBackend, StoreBackend, Uuid};
use crate::digest::{sha256, unhex};
use crate::engine::{Accepted, Config, Core, End, Engine, Phase, Refusal, now};
use crate::http::{self, Request};
use crate::ids::random_token;
use crate::json::Json;
use crate::mask::{Pieces, Secrets};
use crate::nodes::{Claim, Poll, stale};
use crate::views::ItemFilter;
use crate::ws::{self, Frame};

const CONNECTIONS: usize = 64;
const TICKET_LIFE: Duration = Duration::from_secs(60);
/// An idle event stream gets an empty batch this often.
const IDLE: Duration = Duration::from_secs(3);
/// Changes close together go out in one batch.
const GAP: Duration = Duration::from_millis(50);
const TEXT_LIMIT: usize = 4000;
/// A Telegram message carries its text twice and what it replies to. A node's result has
/// up to 128 KiB, and escaping can make each byte six.
const LARGE_BODY: usize = 1024 * 1024;

struct Shared {
    engine: Engine,
    token: String,
    tickets: Mutex<HashMap<String, Instant>>,
    connections: AtomicUsize,
    closing: AtomicBool,
}

/// A running core. Dropping it ends the reply that runs and closes the port.
pub struct Server {
    addr: SocketAddr,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl Server {
    /// Binds first and starts up behind the open port, so liveness and readiness
    /// can be told apart. A client gets in only with `token`.
    pub fn start(
        listen: impl ToSocketAddrs,
        token: String,
        mut config: Config,
        store: Box<dyn StoreBackend>,
        channels: Channels,
        runtime: Box<dyn RuntimeBackend>,
    ) -> io::Result<Self> {
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
        if token.is_empty() || config.nodes.iter().any(|node| node.token.is_empty()) {
            return Err(invalid("a token is required"));
        }
        if config.node_lease.is_zero() {
            return Err(invalid("a node needs a lease"));
        }
        let addrs: Vec<_> = listen.to_socket_addrs()?.collect();
        if addrs.is_empty() || !addrs.iter().all(|addr| addr.ip().is_loopback()) {
            return Err(invalid(
                "plain HTTP carries the token, so only a loopback address is served",
            ));
        }
        let tokens = config.nodes.iter().map(|node| node.token.clone());
        let tokens: Vec<_> = tokens.chain([token.clone()]).collect();
        config.secrets = std::mem::take(&mut config.secrets).and(tokens);
        let listener = TcpListener::bind(addrs.as_slice())?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            engine: Engine::new(config, store, channels, runtime)?,
            token,
            tickets: Mutex::default(),
            connections: AtomicUsize::new(0),
            closing: AtomicBool::new(false),
        });
        let accept = {
            let shared = shared.clone();
            thread::spawn(move || accept(&listener, &shared))
        };
        let run = {
            let shared = shared.clone();
            thread::spawn(move || shared.engine.run())
        };
        let review = {
            let shared = shared.clone();
            thread::spawn(move || shared.engine.review())
        };
        Ok(Self {
            addr,
            shared,
            threads: vec![accept, run, review],
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Withdraws a message of the owner: its text, the reply and what it asked to send leave the
    /// journal, the runtime and the memory of this process. That something was sent stays.
    pub fn withdraw(&self, request: Uuid) -> Result<(), Fault> {
        self.shared.engine.withdraw(request)
    }

    /// Serves until the process ends.
    pub fn wait(mut self) {
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        self.shared.engine.close();
        // The accept loop notices the end on its next connection.
        let _ = TcpStream::connect(self.addr);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.closing.load(Ordering::SeqCst) {
            return;
        }
        let Ok(mut stream) = stream else {
            // Out of file descriptors, for example. Do not spin on it.
            thread::sleep(GAP);
            continue;
        };
        if http::prepare(&stream).is_err() {
            continue;
        }
        if shared.connections.fetch_add(1, Ordering::SeqCst) >= CONNECTIONS {
            shared.connections.fetch_sub(1, Ordering::SeqCst);
            let busy = Refusal::new(503, "transient", "too many connections");
            let _ = http::refuse(&mut stream, &busy);
            continue;
        }
        let guard = Connection(shared.clone());
        // A failed spawn drops the closure, and the guard with it.
        let _ = thread::Builder::new().spawn(move || serve(&guard.0, stream));
    }
}

struct Connection(Arc<Shared>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a route leaves to send. A stream has written everything itself.
enum Answer {
    Json(Json),
    Empty,
    Streamed,
}

fn serve(shared: &Shared, stream: TcpStream) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let Some(request) = Request::read(&mut reader) else {
        return;
    };
    let secrets = &shared.engine.secrets;
    // A node gets its brief and its claim as they are. Everyone else reads masked text.
    let is_node = matches!(&request, Ok(request) if request.path.starts_with(&["api", "lina", "node"].map(String::from)));
    let result = request.and_then(|request| route(shared, &request, &mut reader, &mut out));
    // The peer may be gone. What it asked for is recorded either way.
    let _ = match result {
        Ok(Answer::Json(body)) if is_node => http::respond(&mut out, 200, Some(&body)),
        Ok(Answer::Json(body)) => http::respond(&mut out, 200, Some(&secrets.mask_json(body))),
        Ok(Answer::Empty) => http::respond(&mut out, 204, None),
        Ok(Answer::Streamed) => Ok(()),
        Err(mut refusal) => {
            refusal.message = secrets.mask(&refusal.message);
            http::refuse(&mut out, &refusal)
        }
    };
    http::finish(out);
}

fn same(given: &str, token: &str) -> bool {
    given.len() == token.len()
        && given
            .bytes()
            .zip(token.bytes())
            .fold(0, |diff, (a, b)| diff | (a ^ b))
            == 0
}

fn route(
    shared: &Shared,
    request: &Request,
    reader: &mut BufReader<TcpStream>,
    out: &mut TcpStream,
) -> Result<Answer, Refusal> {
    let path: Vec<&str> = request.path.iter().map(String::as_str).collect();
    if let ["health", probe] = path[..] {
        request.expect("GET")?;
        return match probe {
            // Answers without the core's lock, which a slow store can hold.
            "live" => Ok(Answer::Json(Json::object([("live", true.into())]))),
            "ready" => {
                shared.engine.core().ready()?;
                Ok(Answer::Json(Json::object([("ready", true.into())])))
            }
            _ => Err(not_found()),
        };
    }
    let ["api", "lina", path @ ..] = &path[..] else {
        return Err(not_found());
    };
    if let ["node", path @ ..] = path {
        return node(shared, request, path, reader);
    }
    let admitted = request
        .header("x-lina-token")
        .is_some_and(|given| same(given, &shared.token))
        || (path == ["events"]
            && request
                .query("ticket")
                .is_some_and(|ticket| redeem(shared, ticket)));
    if !admitted {
        return Err(Refusal::new(
            401,
            "unauthorized",
            "a valid token is required",
        ));
    }
    shared.engine.core().ready()?;
    match path {
        ["events", "ticket"] => {
            request.expect("POST")?;
            issue(shared).map(Answer::Json)
        }
        ["events"] => {
            request.expect("GET")?;
            events(shared, request, reader, out)
        }
        ["agents", agent, "talk", rest @ ..] => {
            if *agent != shared.engine.core().config.agent.as_str() {
                return Err(Refusal::new(404, "unknown_agent", "no such agent"));
            }
            talk(shared, request, rest, reader, out)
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
        ["goals", "items", item, "answer"] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader)?;
            answer(shared, item_id(item)?, &body).map(Answer::Json)
        }
        ["channels", path @ ..] => {
            let body = |limit| request.bytes(reader, limit);
            let answer = shared.engine.messengers.answer(request, path, body);
            answer.ok_or_else(not_found)?.map(Answer::Json)
        }
        ["telegram", path @ ..] => {
            let take = match path {
                ["inbound"] => Engine::telegram_inbound,
                ["outbox", "claim"] => Engine::telegram_claim,
                ["outbox", "receipt"] => Engine::telegram_receipt,
                _ => return Err(not_found()),
            };
            request.expect("POST")?;
            if request.header("x-lina-client") != Some("telegram") {
                return Err(Refusal::new(
                    400,
                    "invalid_client",
                    "only the Telegram bridge uses this route",
                ));
            }
            let body = json(&request.text(reader, LARGE_BODY)?)?;
            take(&shared.engine, &body).map(Answer::Json)
        }
        _ => Err(not_found()),
    }
}

fn json(text: &str) -> Result<Json, Refusal> {
    Json::parse(text).ok_or_else(|| Refusal::new(400, "invalid_request", "the body is not JSON"))
}

/// The routes of a joined node. Its token names it.
fn node(
    shared: &Shared,
    request: &Request,
    path: &[&str],
    reader: &mut BufReader<TcpStream>,
) -> Result<Answer, Refusal> {
    let engine = &shared.engine;
    let given = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default();
    let node = {
        let core = engine.core();
        let mut nodes = core.config.nodes.iter();
        nodes
            .find(|node| same(given, &node.token))
            .map(|node| node.id.clone())
    }
    .ok_or_else(|| Refusal::new(401, "unauthorized", "a valid node token is required"))?;
    engine.core().ready()?;
    if !matches!(path, ["poll" | "wait" | "result"] | ["runs", _, "end"]) {
        return Err(not_found());
    }
    request.expect("POST")?;
    let text = request.text(reader, LARGE_BODY)?;
    let body = json(&text)?;
    let invalid = |message: &str| Refusal::new(422, "invalid_node_body", message);
    let uuid = |body: &Json, name: &str| {
        body.text_at(&[name])
            .and_then(Uuid::parse)
            .ok_or_else(|| invalid(&format!("{name} is not a UUID")))
    };
    let end = |finished| {
        let exit_code = match body.get("exit_code") {
            Some(Json::Int(code)) => Some(*code),
            Some(Json::Null) => None,
            _ => return Err(invalid("exit_code is a number or null")),
        };
        let result = match body.get("result") {
            Some(Json::Text(text)) => Some(text.clone()),
            Some(Json::Null) => None,
            _ => return Err(invalid("result is text or null")),
        };
        Ok(JobEnd {
            digest: sha256(text.as_bytes()),
            finished: finished && exit_code == Some(0) && result.is_some(),
            exit_code,
            result,
        })
    };
    match path {
        ["poll"] => {
            let Json::Object(fields) = &body else {
                return Err(invalid("an object is required"));
            };
            let answer = match &fields[..] {
                [(name, held)] if name == "start" => {
                    let setup = held.text_at(&["observed", "setup"]);
                    engine.node_start(&node, uuid(held, "run")?, uuid(held, "claim")?, setup)?
                }
                [(name, held), ..] if name == "release" || name == "disk_refused" => {
                    engine.node_release(&node, uuid(held, "run")?, uuid(held, "claim")?)?
                }
                _ => {
                    let (Some(Json::List(tools)), Some(Json::List(claims))) =
                        (body.get("tools"), body.get("claims"))
                    else {
                        return Err(invalid("a poll has tools and claims"));
                    };
                    let poll = Poll {
                        current: body.text_at(&["build"]) == Some(env!("CARGO_PKG_VERSION")),
                        room: matches!(body.get("room"), Some(Json::Int(1..))),
                        waits: body.get("accepts_wait") == Some(&Json::Bool(true)),
                        tools: tools
                            .iter()
                            .filter_map(Json::text)
                            .map(str::to_owned)
                            .collect(),
                        claims: claims
                            .iter()
                            .map(|held| Ok((uuid(held, "run")?, uuid(held, "claim")?)))
                            .collect::<Result<_, Refusal>>()?,
                    };
                    engine.node_poll(&node, poll)?
                }
            };
            Ok(Answer::Json(answer))
        }
        ["wait"] => {
            let epoch = body.text().and_then(Uuid::parse);
            let epoch = epoch.ok_or_else(|| invalid("an epoch is a UUID"))?;
            engine.node_wait(&node, epoch).map(Answer::Json)
        }
        ["runs", run, "end"] => {
            let run = Uuid::parse(run).ok_or_else(stale)?;
            let claim = uuid(&body, "claim")?;
            if request
                .header("x-lina-claim")
                .is_some_and(|header| Uuid::parse(header) != Some(claim))
            {
                return Err(invalid("the header names another claim"));
            }
            let end = end(body.text_at(&["cause"]) == Some("exit"))?;
            engine.node_end(run, &Claim::new(&node, claim), end)?;
            Ok(Answer::Empty)
        }
        // For `lina-node --result`, which shows the hash of its claim and not the claim.
        _ => {
            let hash = body.text_at(&["claim_hash"]).and_then(unhex);
            let hash = hash.ok_or_else(|| invalid("claim_hash is not a SHA-256"))?;
            if body.text_at(&["node"]) != Some(&node) {
                return Err(stale());
            }
            let claim = Claim::hashed(&node, hash);
            engine.node_end(uuid(&body, "run")?, &claim, end(true)?)?;
            Ok(Answer::Empty)
        }
    }
}

fn not_found() -> Refusal {
    Refusal::new(404, "not_found", "no such route in this core")
}

fn unknown_item() -> Refusal {
    Refusal::new(404, "unknown_item", "no such item")
}

fn item_id(text: &str) -> Result<Uuid, Refusal> {
    Uuid::parse(text).ok_or_else(unknown_item)
}

fn client(request: &Request) -> Result<(), Refusal> {
    const KNOWN: [&str; 6] = [
        "web", "desktop", "mobile", "glasses", "telegram", "terminal",
    ];
    match request.header("x-lina-client") {
        Some(name) if KNOWN.contains(&name) => Ok(()),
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
            let body = request.body(reader)?;
            let (id, text) = message(&body, &["id", "parts", "after_this"])?;
            let id = match id {
                Some(id) => id,
                None => Uuid::random()
                    .map_err(|error| Refusal::new(503, "transient", error.to_string()))?,
            };
            let accepted = engine.ask(id, &text, None, None)?;
            stream(engine, &accepted, out);
            Ok(Answer::Streamed)
        }
        ["messages", old, "correct"] => {
            request.expect("POST")?;
            client(request)?;
            let body = request.body(reader)?;
            let (id, text) = message(&body, &["id", "parts"])?;
            let id = id.ok_or_else(|| invalid_talk("a correction needs an id"))?;
            let accepted = engine.ask(id, &text, Some(old), None)?;
            stream(engine, &accepted, out);
            Ok(Answer::Streamed)
        }
        ["stop"] => {
            request.expect("POST")?;
            engine.stop(request.query("message_id"))?;
            Ok(Answer::Empty)
        }
        _ => Err(not_found()),
    }
}

fn number(text: &str, most: usize) -> Result<usize, Refusal> {
    text.parse()
        .ok()
        .filter(|number| (1..=most).contains(number))
        .ok_or_else(|| Refusal::new(400, "invalid_query", "a number is out of range"))
}

fn invalid_talk(message: impl Into<String>) -> Refusal {
    Refusal::new(400, "invalid_talk_body", message)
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
    if !matches!(body.get("after_this"), None | Some(Json::Bool(false))) {
        return Err(invalid_talk("after_this is not supported yet"));
    }
    let id = body
        .get("id")
        .map(|id| {
            id.text()
                .and_then(Uuid::parse)
                .ok_or_else(|| invalid_talk("id is not a UUID"))
        })
        .transpose()?;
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
    Ok((id, text))
}

fn answer(shared: &Shared, item: Uuid, body: &Json) -> Result<Json, Refusal> {
    let bad = |code, message: &str| Refusal::new(400, code, message);
    let Json::Object(fields) = body else {
        return Err(bad("invalid_answer", "an object is required"));
    };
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
        && seen.text() != Some(&shared.engine.secrets.mask(target))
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
    secrets: &'a Secrets,
    run: String,
    session: String,
    seq: i64,
}

impl Frames<'_> {
    fn send(&mut self, event: &str, data: Json) -> io::Result<()> {
        let data = self.secrets.mask_json(data);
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
    let text = core.turns[accepted.turn].text.clone();
    drop(core);
    let mut started = Json::object([
        ("agent", agent.into()),
        ("session_id", session.as_str().into()),
        ("message_id", message.as_str().into()),
    ]);
    if accepted.duplicate {
        started = started.with("delivery", "duplicate");
    } else if accepted.queued {
        started = started.with("delivery", "queued");
    }
    let mut frames = Frames {
        out,
        secrets: &engine.secrets,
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
    let (mut running, mut seen) = (false, 0);
    let mut pieces = Pieces::default();
    loop {
        let progress = engine.progress(accepted.turn, running, seen);
        if progress.started && !running {
            running = true;
            let user = Json::object([("role", "user".into()), ("content", text.as_str().into())]);
            frames.run_event("run.started", &[("user_message", user)])?;
            let assistant =
                Json::object([("id", reply.as_str().into()), ("role", "assistant".into())]);
            frames.run_event("message.started", &[("message", assistant)])?;
        }
        seen += progress.deltas.len();
        let ready = progress
            .deltas
            .iter()
            .filter_map(|delta| pieces.push(&engine.secrets, delta));
        let mut ready: Vec<_> = ready.collect();
        if progress.end.is_some() {
            ready.extend(pieces.end(&engine.secrets));
        }
        for delta in ready {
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

fn redeem(shared: &Shared, ticket: &str) -> bool {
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
