pub use std::fs;
use std::net::SocketAddr;
pub use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
pub use std::time::{Duration, Instant};

pub use crate::magpie::{Magpie, Reply, Request};
pub use crate::server::{Core, TOKEN};
pub use crate::support::Database;
pub use lina_core::store::{AgentId, Store};
pub use serde_json::{Value, json};
use sha2::{Digest, Sha256};
pub use tokio_postgres::{Client, Row, types::FromSql, types::ToSql};

#[derive(Debug)]
pub struct Frame {
    pub event: String,
    pub data: Value,
}

type P<'a> = &'a [&'a (dyn ToSql + Sync)];

pub const NO_EMBEDDINGS: &str =
    "missing: HTTP 404: the provider refused the request; its message of 13 characters is not kept";
pub const WAIT: Duration = Duration::from_secs(90);
pub const CARD: &str = "This call did not run: it needs the person's yes.";
pub const CARD_FULL: &str = "This call did not run: it needs the person's yes. A card now asks them, and their answer comes as a new message. Do not ask again, and do not try another way to the same end. End the turn now.";
pub const TURN_EVENTS: &[&str] = &[
    "talk.started",
    "run.started",
    "message.started",
    "assistant.delta",
    "assistant.completed",
    "run.completed",
    "done",
];

macro_rules! rcall {
    ($id:expr, $t:ident $a:tt) => {
        call1($id, stringify!($t), json!($a))
    };
}
macro_rules! rcalls {
    ($($id:expr => $t:ident $a:tt);+ $(;)?) => { Reply::Calls(vec![$(call($id, stringify!($t), json!($a))),+]) };
}
macro_rules! rs {
    ($($e:expr),+ $(,)?) => { vec![$($e),+] };
}
macro_rules! has {
    ($t:expr; $($s:expr),+ $(,)?) => { has($t, &[$($s),+]) };
}
macro_rules! lacks {
    ($t:expr; $($s:expr),+ $(,)?) => { lacks($t, &[$($s),+]) };
}

fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let c: Value =
            serde_norway::from_str(include_str!("../../../contracts/openapi/talk.yaml")).unwrap();
        let s =
            json!({"$ref": "#/components/schemas/AgentTalkEvent", "components": c["components"]});
        jsonschema::draft7::new(&s).unwrap()
    })
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .default_headers(crate::support::client_headers("web"))
        .build()
        .unwrap()
}

pub fn typed_with(msg: &str, images: &[String]) -> Value {
    let images = images
        .iter()
        .map(|url| json!({"type": "image", "url": url}));
    let parts: Vec<Value> = [json!({"type": "text", "text": msg})]
        .into_iter()
        .chain(images)
        .collect();
    json!({"parts": parts})
}

pub fn typed(msg: &str) -> Value {
    typed_with(msg, &[])
}

pub fn typed_after(msg: &str) -> Value {
    let mut body = typed(msg);
    body["after_this"] = json!(true);
    body
}

async fn go(b: reqwest::RequestBuilder) -> reqwest::Response {
    b.header("x-lina-token", TOKEN).send().await.unwrap()
}

pub async fn post(core: &Core, agent: &str, msg: &str) -> Vec<Frame> {
    frames(&whole(send(core, agent, msg).await).await)
}

/// A message sent as a reply to the card `item`.
pub async fn reply_to(core: &Core, item: &str, msg: &str) -> Vec<Frame> {
    let url = format!("{}/goals/items/{item}/talk", api(core));
    let r = go(client().post(url).json(&typed(msg))).await;
    assert!(r.status() == 200, "{}", r.status());
    frames(&whole(r).await)
}

pub async fn say(core: &Core, msg: &str) -> Vec<Frame> {
    post(core, "alpha", msg).await
}

pub async fn say_ok(core: &Core, msg: &str) -> Vec<Frame> {
    let f = say(core, msg).await;
    done(&f);
    f
}

pub async fn whole(mut resp: reqwest::Response) -> String {
    let mut buf = String::new();
    read(&mut resp, &mut buf, None).await;
    buf
}

pub async fn send(core: &Core, agent: &str, msg: &str) -> reqwest::Response {
    talk(core, agent, typed(msg)).await
}

pub async fn talk(core: &Core, agent: &str, req: Value) -> reqwest::Response {
    let r = go(client()
        .post(format!("{}/{agent}/talk", core.agents))
        .json(&req))
    .await;
    assert!(r.status() == 200 && r.headers()["content-type"] == "text/event-stream");
    r
}

pub async fn read(resp: &mut reqwest::Response, body: &mut String, until: Option<&str>) {
    read_within(resp, body, until, WAIT).await;
}

pub async fn read_within(
    r: &mut reqwest::Response,
    body: &mut String,
    until: Option<&str>,
    w: Duration,
) {
    let dl = Instant::now() + w;
    let aw = until.map_or_else(|| "the end of the stream".into(), |u| format!("{u:?}"));
    while until.is_none_or(|u| !body.contains(u)) && more(r, body, dl, &aw).await {}
}

pub async fn more(r: &mut reqwest::Response, body: &mut String, dl: Instant, aw: &str) -> bool {
    let Ok(c) = tokio::time::timeout_at(dl.into(), r.chunk()).await else {
        let last = body
            .rsplit("\n\n")
            .find(|b| !b.trim().is_empty() && !b.starts_with(':'));
        panic!("waited in vain for {aw}; last: {}", last.unwrap_or("none"));
    };
    let Some(c) = c.unwrap() else { return false };
    body.push_str(&String::from_utf8_lossy(&c));
    true
}

pub fn frames(body: &str) -> Vec<Frame> {
    fn field<'a>(b: &'a str, n: &str) -> &'a str {
        b.lines()
            .find_map(|l| l.strip_prefix(n))
            .unwrap_or_else(|| panic!("no {n:?} in {b:?}"))
    }
    let mut out = Vec::new();
    for b in body
        .split("\n\n")
        .filter(|b| !b.trim().is_empty() && !b.starts_with(':'))
    {
        let (event, data): (_, Value) = (
            field(b, "event: ").to_owned(),
            serde_json::from_str(field(b, "data: ")).unwrap(),
        );
        let inst = json!({"event": event, "data": data});
        if let Err(e) = validator().validate(&inst) {
            panic!("{inst} !~ AgentTalkEvent: {e}");
        }
        out.push(Frame { event, data });
    }
    assert_eq!(out[0].event, "talk.started");
    for (seq, f) in out.iter().enumerate().skip(1) {
        assert!(
            f.data["session_id"] == out[0].data["session_id"]
                && f.data["run_id"] == out[1].data["run_id"]
                && f.data["seq"] == json!(seq)
        );
    }
    out
}

pub async fn history(core: &Core, agent: &str) -> Value {
    let r = go(client().get(format!("{}/{agent}/talk", core.agents))).await;
    assert_eq!(r.status(), 200);
    r.json().await.unwrap()
}

pub async fn switch_model_from(
    core: &Core,
    address: &str,
    model: &str,
    effort: &str,
) -> reqwest::Response {
    client()
        .put(format!("{}/alpha/talk/model", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", address)
        .json(&json!({"model": model, "reasoning_effort": effort}))
        .send()
        .await
        .unwrap()
}

/// The owner moves alpha's chat to another model; the core runs with `owner_args`.
pub async fn switch_model(core: &Core, model: &str, effort: &str) -> reqwest::Response {
    switch_model_from(core, crate::server::OWNER_ADDRESS, model, effort).await
}

pub async fn hist(core: &Core) -> Value {
    history(core, "alpha").await
}

pub fn events(frames: &[Frame]) -> Vec<&str> {
    let mut evs: Vec<&str> = frames.iter().map(|f| f.event.as_str()).collect();
    evs.dedup_by(|n, p| *n == "assistant.delta" && n == p);
    evs
}

pub fn ev_s(frames: &[Frame]) -> String {
    events(frames).join(" ")
}

pub fn ev_is(frames: &[Frame], exp: &str) {
    assert_eq!(ev_s(frames), exp);
}

pub fn ev_end(frames: &[Frame], tail: &str) {
    let s = ev_s(frames);
    assert!(
        s == tail || s.ends_with(&format!(" {tail}")),
        "{s} !~ {tail}"
    );
}

pub fn done(frames: &[Frame]) {
    ev_end(frames, "done");
}

pub fn data<'a>(frames: &'a [Frame], event: &str) -> Vec<&'a Value> {
    frames
        .iter()
        .filter(|f| f.event == event)
        .map(|f| &f.data)
        .collect()
}

pub fn f0<'a>(frames: &'a [Frame], event: &str) -> &'a Value {
    data(frames, event)[0]
}

pub fn reply_text(frames: &[Frame]) -> &str {
    vs(f0(frames, "assistant.completed"), "content")
}

pub fn said(h: &Value) -> Vec<(Value, Value, Value)> {
    h["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            assert!(m["timestamp"].is_number());
            (m["id"].clone(), m["role"].clone(), m["content"].clone())
        })
        .collect()
}

pub fn has(text: &str, all: &[&str]) {
    for a in all {
        assert!(text.contains(a), "{a:?} missing from {text}");
    }
}

pub fn lacks(text: &str, none: &[&str]) {
    for n in none {
        assert!(!text.contains(n), "{n:?} leaked in {text}");
    }
}

pub fn vs<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap()
}
pub fn arr(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}
pub fn roles(msgs: &[Value]) -> Vec<&str> {
    msgs.iter().map(|m| vs(m, "role")).collect()
}
pub fn sha256(text: impl AsRef<[u8]>) -> String {
    base16ct::lower::encode_string(&Sha256::digest(text))
}

pub fn alpha(db: &Database) {
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha",
        "--specialty",
        "Keeps the calendar.",
        "--persona",
        "Alpha answers warmly.",
    ]);
}

/// A test database with its nightly batch off. That batch is the one refiner run no turn causes: its job row falls due
/// at the first 03:00 UTC after the store was migrated, so a run that crosses that hour starts it between two steps of
/// a test, and it asks the scripted model for lines of its own. A test that is about the batch turns it on with
/// `nightly.rs`'s `night`.
pub fn database(name: &str) -> Database {
    let d = crate::support::database(name);
    d.sh(&format!(
        "psql --quiet --dbname {name} --command \"UPDATE public.routines SET state = 'off', state_at = now() WHERE job = 'nightly'\""
    ));
    d
}

pub fn alpha_db(name: &str) -> Database {
    let d = database(name);
    alpha(&d);
    d
}

pub fn base() -> String {
    [
        include_str!("../../../agents/prompts/base/how-lina-works.md"),
        include_str!("../../../agents/prompts/base/talking-to-the-person.md"),
        include_str!("../../../agents/prompts/base/cards-and-questions.md"),
    ]
    .map(str::trim)
    .join("\n\n")
}

pub fn as_stored(msg: &Value) -> Value {
    let mut stored = msg.clone();
    if msg["role"] == "user" {
        let t = text_of(msg);
        let t = match t.find("\n\n[LINA app] ") {
            Some(at) if t.starts_with("Today is ") => &t[at + 2..],
            _ => &t,
        };
        stored["content"] = json!(t);
    }
    stored
}

pub async fn turns(db: &Database) -> Vec<String> {
    db_col(db, "SELECT state FROM talk.turns").await
}

/// Cargo's scratch folder, canonical: the core reports the paths it resolved (`/private/tmp/...` on
/// macOS, where `/tmp` is a symlink), so the tests must expect those.
pub fn tmp() -> PathBuf {
    fs::canonicalize(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

pub fn workdir(db: &Database, name: &str) -> PathBuf {
    let dir = tmp().join(name);
    fs::create_dir_all(&dir).unwrap();
    db.lina_core(&["agent", "set", "alpha", "--workdir", dir.to_str().unwrap()]);
    dir
}

pub fn folders(db: &Database, name: &str) -> (PathBuf, PathBuf) {
    let t = tmp();
    let home = t.join(format!("{name}_home"));
    let _ = (fs::remove_dir_all(t.join(name)), fs::remove_dir_all(&home));
    fs::create_dir_all(&home).unwrap();
    let wd = workdir(db, name);
    assert!(
        Command::new("git")
            .current_dir(&wd)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    (wd, home)
}

pub async fn owner(db: &Database) -> Client {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
}

pub async fn hold(own: &Client, when: &str) {
    let sql = format!(
        "CREATE FUNCTION memory.hold() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF {when} THEN PERFORM pg_advisory_xact_lock(1089); END IF; RETURN NEW; END $$; CREATE TRIGGER hold BEFORE INSERT ON talk.messages FOR EACH ROW EXECUTE FUNCTION memory.hold(); SELECT pg_advisory_lock(1089);"
    );
    own.batch_execute(&sql).await.unwrap();
}

pub async fn held(own: &Client) {
    let q = "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted)";
    until("held lock", || async {
        own.query_one(q, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
            .then_some(())
    })
    .await;
}

pub async fn states(db: &Database) -> Vec<(String, String)> {
    q2(
        db,
        "SELECT call_id, state FROM talk.tool_calls ORDER BY call_id",
        &[],
    )
    .await
}

pub fn results(body: &Value) -> Vec<(String, String)> {
    arr(&body["messages"])
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| (vs(m, "tool_call_id").into(), vs(m, "content").into()))
        .collect()
}

pub fn res_ids(body: &Value) -> Vec<String> {
    results(body).into_iter().map(|(c, _)| c).collect()
}
pub fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
}
pub fn raw_call(id: &str, name: &str, arguments: &str) -> (String, String, String) {
    (id.to_owned(), name.to_owned(), arguments.to_owned())
}

pub async fn stop(core: &Core, agent: &str, token: Option<&str>) -> reqwest::Response {
    let mut r = client().post(format!("{}/{agent}/talk/stop", core.agents));
    if let Some(t) = token {
        r = r.header("x-lina-token", t);
    }
    r.send().await.unwrap()
}

pub type Stored = (String, String, Option<i32>, Option<String>);

pub async fn stored(db: &Database) -> (Vec<String>, Vec<Stored>) {
    let q1 = "SELECT state FROM talk.turns ORDER BY seq";
    let q2 = "SELECT role, content, jsonb_array_length(tool_calls), tool_call_id FROM talk.messages JOIN talk.turns USING (turn_id) ORDER BY seq, message_id";
    store(db)
        .await
        .scoped(&AgentId::new("alpha"), async |tx| {
            let ts = tx.query(q1, &[]).await?.iter().map(|r| r.get(0)).collect();
            let ms = tx
                .query(q2, &[])
                .await?
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
                .collect();
            Ok((ts, ms))
        })
        .await
        .unwrap()
}

pub fn log(name: &str) -> PathBuf {
    let p = tmp().join(format!("{name}.log"));
    fs::write(&p, "").unwrap();
    p
}

pub async fn pid(p: &Path) -> String {
    until(&format!("pid in {}", p.display()), || async {
        fs::read_to_string(p)
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("pid "))
            .map(str::to_owned)
    })
    .await
}

pub async fn gone(pid: &str) {
    let dl = Instant::now() + Duration::from_secs(30);
    while Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(Instant::now() < dl, "process {pid} still runs");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub fn text_of(msg: &Value) -> String {
    match &msg["content"] {
        Value::String(t) => t.clone(),
        parts => parts
            .as_array()
            .unwrap_or_else(|| panic!("{msg} has no text"))
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect(),
    }
}

pub fn heard(msg: &Value, content: &Value) -> String {
    assert!(msg["role"] == "user", "{msg}");
    let t = text_of(msg);
    let n = t
        .strip_suffix(content.as_str().unwrap())
        .unwrap_or_else(|| panic!("{t:?} !~ {content}"));
    assert!(
        n.is_empty() || (n.starts_with("Today is ") && n.ends_with("\n\n")),
        "{t:?}"
    );
    n.trim_end_matches('\n').to_owned()
}

/// The ledger's usage of a reply that reported its prompt and output tokens and no cache counts: those are missing,
/// not zero.
pub fn counted(p: u64, c: u64) -> Value {
    json!({"prompt_tokens": p, "completion_tokens": c, "total_tokens": p + c, "missing_tokens": ["cache_read", "cache_write"]})
}
pub fn usage(p: u64, c: u64) -> Value {
    json!({"prompt_tokens": p, "completion_tokens": c, "total_tokens": p + c})
}

pub struct Failed {
    pub id: String,
    pub text: String,
    pub history: Value,
}

pub async fn failed(
    db: &Database,
    core: &Core,
    frames: &[Frame],
    error: &Value,
    secrets: &[&str],
) -> Failed {
    let mut told = f0(frames, "error").clone();
    let env = told.as_object_mut().unwrap();
    for field in ["session_id", "run_id", "seq", "ts"] {
        assert!(env.remove(field).is_some(), "no {field}");
    }
    assert!(told == *error);
    let row = db_row(
        db,
        "SELECT turn_id::text, state, error, cause FROM talk.turns",
    )
    .await;
    let (state, text, cause): (&str, String, &str) = (row.get(1), row.get(2), row.get(3));
    assert!(state == "failed" && cause == vs(error, "cause") && !text.is_empty());
    let h = hist(core).await;
    let msg = h["messages"][0].clone();
    assert!(
        msg["role"] == "user" && msg["cause"] == error["cause"],
        "{h}"
    );
    let streamed: String = frames
        .iter()
        .map(|f| format!("{} {}\n", f.event, f.data))
        .collect();
    for s in secrets.iter().copied().chain([text.as_str()]) {
        lacks(&streamed, &[s]);
        lacks(&h.to_string(), &[s]);
    }
    Failed {
        id: row.get(0),
        text,
        history: msg,
    }
}

pub fn scratch(name: &str) -> PathBuf {
    let dir = tmp().join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn home(name: &str) -> PathBuf {
    let h = scratch(&format!("{name}-home"));
    fs::write(h.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    h
}

pub fn core_at(db: &Database, m: &Magpie, home: &Path) -> Core {
    Core::start_with(db, m, &[("LINA_HOME", home.to_str().unwrap())])
}

pub fn in_scratch(home: &Path, name: &str) -> Option<PathBuf> {
    Some(
        fs::read_dir(home.join("scratch"))
            .ok()?
            .next()?
            .unwrap()
            .path()
            .join(name),
    )
}

pub fn api(core: &Core) -> String {
    core.agents.strip_suffix("/agents").unwrap().to_owned()
}

pub async fn written(home: &Path, name: &str) -> PathBuf {
    until(&format!("{name} in scratch"), || async {
        in_scratch(home, name).filter(|f| f.exists())
    })
    .await
}
pub fn runs(log: &Path) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|l| *l == "run")
        .count()
}
pub fn requests(m: &Magpie) -> Vec<Vec<Value>> {
    m.requests()
        .iter()
        .map(|r| arr(&r.body["messages"]).to_vec())
        .collect()
}
pub fn last_body(m: &Magpie) -> Value {
    m.requests().last().unwrap().body.clone()
}
pub fn says(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}
pub fn call1(id: &str, name: &str, args: Value) -> Reply {
    Reply::Calls(vec![(id.into(), name.into(), args)])
}
pub fn calls(items: &[(&str, &str, Value)]) -> Reply {
    Reply::Calls(
        items
            .iter()
            .map(|(i, n, a)| ((*i).into(), (*n).into(), a.clone()))
            .collect(),
    )
}
pub fn bash(id: &str, cmd: &str) -> Reply {
    call1(id, "bash", json!({"command": cmd}))
}
pub fn too_long_reply() -> Reply {
    Reply::Status(400, r#"{"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}"#.into())
}
/// Answers the extract refiner's request for a read source with no facts, so it takes no reply of a turn.
pub fn source_facts(req: &Request) -> Option<Reply> {
    let session = req.headers.get("session-id")?;
    session.strip_prefix("source:")?.parse::<i64>().ok()?;
    Some(says(r#"{"facts":[]}"#))
}
pub fn scripted_turns(replies: Vec<Reply>) -> Magpie {
    Magpie::start_with_background(replies, source_facts)
}

pub fn run(db: &Database, replies: Vec<Reply>) -> (Magpie, Core) {
    let m = scripted_turns(replies);
    let core = Core::start(db, &m);
    (m, core)
}
pub fn start_alpha(db: &str, replies: Vec<Reply>) -> (Database, Magpie, Core) {
    let d = alpha_db(db);
    let (m, c) = run(&d, replies);
    (d, m, c)
}
pub async fn ask(db: &str, replies: Vec<Reply>, msg: &str) -> (Database, Magpie, Core, Vec<Frame>) {
    let (d, m, c) = start_alpha(db, replies);
    let f = say(&c, msg).await;
    (d, m, c, f)
}
pub async fn ask_ok(
    db: &str,
    replies: Vec<Reply>,
    msg: &str,
) -> (Database, Magpie, Core, Vec<Frame>) {
    let (d, m, c, f) = ask(db, replies, msg).await;
    done(&f);
    (d, m, c, f)
}

pub async fn ask_wd(
    db: &str,
    files: &[(&str, &str)],
    rs: Vec<Reply>,
    msg: &str,
) -> (Database, PathBuf, Magpie, Core, Vec<Frame>) {
    let d = alpha_db(db);
    let wd = workdir(&d, db);
    for (p, c) in files {
        fs::write(wd.join(p), c).unwrap();
    }
    let (m, c) = run(&d, rs);
    let f = say(&c, msg).await;
    (d, wd, m, c, f)
}

pub fn start_agents(db: &str, names: &[&str], replies: Vec<Reply>) -> (Database, Magpie, Core) {
    let database = database(db);
    for a in names {
        database.lina_core(&["agent", "set", a, "--model", "test-model"]);
    }
    let (m, core) = run(&database, replies);
    (database, m, core)
}

pub fn core_with_vault(
    db: &str,
    vault_json: Value,
    replies: Vec<Reply>,
    args: &[&str],
) -> (Database, Magpie, Core) {
    let database = alpha_db(db);
    let h = scratch(&format!("{db}-vault"));
    let vault = h.join("vault.json");
    fs::write(&vault, vault_json.to_string()).unwrap();
    let m = Magpie::start(replies);
    let env = [
        ("LINA_HOME", h.to_str().unwrap()),
        ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
    ];
    let core = Core::launch(&database, &m, &env, args);
    (database, m, core)
}

pub fn write_skill(folder: &Path, fm: &str, body: &str) {
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join("SKILL.md"), format!("---\n{fm}\n---\n{body}")).unwrap();
}

pub fn result(m: &Magpie, id: &str) -> String {
    let sent = m.requests();
    results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(c, _)| c == id)
        .unwrap_or_else(|| panic!("no result for {id}"))
        .1
}

pub fn parsed(m: &Magpie, id: &str) -> Value {
    serde_json::from_str(&result(m, id)).unwrap()
}
pub fn result_of(body: &Value, id: &str) -> Value {
    serde_json::from_str(
        &results(body)
            .into_iter()
            .find(|(c, _)| c == id)
            .unwrap_or_else(|| panic!("no result for {id}"))
            .1,
    )
    .unwrap()
}
pub fn results_parsed(body: &Value) -> Vec<(String, Value)> {
    results(body)
        .into_iter()
        .map(|(c, s)| (c, serde_json::from_str(&s).unwrap()))
        .collect()
}
pub fn printed(m: &Magpie, id: &str) -> String {
    result(m, id).lines().next().unwrap_or_default().to_owned()
}
pub fn sys(r: &Request) -> &str {
    vs(&r.body["messages"][0], "content")
}
/// The first words of the block the engine puts after the turn's prompt for a subagent (agent-runtime/lina/subagent-block.md).
pub const SUBAGENT: &str = "You are a subagent. The session whose instructions are above";
/// Whether the request is a subagent's: the turn's own prompt is in both, the subagent block only in a subagent's.
pub fn subagent(r: &Request) -> bool {
    r.body["messages"].as_array().is_some_and(|ms| {
        ms.iter().any(|m| {
            m["role"] == "system" && m["content"].as_str().is_some_and(|c| c.contains(SUBAGENT))
        })
    })
}
pub fn tool<'a>(body: &'a Value, name: &str) -> &'a Value {
    &arr(&body["tools"])
        .iter()
        .find(|t| t["function"]["name"] == name)
        .unwrap()["function"]
}
pub fn tool_desc<'a>(body: &'a Value, name: &str) -> &'a str {
    vs(tool(body, name), "description")
}
pub fn tool_names(body: &Value) -> Vec<&str> {
    arr(&body["tools"])
        .iter()
        .map(|t| vs(&t["function"], "name"))
        .collect()
}
pub fn carded(m: &Magpie, id: &str) {
    let w = parsed(m, id);
    assert!(w["asked"].is_string(), "{w}");
}

pub async fn get_json(core: &Core, path: &str) -> Value {
    let r = go(client().get(format!("{}{path}", api(core)))).await;
    assert!(r.status() == 200, "{path}");
    r.json().await.unwrap()
}

pub async fn post_json(core: &Core, path: &str, body: &Value) -> (u16, Value) {
    let r = go(client().post(format!("{}{path}", api(core))).json(body)).await;
    let st = r.status().as_u16();
    let text = r.text().await.unwrap();
    let val = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    };
    (st, val)
}

pub async fn on_person(core: &Core) -> Vec<Value> {
    arr(&get_json(core, "/goals/items?on_person=true").await["items"]).to_vec()
}
pub async fn store(db: &Database) -> Store {
    Store::connect(&db.app_dsn(), 1).await.unwrap()
}
pub async fn db_batch(db: &Database, sql: &str) {
    owner(db).await.batch_execute(sql).await.unwrap();
}
pub async fn db_exec(db: &Database, sql: &str, p: P<'_>) -> u64 {
    owner(db).await.execute(sql, p).await.unwrap()
}
pub async fn qrow(db: &Database, sql: &str, p: P<'_>) -> Row {
    owner(db).await.query_one(sql, p).await.unwrap()
}
pub async fn qrows(db: &Database, sql: &str, p: P<'_>) -> Vec<Row> {
    owner(db).await.query(sql, p).await.unwrap()
}
pub async fn q1<T: for<'a> FromSql<'a>>(db: &Database, sql: &str, p: P<'_>) -> T {
    qrow(db, sql, p).await.get(0)
}
pub async fn q2<A: for<'a> FromSql<'a>, B: for<'a> FromSql<'a>>(
    db: &Database,
    sql: &str,
    p: P<'_>,
) -> Vec<(A, B)> {
    qrows(db, sql, p)
        .await
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}
pub async fn db_row(db: &Database, sql: &str) -> Row {
    qrow(db, sql, &[]).await
}
pub async fn db_rows(db: &Database, sql: &str) -> Vec<Row> {
    qrows(db, sql, &[]).await
}
pub async fn db_one<T: for<'a> FromSql<'a>>(db: &Database, sql: &str) -> T {
    q1(db, sql, &[]).await
}
pub async fn db_cnt(db: &Database, from: &str) -> i64 {
    db_one(db, &format!("SELECT count(*) FROM {from}")).await
}
pub async fn db_col<T: for<'a> FromSql<'a>>(db: &Database, sql: &str) -> Vec<T> {
    db_rows(db, sql).await.iter().map(|r| r.get(0)).collect()
}

/// The `input` of every message row that kept one, oldest first: the client that sent it and its parts (lina#646).
pub async fn kept_input(db: &Database) -> Vec<Value> {
    db_col(db, "SELECT native->'input' FROM talk.messages WHERE native->'input' IS NOT NULL ORDER BY message_id").await
}

pub async fn until<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let dl = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = check().await {
            return v;
        }
        assert!(Instant::now() < dl, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn settled(db: &Database, m: &Magpie, reqs: usize) {
    until("the turn to settle", || async {
        (m.requests().len() >= reqs
            && !turns(db)
                .await
                .iter()
                .any(|s| s == "queued" || s == "running"))
        .then_some(())
    })
    .await;
}

pub async fn until_requests(m: &Magpie, count: usize) -> Vec<Request> {
    until(&format!("{count} requests"), || async {
        let s = m.requests();
        (s.len() >= count).then_some(s)
    })
    .await
}

pub async fn open_todo_why(
    db: &Database,
    agent: &str,
    what: &str,
    why: &str,
    once_key: Option<&str>,
    options: &[String],
) -> uuid::Uuid {
    let keeper = AgentId::new(agent);
    store(db)
        .await
        .scoped(&keeper, async |tx| {
            let new = lina_core::goals::NewTodo {
                goal: None,
                task: None,
                what,
                why,
                recommend: "",
                material: "",
                once_key,
                options,
                due: None,
                judgement: false,
                held: false,
                opened_by: lina_core::goals::OpenedBy::Agent,
            };
            lina_core::goals::todo_open(tx, &keeper, new).await
        })
        .await
        .unwrap()
        .unwrap()
        .0
}

pub async fn open_todo(
    db: &Database,
    agent: &str,
    what: &str,
    once_key: Option<&str>,
    options: &[String],
) -> uuid::Uuid {
    open_todo_why(db, agent, what, "", once_key, options).await
}

pub fn url() -> String {
    format!(
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAMgAAADICAAAAACIM/FCAAAAPUlEQVR42u3BAQ0AAADCoPdPbQ8HFAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA8GadCAAB3hpU3AAAAABJRU5ErkJgggAA{}",
        "A".repeat(2000)
    )
}
pub fn images(req: &[Value]) -> Vec<&str> {
    req.iter()
        .filter_map(|m| m["content"].as_array())
        .flatten()
        .filter_map(|p| p["image_url"]["url"].as_str())
        .collect()
}
pub fn str_in(reqs: &[Request], id: &str) -> String {
    reqs.iter()
        .find_map(|r| {
            results(&r.body)
                .into_iter()
                .find(|(c, _)| c == id)
                .map(|(_, s)| s)
        })
        .unwrap_or_else(|| panic!("no result for {id}"))
}
pub fn res_in(reqs: &[Request], id: &str) -> Value {
    serde_json::from_str(&str_in(reqs, id)).unwrap()
}
pub fn last_said(req: &Request) -> String {
    text_of(
        arr(&req.body["messages"])
            .iter()
            .rfind(|m| m["role"] == "user")
            .unwrap(),
    )
}
pub async fn item_json(core: &Core, id: &str) -> Value {
    get_json(core, &format!("/goals/items/{id}")).await
}
pub async fn answer_card(core: &Core, id: &str, body: Value) -> (u16, Value) {
    post_json(core, &format!("/goals/items/{id}/answer"), &body).await
}
pub async fn ans_ok(core: &Core, id: &str, body: Value) -> Value {
    let (st, res) = answer_card(core, id, body).await;
    assert!(st == 200);
    res
}
pub async fn answer_one(core: &Core, body: Value) -> (u16, Value) {
    let items = on_person(core).await;
    assert!(items.len() == 1, "{items:?}");
    answer_card(core, vs(&items[0], "id"), body).await
}

pub async fn ended_turns(db: &Database, count: usize) -> Vec<String> {
    until(&format!("{count} ended turns"), || async {
        let (ts, _) = stored(db).await;
        (ts.len() >= count
            && ts
                .iter()
                .all(|s| matches!(s.as_str(), "complete" | "failed" | "interrupted")))
        .then_some(ts)
    })
    .await
}

pub async fn serve(app: axum::Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l, app).await.unwrap();
    });
    a
}

pub async fn serve_text(path: &'static str, ok_body: &'static str) -> SocketAddr {
    serve(axum::Router::new().route(path, axum::routing::get(move || async move { ok_body }))).await
}
