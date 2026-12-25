use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, iter, process};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Days, NaiveDate, Timelike as _, Utc};
use chrono_tz::Tz;
use lina_core::goals::{
    self, Check, EndedBy, Filter, GoalId, HoldSet, NewRun, NewTask, NewTodo, OpenedBy, Reading,
    RunId, Same, StartedBy, TaskId, TaskKind, TaskNeeds, TodoId, show_held,
};
use lina_core::nodes::{self, MachineId};
use lina_core::outgoing;
use lina_core::permissions;
use lina_core::permissions::secrets::{self, Field, Secret, Secrets as _, StandIn, Vault};
use lina_core::push;
use lina_core::settings::{self, SettingsEdit, SettingsWrite};
use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_mock_magpie as magpie;
use magpie::{Magpie, Reply, Request};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_postgres::types::{FromSql, Json, ToSql};
use tokio_postgres::{Client, NoTls, Row};
use uuid::Uuid;

#[allow(dead_code)]
mod opening;
mod runner;
#[allow(dead_code)]
mod server;
#[allow(dead_code)]
mod support;

use server::{Core, GOAL_DRIVER_ON, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;

const AGENT: &str = "alpha";
const FORCE_PUSH: permissions::floor::Code = permissions::floor::Code::listed("git_force_push");
const GPU_TOOL: &str = "gpu-stand-in";
const LEASE: Duration = Duration::from_secs(600);
const PURPOSE: &str = "의자를 살 곳을 고른다";
const CHECK: &str = "RESULT.md names vendors.md";
const ASKED: &str =
    "What the task is for, in the person's words, apart from the check in done_when";
const SENTENCE: &str = "talk on mac-a could not be read: no access.";
const HOLD_SENTENCE: &str =
    "talk on mac-a refused the reader, so reading stops until you lift the hold.";
const ZONE: Tz = chrono_tz::Asia::Seoul;
const FIVE: &str = "Which wood?|Which finish?|Which legs?|Which size?|Which maker?";
const WHAT: &str = "싱글 발매일을 12월 11일과 12월 18일 중에서 정하기";
const EARLIER: &str = "12월 11일";
const LATER: &str = "12월 18일";
const GOAL: &str = "발매 마감 일정 조사";
const RETITLED: &str = "발매일 확정하기: 11일 아니면 18일";
const WAIT: &str = "The release plan waits on it.";
const MAIL_PW: &str = "a-mail-password";

type Notice = (String, Value, Option<String>);
type UseRow = (String, String, String, String, String, Uuid);

#[allow(dead_code)]
fn session(req: &Request) -> &'static str {
    let tools = req.body["tools"].as_array();
    let is_goal = tools.is_some_and(|t| t.iter().any(|t| t["function"]["name"] == "plan"));
    if is_goal { "goal" } else { "app" }
}
fn asked(m: &Magpie, of: &str) -> Vec<Request> {
    m.requests()
        .into_iter()
        .filter(|r| session(r) == of)
        .collect()
}
fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}
fn call(id: &str, name: &str, args: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), name.to_owned(), args)])
}
fn next_call(name: &str, args: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    call(&id, name, args)
}
fn result_text(req: &Request, id: &str) -> String {
    let ms = req.body["messages"].as_array().unwrap();
    let hit = ms
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == id);
    hit.map(opening::text)
        .unwrap_or_else(|| panic!("{}", req.body))
}
fn tool_result(req: &Request, id: &str) -> Value {
    serde_json::from_str(&result_text(req, id)).unwrap()
}
async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
async fn wait_goal(m: &Magpie, n: usize) {
    until("goal session", async || asked(m, "goal").len() >= n).await;
}
fn store_db(name: &str) -> Database {
    let db = support::database(name);
    db.lina_core(&["agent", "set", AGENT, "--model", "test-model"]);
    db
}
async fn store(name: &str) -> (Database, Store) {
    let db = store_db(name);
    let s = Store::connect(&db.app_dsn(), 2).await.unwrap();
    (db, s)
}
async fn owner(db: &Database) -> Client {
    let (client, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    client
}
async fn shared<R>(s: &Store, f: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>) -> R {
    s.shared(f).await.unwrap()
}
async fn scoped<R>(s: &Store, f: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>) -> R {
    s.scoped(&AgentId::new(AGENT), f).await.unwrap()
}
async fn exec(s: &Store, sql: &str, p: &[&(dyn ToSql + Sync)]) -> u64 {
    shared(s, async |tx| Ok(tx.execute(sql, p).await?)).await
}
async fn q1<T: for<'a> FromSql<'a>>(s: &Store, sql: &str, p: &[&(dyn ToSql + Sync)]) -> T {
    shared(s, async |tx| Ok(tx.query_one(sql, p).await?.get(0))).await
}
async fn q_all<T: Send + 'static>(
    s: &Store,
    sql: &str,
    p: &[&(dyn ToSql + Sync)],
    f: impl Fn(&Row) -> T + Send + Sync,
) -> Vec<T> {
    shared(s, async |tx| {
        Ok(tx.query(sql, p).await?.iter().map(&f).collect())
    })
    .await
}
fn client() -> reqwest::Client {
    lina_core::http_client::builder()
        .no_proxy()
        .default_headers(support::client_headers("web"))
        .build()
        .unwrap()
}
async fn authed_req(m: Method, url: String, body: Option<&Value>) -> reqwest::Response {
    let mut b = client().request(m, url).header("x-lina-token", TOKEN);
    if let Some(v) = body {
        b = b.json(v);
    }
    b.send().await.unwrap()
}
fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}
async fn post_talk(url: String, msg: &str) {
    let r = authed_req(
        Method::POST,
        url,
        Some(&json!({"parts": [{"type": "text", "text": msg}]})),
    )
    .await;
    assert!(r.status() == StatusCode::OK);
    let body = r.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}
async fn post_app(core: &Core, msg: &str) {
    post_talk(format!("{}/alpha/talk", core.agents), msg).await;
}
async fn post_goal(core: &Core, goal: GoalId, msg: &str) {
    post_talk(format!("{}/goals/items/{}/talk", api(core), goal.0), msg).await;
}
async fn read_item(core: &Core, id: Uuid) -> Value {
    let r = authed_req(Method::GET, format!("{}/goals/items/{id}", api(core)), None).await;
    assert!(r.status() == StatusCode::OK);
    r.json().await.unwrap()
}
async fn answer_item(core: &Core, id: Uuid, body: &Value) -> (StatusCode, Value) {
    let u = format!("{}/goals/items/{id}/answer", api(core));
    let r = authed_req(Method::POST, u, Some(body)).await;
    let st = r.status();
    let txt = r.text().await.unwrap();
    (st, serde_json::from_str(&txt).unwrap_or(Value::Null))
}
async fn open_goal(
    s: &Store,
    title: &str,
    dir: &str,
    ts: &[NewTask],
) -> (GoalId, Uuid, Vec<TaskId>) {
    let ag = AgentId::new(AGENT);
    let sql = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.') RETURNING conversation_id";
    let conv: Uuid = scoped(s, async |tx| Ok(tx.query_one(sql, &[]).await?.get(0))).await;
    let (goal, tasks) = shared(s, async |tx| {
        let g = goals::goal_open(tx, &ag, conv, title, dir, None, None).await?;
        let out = if ts.is_empty() {
            vec![]
        } else {
            goals::plan_change(tx, g, ts, &[]).await?
        };
        Ok((g, out))
    })
    .await;
    (goal, conv, tasks)
}
async fn goal_done(s: &Store, g: GoalId) {
    let res = shared(s, async |tx| goals::goal_done_by_person(tx, g).await).await;
    assert!(matches!(res, goals::Marked::Done));
}
async fn goal_stop(s: &Store, g: GoalId, why: &str) {
    assert!(shared(s, async |tx| goals::goal_stop(tx, g, why).await).await);
}
fn new_task(title: &str, tool: Option<&str>, secrets: Vec<secrets::Entry>) -> NewTask {
    NewTask {
        title: title.into(),
        purpose: title.into(),
        done_when: format!("{title}: RESULT.md names notes.md"),
        kind: TaskKind::Other { doer: None },
        brief: format!("{title}, and upload notes.md."),
        skills: vec![],
        tool: tool.map(str::to_owned),
        after: vec![],
        needs: TaskNeeds::default(),
        secrets,
        proof: Vec::new(),
        outward: Vec::new(),
    }
}
fn new_todo<'a>(
    g: Option<GoalId>,
    t: Option<TaskId>,
    what: &'a str,
    opts: &'a [String],
) -> NewTodo<'a> {
    NewTodo {
        goal: g,
        task: t,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: opts,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    }
}
async fn insert_todo(s: &Store, new: NewTodo<'_>) -> TodoId {
    let f = shared(s, async |tx| {
        Ok(goals::todo_open(tx, &AgentId::new(AGENT), new)
            .await?
            .unwrap())
    });
    f.await
}
async fn one_id<T: for<'a> FromSql<'a>>(s: &Store, sql: &str, id: Uuid) -> T {
    q1(s, sql, &[&id]).await
}
async fn scalar<T: for<'a> FromSql<'a>>(s: &Store, sql: &str) -> T {
    q1(s, sql, &[]).await
}
async fn runs(s: &Store, task: TaskId) -> i64 {
    let q = "SELECT count(*) FROM goals.runs WHERE task_id = $1";
    one_id(s, q, task.0).await
}
async fn queue_run(s: &Store, task: TaskId, brief: &str, tool: Option<&str>) -> RunId {
    let new = NewRun {
        brief,
        started_by: StartedBy::Plan,
        tool,
    };
    shared(s, async |tx| {
        Ok(goals::run_queue(tx, task, new).await?.unwrap())
    })
    .await
}
async fn serve_core(
    name: &str,
    db: &Database,
    m: &Magpie,
    secrets: Option<Arc<Vault>>,
    gd: bool,
) -> String {
    let store = Store::connect(&db.app_dsn(), 8).await.unwrap();
    let model = lina_core::model::Magpie::new(&m.base_url(), server::KEY).unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::create_dir_all(&home).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let dsn = db.owner_dsn().parse().unwrap();
    let owner_store = lina_core::store::OwnerStore::connect(dsn, 2).await.unwrap();
    let owner = lina_core::serve::Owner::local();
    let c = lina_core::serve::Core {
        app: None,
        cors: None,
        engine: server::engine(),
        forge: None,
        forge_sync: None,
        goal_driver: gd,
        hold: Duration::from_secs(1800),
        large_files: lina_core::large_files::LargeFiles::built_in(home.join("large-files")),
        home,
        lease: Duration::from_secs(90),
        model,
        owner,
        owner_store,
        secrets,
        spool: None,
        stall: lina_core::goals::STALL,
        store,
        preview_life: Duration::from_secs(1800),
        public_url: None,
        screen_summaries: None,
        ticket_life: Duration::from_secs(30),
        engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
        tool_limit: Duration::from_secs(60),
        token: TOKEN.into(),
    };
    tokio::spawn(lina_core::serve::serve(listener, c));
    addr
}

struct Ch {
    db: Database,
    client: Client,
}
impl Ch {
    async fn start(name: &str, on: Option<bool>) -> Self {
        let db = store_db(name);
        db.lina_core(&["person", "set", "--lina-agent", AGENT]);
        let client = owner(&db).await;
        let ch = on.map_or(json!({}), |on| json!({"talk": on}));
        let sql = "INSERT INTO public.settings (rev, at, by, base, settings) VALUES (1, now() - interval '3 days', '{\"kind\": \"cli\"}', 0, $1)";
        let body = json!({"channels": ch});
        client.execute(sql, &[&body]).await.unwrap();
        Self { db, client }
    }
    fn boot(&self, replies: Vec<Reply>) -> (Magpie, Core) {
        let m = Magpie::start(replies);
        let c = Core::start_with_args(&self.db, &m, GOAL_DRIVER_ON);
        (m, c)
    }
    /// A messenger channel switched on and never read is due a `channel_silent` notice at the driver's first pass unless
    /// it is on hold by then, so a pass kept only after the boot races that notice for the first of `replies`.
    async fn boot_on(name: &str, replies: Vec<Reply>) -> (Self, Magpie, Core) {
        let ch = Self::start(name, Some(true)).await;
        ch.ok("2 hours", "1").await;
        let (m, c) = ch.boot(replies);
        (ch, m, c)
    }
    async fn ago(&self, iv: &str) -> String {
        let q = format!(
            "SELECT to_char((now() - interval '{iv}') AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
        );
        self.client.query_one(&q, &[]).await.unwrap().get(0)
    }
    fn keep(&self, sub: &str, args: &[&str], msg: &str) {
        let mut full = vec!["keep", "channels", sub, "talk", "mac-a"];
        full.extend_from_slice(args);
        assert!(self.db.lina_core(&full).trim() == msg);
    }
    fn pass(&self, at: &str, msgs: &str) {
        let m = "lina-core: kept a pass of talk on mac-a";
        self.keep("pass", &[at, msgs], m);
    }
    async fn ok(&self, iv: &str, msgs: &str) {
        self.pass(&self.ago(iv).await, msgs);
    }
    fn failed(&self, at: &str, code: &str) {
        let m = "lina-core: kept a failed pass of talk on mac-a";
        self.keep("failed", &[at, code], m);
    }
    async fn bad(&self, iv: &str, code: &str) {
        self.failed(&self.ago(iv).await, code);
    }
    fn lift(&self) {
        self.keep("lift", &[], "lina-core: lifted the hold of talk on mac-a");
    }
    fn refused(&self, args: &[&str]) -> String {
        let mut full = vec!["keep", "channels"];
        full.extend_from_slice(args);
        let mut c = process::Command::new(env!("CARGO_BIN_EXE_lina-core"));
        let envs = [
            ("LINA_STORE_OWNER_DSN", self.db.owner_dsn()),
            ("LINA_STORE_DSN", self.db.app_dsn()),
        ];
        let out = c.args(&full).envs(envs).output().unwrap();
        assert!(!out.status.success(), "{args:?}");
        String::from_utf8(out.stderr).unwrap()
    }
    fn held(&self) -> String {
        let out = self
            .db
            .lina_core(&["keep", "channels", "held", "talk", "mac-a"]);
        out.trim().into()
    }
    async fn scalar<T: for<'a> FromSql<'a>>(&self, sql: &str) -> T {
        self.client.query_one(sql, &[]).await.unwrap().get(0)
    }
    async fn count(&self) -> i64 {
        self.scalar("SELECT count(*) FROM channels.passes").await
    }
    async fn row(&self) -> String {
        let q =
            "SELECT p::text FROM channels.passes AS p WHERE channel = 'talk' AND node = 'mac-a'";
        self.scalar(q).await
    }
    async fn notices(&self) -> Vec<Notice> {
        let q = "SELECT kind, data, sentence FROM talk.notices ORDER BY at, notice_id";
        let rs = self.client.query(q, &[]).await.unwrap();
        rs.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect()
    }
    async fn until_notices(&self, n: usize, done: fn(&str) -> bool) -> Vec<Notice> {
        let deadline = Instant::now() + Duration::from_secs(40);
        loop {
            let read = self.notices().await;
            if read.len() >= n && read.iter().all(|(_, _, s)| s.as_deref().is_some_and(done)) {
                return read;
            }
            assert!(Instant::now() < deadline, "no notice: {read:?}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    async fn until_told(&self, n: usize) -> Vec<Notice> {
        self.until_notices(n, |s| !s.is_empty()).await
    }
    async fn settled(&self) -> Vec<Notice> {
        tokio::time::sleep(Duration::from_secs(4)).await;
        self.notices().await
    }
    async fn settled_len(&self) -> usize {
        self.settled().await.len()
    }
}
fn failing(code: &str, held: bool) -> Value {
    json!({"channel": "talk", "machine": "mac-a", "code": code, "held": held})
}
fn n_fail(code: &str, held: bool, s: &str) -> Notice {
    let f = failing(code, held);
    ("channel_failing".into(), f, Some(s.into()))
}
fn asked_body(m: &Magpie) -> String {
    let parts: Vec<_> = m.requests().iter().map(|r| r.body.to_string()).collect();
    parts.join("\n")
}

#[tokio::test]
async fn a_failed_pass_is_one_notice_until_a_good_pass_and_the_row_holds_both() {
    let ch = Ch::start("channel_pass_failed", Some(true)).await;
    ch.ok("0 seconds", "3").await;
    let (magpie, _core) = ch.boot(vec![text(SENTENCE), text(SENTENCE)]);
    assert!(ch.settled().await.is_empty());

    ch.bad("0 seconds", "no_access").await;
    assert!(ch.until_told(1).await == [n_fail("no_access", false, SENTENCE)]);
    let body = asked_body(&magpie);
    for w in ["talk", "mac-a", "no access"] {
        assert!(body.contains(w), "{w}: {body}");
    }
    assert!(!body.contains("no_access") && !body.contains('`') && !body.contains("You are Alpha"));

    ch.bad("0 seconds", "no_access").await;
    assert!(ch.settled_len().await == 1);
    ch.ok("0 seconds", "0").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    ch.bad("0 seconds", "no_access").await;
    assert!(ch.until_told(2).await.len() == 2 && ch.settled_len().await == 2);

    let sql = "SELECT good_messages, failed_code, good_at < failed_at, told FROM channels.passes
               WHERE channel = 'talk' AND node = 'mac-a'";
    let r = ch.client.query_one(sql, &[]).await.unwrap();
    assert!(r.get::<_, i32>(0) == 0 && r.get::<_, String>(1) == "no_access");
    assert!(r.get::<_, bool>(2) && r.get::<_, bool>(3));
}

#[tokio::test]
async fn notices_fall_back_to_core_sentence_and_warn_on_silent_channel() {
    let rep = vec![text("Could not.\nRead.")];
    let (ch, _m, core) = Ch::boot_on("channel_pass_core_sentence", rep).await;
    ch.ok("1 minute", "1").await;
    ch.bad("0 seconds", "no_access").await;
    ch.until_notices(1, |_| true).await;

    let r = authed_req(Method::GET, format!("{}/notices", api(&core)), None).await;
    let read: Value = r.json().await.unwrap();
    let n0 = &read["notices"][0];
    assert!(n0["kind"] == "channel_failing" && n0["sentence"] == SENTENCE);

    let ch2 = Ch::start("channel_pass_silent", Some(true)).await;
    ch2.ok("2 days", "5").await;
    let s = "talk has not been read since a while.";
    let (m2, _c2) = ch2.boot(vec![text(s), text(s)]);
    let got = ch2.until_told(1).await;
    let q = "SELECT extract(epoch FROM good_at)::bigint FROM channels.passes";
    let since: i64 = ch2.scalar(q).await;
    let d = json!({"channel": "talk", "since": since});
    let exp = ("channel_silent".into(), d, Some(s.into()));
    assert!(got == [exp]);
    let body = asked_body(&m2);
    assert!(body.contains("talk") && body.contains("not read since"));
    assert!(ch2.settled_len().await == 1);
}

#[tokio::test]
async fn quiet_and_unswitched_channels_give_no_notice() {
    let ch = Ch::start("channel_pass_quiet", Some(true)).await;
    ch.ok("20 hours", "0").await;
    ch.ok("1 hour", "0").await;
    let (magpie, _core) = ch.boot(vec![]);
    assert!(ch.settled().await.is_empty() && magpie.requests().is_empty());

    for (s, on) in [("off", Some(false)), ("unset", None)] {
        let ch = Ch::start(&format!("channel_pass_{s}"), on).await;
        ch.ok("2 days", "5").await;
        ch.bad("1 hour", "no_access").await;
        let (m, _c) = ch.boot(vec![]);
        let told: bool = ch.scalar("SELECT told FROM channels.passes").await;
        let settled = ch.settled().await.is_empty();
        assert!(settled && !told && m.requests().is_empty(), "{s}");
    }
}

#[tokio::test]
async fn bad_arguments_and_unheld_lifts_fail_without_writing() {
    let ch = Ch::start("channel_pass_bad", Some(true)).await;
    let at = "2026-12-04T10:00:00Z";
    let bad = |spec: &str, named: &str| {
        let args: Vec<_> = spec.split('|').collect();
        let said = ch.refused(&args);
        assert!(said.contains(named), "{args:?}: {said}");
    };
    bad("pass|talk|mac-a|yesterday|1", "<at>");
    bad("pass|talk|mac-a|2026-12-04T10:00:00|1", "<at>");
    bad(&format!("pass|talk|mac-a|{at}|-1"), "<messages>");
    bad(&format!("pass|talk|mac-a|{at}|two"), "<messages>");
    bad(&format!("pass||mac-a|{at}|1"), "<channel>");
    bad(&format!("pass|talk||{at}|1"), "<machine>");
    bad(&format!("failed|talk|mac-a|{at}|No Access"), "<code>");
    bad(&format!("failed|talk|mac-a|{at}|1st"), "<code>");
    assert!(ch.count().await == 0);

    let ch2 = Ch::start("channel_pass_lift_none", Some(true)).await;
    let said = ch2.refused(&["lift", "talk", "mac-a"]);
    assert!(said.contains("talk on mac-a is not on hold") && ch2.count().await == 0);
    ch2.bad("0 seconds", "store_unreadable").await;
    let before = ch2.row().await;
    let said2 = ch2.refused(&["lift", "talk", "mac-a"]);
    assert!(said2.contains("talk on mac-a is not on hold") && ch2.row().await == before);
}

#[tokio::test]
async fn a_refused_pass_holds_the_channel_with_one_notice_until_the_person_lifts_it() {
    let (ch, magpie, _core) = Ch::boot_on("channel_pass_held", vec![text(HOLD_SENTENCE)]).await;
    assert!(ch.held() == "not held");

    ch.bad("0 seconds", "signed_out").await;
    assert!(ch.until_told(1).await == [n_fail("signed_out", true, HOLD_SENTENCE)]);
    let msg = "on hold: until the person lifts it";
    assert!(asked_body(&magpie).contains(msg) && ch.held() == "held");

    let before = ch.row().await;
    let (now, later) = (ch.ago("0 seconds").await, ch.ago("0 seconds").await);
    let p = ["pass", "talk", "mac-a", &now, "2"];
    let f = ["failed", "talk", "mac-a", &later, "no_access"];
    let err = "talk on mac-a is on hold until the person lifts it";
    assert!(ch.refused(&p).contains(err) && ch.refused(&f).contains(err));
    assert!(ch.row().await == before && ch.settled_len().await == 1);

    ch.lift();
    assert!(ch.held() == "not held");
    let at = ch.ago("0 seconds").await;
    ch.pass(&at, "2");
    assert!(ch.settled_len().await == 1);
    let sql = "SELECT good_at = $1::text::timestamptz AND good_messages = 2, held_at IS NULL FROM channels.passes";
    let r = ch.client.query_one(sql, &[&at]).await.unwrap();
    assert!(r.get::<_, bool>(0) && r.get::<_, bool>(1));
}

#[tokio::test]
async fn a_channel_on_hold_that_was_never_read_is_told_as_refused_and_not_as_silent() {
    let ch = Ch::start("channel_pass_held_unread", Some(true)).await;
    ch.bad("0 seconds", "signed_out").await;
    let q = "SELECT kind, data FROM channels.notices_due(now())";
    let rows = ch.client.query(q, &[]).await.unwrap();
    let due: Vec<(String, Value)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(
        due,
        [("channel_failing".into(), failing("signed_out", true))]
    );
}

#[tokio::test]
async fn lift_replay_fault_escalation_and_non_hold_faults() {
    let rep1 = vec![text(HOLD_SENTENCE), text(SENTENCE)];
    let (ch1, _m1, _c1) = Ch::boot_on("channel_pass_lift_replay", rep1).await;
    let refusal = ch1.ago("1 hour").await;
    ch1.failed(&refusal, "signed_out");
    ch1.until_told(1).await;
    ch1.lift();
    ch1.failed(&refusal, "signed_out");
    assert!(ch1.held() == "not held" && ch1.settled_len().await == 1);
    ch1.bad("0 seconds", "store_unreadable").await;
    let t1 = ch1.until_told(2).await;
    assert!(t1[1].1 == failing("store_unreadable", false) && ch1.settled_len().await == 2);

    let rep2 = vec![text(SENTENCE), text(HOLD_SENTENCE)];
    let (ch2, _m2, _c2) = Ch::boot_on("channel_pass_fault_then_hold", rep2).await;
    ch2.bad("1 hour", "no_access").await;
    ch2.until_told(1).await;
    ch2.bad("0 seconds", "signed_out").await;
    let t2 = ch2.until_told(2).await;
    assert!(t2[1].1 == failing("signed_out", true) && ch2.held() == "held");
    assert!(ch2.settled_len().await == 2);

    let rep3 = vec![text("talk on mac-a could not be read: store unreadable.")];
    let (ch3, _m3, _c3) = Ch::boot_on("channel_pass_fault", rep3).await;
    ch3.ok("1 minute", "0").await;
    ch3.bad("0 seconds", "store_unreadable").await;
    let t3 = ch3.until_told(1).await;
    assert!(t3[0].1 == failing("store_unreadable", false) && ch3.held() == "not held");
    ch3.ok("0 seconds", "1").await;
    let gm: i32 = ch3
        .scalar("SELECT good_messages FROM channels.passes")
        .await;
    assert!(gm == 1);
}

#[tokio::test]
async fn an_older_report_neither_moves_a_time_back_nor_tells_a_told_fault_again() {
    let ch = Ch::start("channel_pass_order", Some(true)).await;
    let (t1, t2) = (ch.ago("3 hours").await, ch.ago("2 hours").await);
    let t3 = ch.ago("1 hour").await;
    ch.pass(&t1, "1");
    ch.failed(&t2, "no_access");
    let (_m, _c) = ch.boot(vec![text(SENTENCE)]);
    ch.until_told(1).await;

    ch.pass(&t1, "9");
    let at = async |col: &str, time: &str| {
        let sql = format!("SELECT {col} = $1::text::timestamptz, told FROM channels.passes");
        let r = ch.client.query_one(&sql, &[&time]).await.unwrap();
        (r.get::<_, bool>(0), r.get::<_, bool>(1))
    };
    assert!(at("good_at", &t1).await == (true, true) && ch.settled_len().await == 1);
    ch.failed(&t3, "no_access");
    ch.failed(&t2, "no_access");
    assert!(at("failed_at", &t3).await == (true, true) && ch.settled_len().await == 1);
}

#[tokio::test]
async fn a_delayed_good_pass_after_a_lift_preserves_lifted_and_tells_the_next_fault() {
    let ch = Ch::start("channel_pass_delayed_good_after_lift", Some(true)).await;
    let due = async || -> Vec<(String, Value)> {
        let q = "SELECT kind, data FROM channels.notices_due(now())";
        let rs = ch.client.query(q, &[]).await.unwrap();
        rs.into_iter().map(|r| (r.get(0), r.get(1))).collect()
    };
    let state = async || -> (bool, bool) {
        let q =
            "SELECT told, lifted FROM channels.passes WHERE channel = 'talk' AND node = 'mac-a'";
        let r = ch.client.query_one(q, &[]).await.unwrap();
        (r.get(0), r.get(1))
    };

    let mut t = Vec::new();
    for h in [
        "6 hours", "5 hours", "4 hours", "3 hours", "2 hours", "1 hour",
    ] {
        t.push(ch.ago(h).await);
    }
    ch.pass(&t[0], "1");
    ch.failed(&t[2], "signed_out");
    assert!(due().await == [("channel_failing".into(), failing("signed_out", true))]);
    ch.lift();
    assert!(state().await == (true, true));
    ch.pass(&t[1], "4");
    assert!(state().await == (true, true));
    ch.failed(&t[3], "no_access");
    assert!(due().await == [("channel_failing".into(), failing("no_access", false))]);
    ch.failed(&t[4], "signed_out");
    assert!(due().await.len() == 1);
    ch.lift();
    assert!(state().await == (true, true));
    ch.pass(&t[5], "1");
    assert!(state().await == (false, false));
}

fn purpose_open() -> Reply {
    let a = json!({"title": "Buy chairs", "purpose": "A place to sit", "direction": "의자를 산다.", "expected": "의자 하나 구매 완료.", "how": "proceed"});
    call("call_open", "goal_open", a)
}
fn task_fields(req: &Request) -> Value {
    let ts = req.body["tools"].as_array().unwrap();
    let t = ts.iter().find(|t| t["function"]["name"] == "plan").unwrap();
    t["function"]["parameters"]["properties"]["add"]["items"].clone()
}

#[tokio::test]
async fn a_planned_task_keeps_what_it_is_for_apart_from_its_check() {
    let (db, s) = store("purpose_kept").await;
    let t = json!({"title": "Pick a shop", "purpose": PURPOSE, "done_when": CHECK, "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Name one shop."});
    let plan_r = call("call_plan", "plan", json!({"add": [t]}));
    let (po, pl) = (purpose_open(), text("The goal is open."));
    let rep = vec![
        ("app", po),
        ("app", pl),
        ("goal", plan_r),
        ("goal", text("The task is planned.")),
    ];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "Buy a chair.").await;
    wait_goal(&m, 2).await;

    let goal = asked(&m, "goal");
    let fields = task_fields(&goal[0]);
    let reqs = fields["required"].as_array().unwrap();
    assert!(reqs.iter().any(|n| n == "purpose"));
    assert!(fields["properties"]["purpose"]["description"] == ASKED);
    let planned = tool_result(&goal[1], "call_plan");
    assert!(planned["tasks"][0]["title"] == "Pick a shop", "{planned}");

    let q = "SELECT task_id FROM goals.tasks WHERE title = 'Pick a shop'";
    let id: Uuid = scalar(&s, q).await;
    let item = read_item(&c, id).await;
    assert!(item["task"]["purpose"] == PURPOSE && item["task"]["done_when"] == CHECK);
}

#[tokio::test]
async fn plan_refuses_a_task_with_no_purpose() {
    let (db, s) = store("purpose_refused").await;
    let omit = json!({"add": [{"title": "Pick a shop", "done_when": CHECK, "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Name one shop."}]});
    let blank = json!({"add": [{"title": "Pick a shop", "purpose": "   ", "done_when": CHECK, "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Name one shop."}]});
    let (c1, c2) = (
        call("call_omit", "plan", omit),
        call("call_blank", "plan", blank),
    );
    let (po, pl) = (purpose_open(), text("The goal is open."));
    let done = text("Nothing was planned.");
    let rep = vec![
        ("app", po),
        ("app", pl),
        ("goal", c1),
        ("goal", c2),
        ("goal", done),
    ];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "Buy a chair.").await;
    wait_goal(&m, 3).await;

    let goal = asked(&m, "goal");
    // The engine checks a call against the tool's schema before the core sees it, and says which field is missing.
    let omitted = result_text(&goal[1], "call_omit");
    let pre = "Validation failed for tool \"plan\":\n  - add/0/purpose: is required\n";
    assert!(omitted.starts_with(pre), "{omitted}");
    let blanks = tool_result(&goal[2], "call_blank");
    assert!(blanks["error"] == "every task needs a title, a purpose and a done_when");
    drop(c);
    assert!(scalar::<i64>(&s, "SELECT count(*) FROM goals.tasks").await == 0);
}

#[tokio::test]
async fn plan_refuses_the_tool_subagent_whole_and_names_the_two_ways_left() {
    let (db, s) = store("subagent_refused").await;
    let task = |title: &str| json!({"title": title, "purpose": PURPOSE, "done_when": CHECK, "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other", "brief": "Name one vendor."});
    let mut look = task("Look up one vendor");
    look["tool"] = json!("subagent");
    let args = json!({"add": [task("Pick a shop"), look], "line": "I look the vendors up."});
    let (po, pl) = (purpose_open(), text("The goal is open."));
    let rep = vec![
        ("app", po),
        ("app", pl),
        ("goal", call("call_plan", "plan", args)),
        ("goal", text("Nothing was planned.")),
    ];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "Buy a chair.").await;
    wait_goal(&m, 2).await;

    let refused = tool_result(&asked(&m, "goal")[1], "call_plan");
    let msg = "the task 'Look up one vendor' names the tool subagent, which no longer exists: for a short look-up, call the task tool in this goal session; for longer work, plan a run on a machine, leaving tool out or naming one of the proven tools";
    assert!(refused["error"] == msg, "{refused}");
    drop(c);
    let counts = "SELECT (SELECT count(*) FROM goals.tasks) + (SELECT count(*) FROM goals.runs) + (SELECT count(*) FROM goals.goals WHERE line <> '')";
    assert!(scalar::<i64>(&s, counts).await == 0);
}

async fn gpu_machine(s: &Store, name: &str, tools: &[String]) -> MachineId {
    let g = |index, memory| nodes::Gpu {
        index,
        memory,
        vendor: None,
    };
    let gpus = vec![g(0, 4000), g(1, 16_000)];
    let facts = nodes::Facts {
        os: nodes::Os::Linux,
        arch: "x86_64".into(),
        cpus: 32,
        memory: 128_000,
        gpus,
        permissions: nodes::Permissions::default(),
        unconfined: vec![],
        user_setup: vec![],
        slots: 1,
        gpu_slots: 1,
        steady: true,
        fast_link: true,
        hostname: String::new(),
        os_only: false,
        beside_server: false,
        browser: false,
        grants: Default::default(),
        allocation: None,
    };
    shared(s, async |tx| {
        nodes::machine_invite(tx, name, &AgentId::new(AGENT), name, LEASE).await?;
        let tok = format!("synthetic-token-{name}");
        let m = nodes::machine_join(tx, name, &tok).await?.unwrap();
        nodes::machine_seen(tx, m, tools, &facts).await?;
        Ok(m)
    })
    .await
}
async fn render_queued(s: &Store, tool: Option<&str>) -> RunId {
    let mut task = new_task("render", tool, vec![]);
    task.purpose = "render".into();
    task.done_when = "it is rendered".into();
    task.brief = "render it".into();
    task.needs = TaskNeeds::planned(Default::default(), tool).unwrap();
    let (_, _, tasks) = open_goal(s, "render", "render it", &[task]).await;
    queue_run(s, tasks[0], "render it", tool).await
}
async fn claim_run(s: &Store, m: MachineId, ts: &[String], gpus: &[u32]) -> Option<goals::Claimed> {
    shared(s, async |tx| goals::run_claim(tx, m, ts, gpus, LEASE).await).await
}

#[tokio::test]
async fn a_planned_task_carries_the_needs_of_its_tool_s_row() {
    let (db, s) = store("tool_row_planned").await;
    gpu_machine(&s, "render-box", &[GPU_TOOL.to_owned()]).await;
    let sub_k = env!("CARGO_TARGET_TMPDIR");
    let home = Path::new(sub_k).join(format!("tool-row-needs-{}", process::id()));
    let skill = home.join("skills/swarm");
    fs::create_dir_all(&skill).unwrap();
    let md = "---\nname: swarm\ndescription: Note the clip.\n---\nNote it.\n";
    fs::write(skill.join("SKILL.md"), md).unwrap();
    let tk = |title: &str, skills: &[&str], needs: Value| {
        json!({
            "title": title, "purpose": "A clip to show", "done_when": "RESULT.md names clip.md", "proof": [{"kind": "file", "what": "the file the result names"}],
            "kind": "other", "brief": "Render one.", "tool": GPU_TOOL, "skills": skills, "needs": needs,
        })
    };
    let go = json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it.", "expected": "clip.md rendered.", "how": "proceed"});
    let add = json!({"add": [tk("Plain", &[], Value::Null), tk("Large", &["swarm"], json!({"memory": 1000}))]});
    let open_r = call("call_goal_open", "goal_open", go);
    let plan_r = call("call_plan", "plan", add);
    let rep = vec![
        ("app", open_r),
        ("app", text("The goal is open.")),
        ("goal", plan_r),
        ("goal", text("Planned.")),
    ];
    let m = Magpie::keyed(session, rep);
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    let c = Core::launch(&db, &m, &vars, GOAL_DRIVER_ON);
    post_app(&c, "Render a clip.").await;
    wait_goal(&m, 2).await;

    let q = "SELECT needs FROM goals.tasks ORDER BY n";
    let needs: Vec<Value> = q_all(&s, q, &[], |r| r.get(0)).await;
    let joined = json!({"gpu_memory": 8000, "steady": true});
    assert!(needs.len() == 2 && needs[0]["own"] == json!({}) && needs[0]["joined"] == joined);
    assert!(needs[1]["skills"].is_string() && needs[1]["own"] == json!({"memory": 1000}));
    assert!(needs[1]["joined"] == json!({"memory": 1000, "gpu_memory": 8000, "steady": true}));
}

#[tokio::test]
async fn runs_match_tool_row_needs_when_unnamed_or_claiming_a_gpu() {
    let (_db1, s1) = store("tool_row_unnamed").await;
    let gpu_only = [GPU_TOOL.to_owned()];
    let mixed = [GPU_TOOL.to_owned(), "claude".to_owned()];
    let r1 = gpu_machine(&s1, "render-box", &gpu_only).await;
    let both = gpu_machine(&s1, "both-box", &mixed).await;
    let run1 = render_queued(&s1, None).await;
    assert!(claim_run(&s1, r1, &gpu_only, &[0, 1]).await.is_none());
    let c1 = claim_run(&s1, both, &mixed, &[0, 1])
        .await
        .expect("plain tool");
    assert!(c1.run == run1 && c1.tool.as_deref() == Some("claude") && c1.gpu.is_none());

    let (_db2, s2) = store("tool_row_named").await;
    let r2 = gpu_machine(&s2, "render-box", &gpu_only).await;
    let run2 = render_queued(&s2, Some(GPU_TOOL)).await;
    assert!(claim_run(&s2, r2, &gpu_only, &[0]).await.is_none());
    let c2 = claim_run(&s2, r2, &gpu_only, &[0, 1])
        .await
        .expect("free GPU");
    assert!(c2.run == run2 && c2.tool.as_deref() == Some(GPU_TOOL) && c2.gpu == Some(1));
}

#[derive(Copy, Clone)]
enum EndK {
    Person,
    Agent,
    Opts,
    Judge,
    Once,
}

#[tokio::test]
async fn the_item_says_which_to_do_a_tick_can_end() {
    let (db, s) = store("todo_endable_rows").await;
    let (g_done, _, _) = open_goal(&s, "Close the books", "do it", &[]).await;
    goal_done(&s, g_done).await;
    let (g_stop, _, _) = open_goal(&s, "Hold the trip", "do it", &[]).await;
    goal_stop(&s, g_stop, "paused").await;
    let (g_open, _, _) = open_goal(&s, "Find vendors", "do it", &[]).await;
    let opts = ["Monday", "Tuesday"].map(str::to_owned);
    let once = "question:11111111-1111-1111-1111-111111111111:clarify:ab";
    let cases = [
        ("Buy milk", None, EndK::Person, true),
        ("Water the fern", None, EndK::Agent, true),
        ("File the receipt", Some(g_done), EndK::Agent, true),
        ("Note the pause", Some(g_stop), EndK::Agent, true),
        ("Pick a day", None, EndK::Opts, false),
        ("Spend the budget", None, EndK::Judge, false),
        ("Which venue", None, EndK::Once, false),
        ("Name the vendor", Some(g_open), EndK::Agent, false),
    ];
    let mut ids = Vec::new();
    for (w, g, k, _) in cases {
        let o = matches!(k, EndK::Opts).then_some(&opts[..]).unwrap_or(&[]);
        let mut n = new_todo(g, None, w, o);
        let p = matches!(k, EndK::Person);
        n.opened_by = if p { OpenedBy::Person } else { OpenedBy::Agent };
        n.judgement = matches!(k, EndK::Judge);
        n.once_key = matches!(k, EndK::Once).then_some(once);
        ids.push(insert_todo(&s, n).await.0);
    }
    let magpie = Magpie::start(vec![]);
    let core = Core::start(&db, &magpie);
    for ((what, _, _, endable), id) in cases.iter().zip(&ids) {
        let e = read_item(&core, *id).await["todo"]["endable"].clone();
        assert_eq!(e, *endable, "{what}");
    }
    let spaced = answer_item(&core, ids[0], &json!({"text": "   "})).await;
    let ans0 = read_item(&core, ids[0]).await["todo"]["answer"].clone();
    assert!(spaced.0 == StatusCode::OK && ans0 == "");

    for ((what, _, _, endable), id) in cases.iter().zip(&ids).skip(1) {
        let (st, body) = answer_item(&core, *id, &json!({"text": ""})).await;
        let after = read_item(&core, *id).await;
        if *endable {
            assert!(st == StatusCode::OK && after["state"] == "done", "{what}");
            assert!(after["todo"]["answer"] == "");
        } else {
            assert!(
                st == StatusCode::BAD_REQUEST && after["state"] == "waiting",
                "{what}"
            );
            assert!(body["error"]["code"] == "not_endable");
            assert!(body["error"]["message"] == "this to-do needs an answer");
        }
    }
    assert!(magpie.requests().is_empty());
}

#[tokio::test]
async fn a_tick_on_a_done_goals_to_do_wakes_nothing() {
    let (db, s) = store("todo_endable_wake").await;
    let (goal, _, _) = open_goal(&s, "Close the books", "do it", &[]).await;
    goal_done(&s, goal).await;
    let n = new_todo(Some(goal), None, "File the receipt", &[]);
    let todo = insert_todo(&s, n).await.0;
    let magpie = Magpie::start(vec![text("This wake should not happen.")]);
    let core = Core::start_with_args(&db, &magpie, GOAL_DRIVER_ON);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let n: i64 = scalar(&s, "SELECT count(*) FROM talk.turns").await;
    assert!(n == 0 && magpie.requests().is_empty());

    let (st, _) = answer_item(&core, todo, &json!({"text": ""})).await;
    assert!(st == StatusCode::OK && read_item(&core, todo).await["state"] == "done");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert!(scalar::<i64>(&s, "SELECT count(*) FROM talk.turns").await == 0);
        assert!(magpie.requests().is_empty());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_tick_outside_a_goal_is_not_an_answer_in_a_goal_digest() {
    let (db, s) = store("todo_endable_digest").await;
    let _mending = open_goal(&s, "Mend the gate", "do it", &[]).await;
    let (cloth, _, _) = open_goal(&s, "Choose a cloth", "do it", &[]).await;
    goal_stop(&s, cloth, "paused").await;
    let fern = insert_todo(&s, new_todo(None, None, "Water the fern", &[]))
        .await
        .0;
    let pick = insert_todo(&s, new_todo(Some(cloth), None, "Pick a cloth", &[]))
        .await
        .0;
    let (gate, held) = mpsc::channel();
    let r0 = ("goal", Reply::Gated(vec!["Noted.".into()], held));
    let (g1, g2) = (
        ("goal", text("Cloth noted.")),
        ("goal", text("Still mending.")),
    );
    let rep = vec![r0, g1, g2];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    wait_goal(&m, 1).await;

    assert!(answer_item(&c, fern, &json!({"text": ""})).await.0 == StatusCode::OK);
    assert!(answer_item(&c, pick, &json!({"text": "Linen"})).await.0 == StatusCode::OK);
    gate.send(()).unwrap();

    wait_goal(&m, 3).await;
    let mut digest = None;
    for r in asked(&m, "goal") {
        let s = opening::text(&r.body["messages"].as_array().unwrap()[1]);
        if s.contains("Goal: Mend the gate") && s.contains("Pick a cloth -> Linen") {
            digest = Some(s);
        }
    }
    let digest = digest.unwrap();
    assert!(!digest.contains("Water the fern ->"), "{digest}");
}

async fn vault(items: &[(&str, &[(&str, &str)])]) -> Arc<Vault> {
    let v = Vault::StandIn {
        name: "stand-in".into(),
        items: StandIn::default(),
    };
    for (title, fields) in items {
        let f = |(l, val): &(&str, &str)| Field {
            label: (*l).into(),
            value: Secret::from((*val).to_owned()),
            concealed: true,
        };
        v.add(title, fields.iter().map(f).collect()).await.unwrap();
    }
    Arc::new(v)
}
fn entry(item: &str, field: &str, env: &str, file: bool) -> secrets::Entry {
    secrets::Entry {
        item: item.into(),
        field: field.into(),
        env: env.into(),
        file,
    }
}
fn mail_pw() -> secrets::Entry {
    entry("mail", "password", "MAIL_PASSWORD", false)
}
fn secret_plan(task: Value) -> (&'static str, Reply) {
    ("goal", next_call("plan", json!({"add": [task]})))
}
fn secret_task(tool: Option<&str>, secrets: Value) -> Value {
    let mut t = json!({
        "title": "Sign in", "purpose": "Sign in to the service.",
        "done_when": "RESULT.md says signed in", "proof": [{"kind": "file", "what": "the file the result names"}], "kind": "other",
        "brief": "Sign in to the service.", "secrets": secrets,
    });
    if let Some(tool) = tool {
        t["tool"] = json!(tool);
    }
    t
}
async fn results(m: &Magpie, requests: usize) -> Vec<Value> {
    until("goal turn", async || m.requests().len() >= requests).await;
    let req = &m.requests()[requests - 1];
    let ms = req.body["messages"].as_array().unwrap();
    let f = |m: &Value| {
        (m["role"] == "tool").then(|| serde_json::from_str(m["content"].as_str().unwrap()).unwrap())
    };
    ms.iter().filter_map(f).collect()
}
async fn stored_secrets(s: &Store, goal: GoalId) -> Vec<Value> {
    let q = "SELECT secrets FROM goals.tasks WHERE goal_id = $1 ORDER BY n";
    q_all(s, q, &[&goal.0], |r| r.get::<_, Json<Value>>(0).0).await
}
struct ClaimEnv {
    _db: Database,
    store: Store,
    vault: Arc<Vault>,
    token: String,
    core: String,
    _magpie: Magpie,
}
impl ClaimEnv {
    async fn start(name: &str, items: &[(&str, &[(&str, &str)])]) -> Self {
        let (db, store) = store(name).await;
        let vault = vault(items).await;
        let token = box_machine(&store).await;
        let _magpie = Magpie::start(vec![]);
        let core = serve_core(name, &db, &_magpie, Some(Arc::clone(&vault)), false).await;
        Self {
            _db: db,
            store,
            vault,
            token,
            core,
            _magpie,
        }
    }
    fn stand_in(&self) -> &StandIn {
        let Vault::StandIn { items, .. } = &*self.vault else {
            unreachable!()
        };
        items
    }
    async fn queued(&self, secrets: Vec<secrets::Entry>) -> RunId {
        secret_queued(&self.store, secrets).await
    }
    async fn poll(&self) -> Value {
        poll(&self.core, &self.token).await
    }
    async fn run(&self, id: RunId) -> (String, Option<String>, i32, f64) {
        let sql = "SELECT state, cause, attempt, extract(epoch FROM not_before - now())::float8 FROM goals.runs WHERE run_id = $1";
        shared(&self.store, async |tx| {
            let r = tx.query_one(sql, &[&id.0]).await?;
            Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
        })
        .await
    }
    async fn uses(&self) -> Vec<UseRow> {
        uses(&self.store).await
    }
    async fn connections(&self) -> Value {
        let u = format!("{}/api/lina/connections", self.core);
        let mut ans: Value = authed_req(Method::GET, u, None).await.json().await.unwrap();
        for conn in ans["connections"].as_array_mut().unwrap() {
            assert!(conn.as_object_mut().unwrap().remove("at").is_some());
        }
        ans["connections"].take()
    }
}
async fn secret_queued(s: &Store, secrets: Vec<secrets::Entry>) -> RunId {
    let mut task = new_task("Sign in", None, secrets);
    task.purpose = "Sign in to the service.".into();
    task.done_when = "RESULT.md says signed in".into();
    task.brief = "Sign in to the service.".into();
    let items: Vec<&str> = task.secrets.iter().map(|e| e.item.as_str()).collect();
    let words = format!("Sign in with {}.", items.join(" and "));
    let (goal, _, tasks) = open_goal(s, "Sign in", "do it", &[task.clone()]).await;
    person_said(s, goal, &words).await;
    queue_run(s, tasks[0], "Sign in to the service.", None).await
}
/// The person's message on the goal, recorded as their decision (what `plan` writes for `decided` by the person).
async fn person_said(s: &Store, goal: GoalId, words: &str) -> i64 {
    let message = owner_said(s, words, 0.0).await;
    decided_on(s, goal, words, message).await
}
/// The person's message, said `minutes_ago`.
async fn owner_said(s: &Store, words: &str, minutes_ago: f64) -> i64 {
    let said = "INSERT INTO talk.messages (uid, source, agent_id, scope, role, speaker, content, content_sha256, ts)
        VALUES (gen_random_uuid()::text, 'agent', 'alpha', 'agent', 'user', 'owner', $1, 'synthetic',
        now() - make_interval(secs => $2::float8 * 60)) RETURNING message_id";
    scoped(s, async |tx| {
        Ok(tx.query_one(said, &[&words, &minutes_ago]).await?.get(0))
    })
    .await
}
/// The person's decision recorded now on `message`.
async fn decided_on(s: &Store, goal: GoalId, words: &str, message: i64) -> i64 {
    let decided = "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, message_id)
        VALUES ($1, 'alpha', $2, 'person', $3) RETURNING decision_id";
    q1(s, decided, &[&goal.0, &words, &message]).await
}
async fn box_machine(s: &Store) -> String {
    let token = "synthetic-token-box".to_owned();
    shared(s, async |tx| {
        nodes::machine_invite(tx, "box", &AgentId::new(AGENT), "box", LEASE).await?;
        nodes::machine_join(tx, "box", &token).await
    })
    .await;
    token
}
async fn poll(core: &str, token: &str) -> Value {
    poll_offering(core, token, &["claude"]).await
}
/// A poll by a node that offers only the worker engine: it takes the work a plan saves, which names the engine.
async fn poll_engine(core: &str, token: &str) -> Value {
    poll_offering(core, token, &["lina-engine"]).await
}
async fn poll_offering(core: &str, token: &str, tools: &[&str]) -> Value {
    let facts = json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [],
        "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true});
    let body = json!({"room": 1, "tools": tools, "claims": [], "facts": facts});
    let u = format!("{core}/api/lina/node/poll");
    let r = client().post(u).bearer_auth(token);
    runner::poll_and_start(r, body).await["run"].take()
}
async fn uses(s: &Store) -> Vec<UseRow> {
    let sql = "SELECT action, title, item, field, vault, run_id FROM permissions.secret_uses ORDER BY use_id";
    let f = |r: &Row| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5));
    q_all(s, sql, &[], f).await
}
fn use_row(item: &str, field: &str, run: Uuid) -> UseRow {
    let u = ("use".into(), "mail".into(), item.into());
    (u.0, u.1, u.2, field.into(), "stand-in".into(), run)
}

#[tokio::test]
async fn planning_secrets_requires_vault_and_valid_items() {
    let (db1, s1) = store("task_secrets_off").await;
    let (g1, _, _) = open_goal(&s1, "Sign in", "do it", &[]).await;
    let mail1 = json!([{"item": "mail", "field": "password", "env": "MAIL_PASSWORD"}]);
    let p = secret_plan(secret_task(None, mail1));
    let rep1 = vec![p, ("goal", text("Secrets are off."))];
    let m1 = Magpie::keyed(session, rep1);
    serve_core("task_secrets_off", &db1, &m1, None, true).await;
    let off = "Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN.";
    let (r1, ss1) = (results(&m1, 2).await, stored_secrets(&s1, g1).await);
    assert!(r1 == [json!({"error": off})] && ss1.is_empty());

    let (db2, s2) = store("task_secrets_plan").await;
    let (g2, _, _) = open_goal(&s2, "Sign in", "do it", &[]).await;
    let v = vault(&[("mail", &[("password", MAIL_PW)])]).await;
    let nope = json!([{"item": "nope", "field": "password", "env": "MAIL_PASSWORD"}]);
    let mail = json!([
        {"item": "mail", "field": "password", "env": "MAIL_PASSWORD"},
        {"item": "mail", "field": "key", "env": "MAIL_KEY_FILE", "file": true},
    ]);
    let p1 = secret_plan(secret_task(None, nope));
    let mut handed = secret_task(None, mail.clone());
    handed["agent"] = json!("beta");
    let p2 = secret_plan(handed);
    let p3 = secret_plan(secret_task(None, mail));
    let rep2 = vec![p1, p2, p3, ("goal", text("Task 1 signs in."))];
    let m2 = Magpie::keyed(session, rep2);
    serve_core("task_secrets_plan", &db2, &m2, Some(v), true).await;

    let want_res = [
        json!({"error": "No item is titled \"nope\" in this install's vault."}),
        json!({"error": "the part 'Sign in' is handed to an agent and takes no secrets"}),
        json!({"tasks": [{"n": 1, "title": "Sign in"}]}),
    ];
    assert!(results(&m2, 4).await == want_res);
    let want_stored = json!([
        {"item": "mail", "field": "password", "env": "MAIL_PASSWORD", "file": false},
        {"item": "mail", "field": "key", "env": "MAIL_KEY_FILE", "file": true},
    ]);
    assert!(stored_secrets(&s2, g2).await == [want_stored]);
}

#[tokio::test]
async fn claims_deliver_secrets_in_variables_or_fail_unverified_when_unreadable_or_asked_as_a_file()
{
    let fields: &[(&str, &str)] = &[("password", MAIL_PW), ("key", "-----a-key-----")];
    let env = ClaimEnv::start("task_secrets_claim", &[("mail", fields)]).await;
    let run_id = env.queued(vec![mail_pw()]).await;

    let given = env.poll().await;
    assert!(given["run"] == json!(run_id.0));
    let pw64 = STANDARD.encode(MAIL_PW);
    // `file` stays in the answer, false, for nodes that require it (#843).
    let want = json!([{"item": "mail", "env": "MAIL_PASSWORD", "file": false, "value": pw64}]);
    assert!(given["secrets"] == want);
    let u = env.uses().await;
    let item = &u[0].2;
    let r = run_id.0;
    assert!(!item.is_empty() && u == [use_row(item, "password", r)]);

    let asks_a_file = env
        .queued(vec![mail_pw(), entry("mail", "key", "MAIL_KEY_FILE", true)])
        .await;
    assert!(env.poll().await == Value::Null);
    let (state, cause, ..) = env.run(asks_a_file).await;
    let refused = "secrets: \"mail\" is asked for as a file in MAIL_KEY_FILE, and a run is given values only in variables; it did not start";
    assert!((state.as_str(), cause.as_deref()) == ("unverified", Some(refused)));
    assert!(env.uses().await == u);

    let it: &[(&str, &[(&str, &str)])] = &[
        ("mail", &[("password", MAIL_PW)]),
        ("pin", &[("code", "1234")]),
    ];
    let e2 = ClaimEnv::start("task_secrets_unread", it).await;
    let archived = e2.queued(vec![mail_pw()]).await;
    let short = e2.queued(vec![entry("pin", "code", "PIN", false)]).await;
    e2.vault.archive("mail").await.unwrap();

    let s_short = "secrets: The value of \"pin\" is too short to be used";
    let miss = "secrets: no item titled \"mail\"";
    for (rid, exp) in [(archived, miss), (short, s_short)] {
        assert!(e2.poll().await == Value::Null);
        let (state, cause, ..) = e2.run(rid).await;
        assert!((state.as_str(), cause.as_deref()) == ("unverified", Some(exp)));
    }
    assert!(e2.uses().await.is_empty());
}

#[tokio::test]
async fn a_part_that_asks_for_a_file_ends_unstarted_once_and_its_session_reads_why() {
    let (db, s) = store("task_secrets_file_session").await;
    let (goal, _, _) = open_goal(&s, "Sign in", "do it", &[]).await;
    person_said(&s, goal, "Sign in with the mail account.").await;
    let v = vault(&[("mail", &[("password", MAIL_PW), ("key", "-----a-key-----")])]).await;
    let mail = json!([
        {"item": "mail", "field": "password", "env": "MAIL_PASSWORD"},
        {"item": "mail", "field": "key", "env": "MAIL_KEY_FILE", "file": true},
    ]);
    let replies = vec![
        secret_plan(secret_task(None, mail)),
        ("goal", text("Task 1 is planned.")),
        (
            "goal",
            next_call(
                "verify",
                json!({"task": 1, "verdict": "reject", "note": "It asks for the key as a file."}),
            ),
        ),
        ("goal", text("Task 1 needs the key in a variable.")),
    ];
    let m = Magpie::keyed(session, replies);
    let token = box_machine(&s).await;
    let core = serve_core("task_secrets_file_session", &db, &m, Some(v), true).await;
    wait_goal(&m, 2).await;
    let runs = async || -> Vec<(Uuid, String, Option<String>)> {
        let sql = "SELECT r.run_id, r.state, r.cause FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1";
        q_all(&s, sql, &[&goal.0], |r: &Row| {
            (r.get(0), r.get(1), r.get(2))
        })
        .await
    };
    until("a queued run", async || runs().await.len() == 1).await;
    assert!(poll_engine(&core, &token).await == Value::Null);

    let refused = "secrets: \"mail\" is asked for as a file in MAIL_KEY_FILE, and a run is given values only in variables; it did not start";
    wait_goal(&m, 3).await;
    let told = asked(&m, "goal")[2].body.to_string();
    assert!(told.contains(&refused.replace('"', "\\\"")), "{told}");
    // The session rejects the run; nothing queues the task again, and no later poll hands it out.
    wait_goal(&m, 4).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(poll_engine(&core, &token).await == Value::Null);
    let ran = runs().await;
    let rejected = Some("It asks for the key as a file.");
    assert!(
        ran.len() == 1 && ran[0].1 == "rejected" && ran[0].2.as_deref() == rejected,
        "{ran:?}"
    );
    // Each later wake of the session still counts the one run: none was queued again.
    let later = asked(&m, "goal").split_off(4);
    assert!(
        !later.is_empty()
            && later
                .iter()
                .all(|r| r.body.to_string().contains("Limits used: 1 of 40 runs"))
    );
    assert!(uses(&s).await.is_empty());
}

#[tokio::test]
async fn a_claim_the_backend_does_not_answer_waits_and_goes_out_later_as_the_same_attempt() {
    let env = ClaimEnv::start("task_secrets_away", &[("mail", &[("password", MAIL_PW)])]).await;
    let run_id = env.queued(vec![mail_pw()]).await;
    env.stand_in().away(Some("connection refused"));

    assert!(env.poll().await == Value::Null);
    let (st, cause, att, wait) = env.run(run_id).await;
    let exp = ("queued", Some("secrets: connection refused"), 1);
    assert!((st.as_str(), cause.as_deref(), att) == exp);
    assert!((240.0..=300.0).contains(&wait) && env.uses().await.is_empty());
    let msg = "The secrets backend did not answer: connection refused. Nothing was read.";
    let c_err = json!([{"name": "mail", "vault": "stand-in", "ok": false, "error": msg}]);
    assert!(env.connections().await == c_err);

    env.stand_in().away(None);
    let uq = "UPDATE goals.runs SET not_before = now() WHERE run_id = $1";
    exec(&env.store, uq, &[&run_id.0]).await;
    let given = env.poll().await;
    let pw64 = STANDARD.encode(MAIL_PW);
    assert!(given["run"] == json!(run_id.0) && given["secrets"][0]["value"] == pw64);
    assert!(env.run(run_id).await.2 == 1 && env.uses().await.len() == 1);
    let ok = json!([{"name": "mail", "vault": "stand-in", "ok": true, "error": null}]);
    assert!(env.connections().await == ok);
}

#[tokio::test]
async fn a_claim_reads_the_vault_after_its_commit_and_hands_nothing_once_its_run_is_cancelled() {
    let env = ClaimEnv::start("task_secrets_held", &[("mail", &[("password", MAIL_PW)])]).await;
    let run_id = env.queued(vec![mail_pw()]).await;

    let held = env.stand_in().hold().await;
    let (core_url, token) = (env.core.clone(), env.token.clone());
    let polled = tokio::spawn(async move { poll(&core_url, &token).await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while env.run(run_id).await.0 != "running" {
        assert!(Instant::now() < deadline, "claim held");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let dropped = env.store.shared(async |tx| {
        let sql = "SELECT task_id, goal_id FROM goals.runs JOIN goals.tasks USING (task_id) WHERE run_id = $1";
        let r = tx.query_one(sql, &[&run_id.0]).await?;
        goals::plan_change(tx, GoalId(r.get(1)), &[], &[(TaskId(r.get(0)), "not needed")]).await
    });
    tokio::time::timeout(Duration::from_secs(5), dropped)
        .await
        .expect("waited")
        .unwrap();
    drop(held);

    assert!(polled.await.unwrap() == Value::Null && env.run(run_id).await.0 == "cancelled");
    assert!(env.uses().await.is_empty());
}

#[tokio::test]
async fn a_core_started_with_its_vault_and_token_reads_the_claim_from_op() {
    let (db, s) = store("task_secrets_op").await;
    let dir = env!("CARGO_TARGET_TMPDIR");
    let folder = Path::new(dir).join(format!("task-secrets-op-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(folder.join("items")).unwrap();
    let op = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/op");
    fs::copy(op, folder.join("op")).unwrap();
    let op_token = "ops_synthetic-service-token";
    fs::write(folder.join("token"), op_token).unwrap();
    let item = json!({"id": "mailid1", "title": "mail", "category": "LOGIN",
        "fields": [{"label": "password", "type": "CONCEALED", "value": MAIL_PW}]});
    fs::write(folder.join("items/mailid1"), item.to_string()).unwrap();
    let run_id = secret_queued(&s, vec![mail_pw()]).await;
    let token = box_machine(&s).await;
    let magpie = Magpie::start(vec![]);
    let real = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(iter::once(folder).chain(env::split_paths(&real))).unwrap();
    let vars = [
        ("PATH", path.to_str().unwrap()),
        ("LINA_SECRETS_TOKEN", op_token),
    ];
    let core = server::Core::launch(&db, &magpie, &vars, &["--secrets", "Shared"]);
    let base = core.agents.strip_suffix("/api/lina/agents").unwrap();

    let given = poll(base, &token).await;
    let want = json!([{"item": "mail", "env": "MAIL_PASSWORD", "file": false, "value": STANDARD.encode(MAIL_PW)}]);
    assert!(given["run"] == json!(run_id.0) && given["secrets"] == want);
    let got = uses(&s).await;
    let row = (
        "use".into(),
        "mail".into(),
        "mailid1".into(),
        "password".into(),
        "Shared".into(),
        run_id.0,
    );
    assert!(got == [row]);
}

fn asks(id: usize, what: &str, judgement: bool, due: Option<NaiveDate>) -> (&'static str, Reply) {
    let mut args = json!({"what": what, "why": "The build waits on it.", "judgement": judgement});
    if let Some(due) = due {
        args["due"] = json!(due.to_string());
    }
    ("goal", call(&format!("call-{id}"), "todo_open", args))
}
fn says(words: &str) -> (&'static str, Reply) {
    ("goal", text(words))
}
fn plans() -> (&'static str, Reply) {
    let task = json!({"title": "Sand the legs", "purpose": "Sand the legs", "kind": "other",
        "done_when": "RESULT.md names notes.md", "proof": [{"kind": "file", "what": "the file the result names"}], "brief": "Sand the legs, and upload notes.md."});
    ("goal", call("call-plan", "plan", json!({"add": [task]})))
}
fn asks_on(task: i32, what: &str) -> (&'static str, Reply) {
    let a = json!({"what": what, "why": "The build waits on it.", "judgement": true, "task": task});
    ("goal", call("call-on", "todo_open", a))
}
fn today(zone: Tz) -> NaiveDate {
    DateTime::<Utc>::from(SystemTime::now())
        .with_timezone(&zone)
        .date_naive()
}
fn instant_at(zone: Tz, days: u64, hour: u32, minute: u32) -> DateTime<Utc> {
    (today(zone) + Days::new(days))
        .and_hms_opt(hour, minute, 0)
        .unwrap()
        .and_local_timezone(zone)
        .unwrap()
        .to_utc()
}
fn one_task(title: &str) -> NewTask {
    new_task(title, Some("claude"), vec![])
}
async fn desk(s: &Store, ts: &[NewTask]) -> (GoalId, Uuid, Vec<TaskId>) {
    open_goal(s, "Build the desk", "do it well", ts).await
}
async fn setup_beta_person(db: &Database, s: &Store, zone: Tz, ceiling: i64) {
    let args = [
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--timezone",
        zone.name(),
    ];
    db.lina_core(&args);
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let patch = json!({"todos": {"ceiling": ceiling}});
    let written = shared(s, async |tx| {
        let newest = settings::settings_revision(tx, None).await?.unwrap();
        settings::settings_write(tx, &newest.etag(), SettingsEdit::Patch(&patch), &by, false).await
    })
    .await;
    assert!(matches!(written, SettingsWrite::Written { .. }));
    db.lina_core(&["person", "set", "--lina-agent", "beta"]);
}
async fn answered(s: &Store, goal: GoalId) {
    shared(s, async |tx| {
        let mut new = new_todo(Some(goal), None, "Shall we start?", &[]);
        new.why = "The build waits on it.";
        let todo = goals::todo_open(tx, &AgentId::new(AGENT), new)
            .await?
            .unwrap();
        goals::todo_close(tx, todo, Some("Yes."), EndedBy::Person, None).await
    })
    .await;
}
fn held<'a>(g: Option<GoalId>, what: &'a str, opts: &'a [String]) -> NewTodo<'a> {
    NewTodo {
        why: "The order waits on it.",
        judgement: true,
        held: true,
        ..new_todo(g, None, what, opts)
    }
}

/// Covers older records: before lina#114 a judgement could carry a recommendation and go ahead on it, and such a
/// record still reads so. The tools now refuse a recommendation on a judgement.
#[tokio::test]
async fn a_held_judgement_can_go_ahead_before_it_is_shown() {
    let (_db, s) = store("todo_shown_after_default").await;
    shared(&s, async |tx| {
        push::push_subscribe(
            tx,
            "https://push.example/phone",
            &[4; 65],
            &[7; 16],
            None,
            None,
        )
        .await
    })
    .await;
    let (goal, _, _) = desk(&s, &[]).await;
    let options = ["Oak".to_owned(), "Pine".to_owned()];
    let what = "Which wood?";
    let mut question = held(Some(goal), what, &options);
    question.recommend = "Oak";
    let id = insert_todo(&s, question).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, id, what, "Oak").await
    })
    .await;
    for shown in [false, true] {
        if shown {
            assert!(shared(&s, async |tx| goals::todo_release(tx, id).await).await);
        }
        let single = shared(&s, async |tx| goals::item(tx, id.0, Duration::ZERO).await).await;
        let item = serde_json::to_value(single.unwrap()).unwrap();
        let parent = shared(&s, async |tx| goals::item(tx, goal.0, Duration::ZERO).await).await;
        let row = serde_json::to_value(parent.unwrap()).unwrap();
        let decision = &row["goal"]["decisions"][0];
        assert_eq!(decision["origin"], "default");
        if shown {
            assert!(decision.get("held_todo").is_none());
        } else {
            assert_eq!(decision["held_todo"], id.0.to_string());
        }
        assert!(pushed(&s).await.is_empty());
        assert_eq!(item["todo"]["shown"], shown);
        assert_eq!(item["todo"]["went_ahead"], true);
        assert_eq!(item["on_person"], false);
        let list = shared(&s, async |tx| goals::items(tx, &Filter::default()).await).await;
        let rows = serde_json::to_value(list).unwrap();
        assert!(rows.as_array().unwrap().contains(&item));
    }
}

async fn asked_count(s: &Store, count: i64) {
    until("the goal session did not ask", async || {
        let todos: i64 = scalar(s, "SELECT count(*) FROM goals.todos").await;
        let sql = "SELECT EXISTS (SELECT FROM talk.turns WHERE state IN ('queued', 'running'))";
        let pending: bool = scoped(s, async |tx| Ok(tx.query_one(sql, &[]).await?.get(0))).await;
        todos == count && !pending
    })
    .await;
}
async fn listed(s: &Store) -> Vec<String> {
    let f = Filter {
        on_person: true,
        ..Filter::default()
    };
    let items = shared(s, async |tx| goals::items(tx, &f).await).await;
    let mut out = Vec::new();
    for i in items {
        out.push(
            serde_json::to_value(i).unwrap()["title"]
                .as_str()
                .unwrap()
                .into(),
        );
    }
    out
}
async fn carded(s: &Store) -> Vec<String> {
    let q = "SELECT w.what FROM talk.messages m JOIN goals.todos w ON w.todo_id::text = m.native #>> '{ref,id}' ORDER BY w.created_at, w.todo_id";
    scoped(s, async |tx| {
        Ok(tx.query(q, &[]).await?.iter().map(|r| r.get(0)).collect())
    })
    .await
}
/// The questions the device is owed once a set time has come: each alone, or as a line of the digest.
async fn pushed(s: &Store) -> Vec<String> {
    let set_time = "2099-01-01T09:00:00Z".parse().unwrap();
    let owed = shared(s, async |tx| {
        outgoing::dispatch_due(tx, set_time, "UTC").await?;
        push::push_owed(tx).await
    })
    .await;
    let mut out = Vec::new();
    for o in owed.iter().filter(|o| !o.close) {
        let v: Value = serde_json::from_str(&o.message).unwrap();
        if o.tag.starts_with("later-digest:") {
            let lines = v["body"].as_str().unwrap().lines();
            out.extend(lines.map(|line| line.split_once(" - ").unwrap().1.to_owned()));
        } else {
            out.push(v["title"].as_str().unwrap().to_owned());
        }
    }
    out.sort();
    out
}
async fn reached(s: &Store, count: usize, when: &str) {
    let five: Vec<_> = FIVE.split('|').collect();
    let first = &five[..count];
    let mut sorted = first.to_vec();
    sorted.sort_unstable();
    assert!(listed(s).await == first, "list {when}");
    assert!(carded(s).await == first, "chat {when}");
    assert!(pushed(s).await == sorted, "push {when}");
}
fn early_zone() -> Tz {
    let hour = i64::from(DateTime::<Utc>::from(SystemTime::now()).hour());
    let ahead = (3 - hour).rem_euclid(24);
    let ahead = if ahead > 14 { ahead - 24 } else { ahead };
    format!("Etc/GMT{:+}", -ahead).parse().unwrap()
}

#[tokio::test]
async fn judgements_of_a_goal_session_reach_the_person_at_set_times_two_a_day_in_order() {
    let (db, s) = store("todo_ceiling_two").await;
    setup_beta_person(&db, &s, ZONE, 2).await;
    let u = "https://push.example/phone";
    let sub = shared(&s, async |tx| {
        push::push_subscribe(tx, u, &[4; 65], &[7; 16], None, None).await
    });
    sub.await;
    desk(&s, &[]).await;
    let mut replies = vec![plans()];
    for (id, what) in FIVE.split('|').enumerate() {
        replies.push(asks(id, what, true, None));
    }
    replies.push(says("Asked."));
    let m = Magpie::keyed(session, replies);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    asked_count(&s, 5).await;
    drop(c);
    reached(&s, 0, "as opened").await;
    let told = m.requests().last().unwrap().body.to_string();
    assert!(told.contains("at the next set time, or sooner when the goal has no other work"));

    let sched = [
        (1, 8, 59, 0, "before the first set time"),
        (1, 9, 0, 2, "at the first set time"),
        (1, 18, 0, 2, "at the second set time of the day"),
        (2, 9, 0, 4, "the next day"),
        (3, 18, 0, 5, "the day after"),
    ];
    for (days, h, m, want, label) in sched {
        show_held(&s, instant_at(ZONE, days, h, m)).await;
        reached(&s, want, label).await;
        if label == "at the first set time" {
            let s2 = Store::connect(&db.app_dsn(), 2).await.unwrap();
            show_held(&s2, instant_at(ZONE, 1, 9, 0)).await;
            reached(&s2, 2, "after a restart").await;
        }
    }
}

#[tokio::test]
async fn a_judgement_due_today_or_asked_in_the_persons_turn_and_a_plain_todo_are_shown_at_once() {
    let (db, s) = store("todo_ceiling_at_once").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let day = today(chrono_tz::UTC);
    let a2 = asks(2, "Order next week?", true, Some(day + Days::new(1)));
    let (a0, a1, a3) = (
        asks(0, "Pay the deposit today?", true, Some(day)),
        asks(1, "Measure the wall.", false, None),
        asks(3, "Keep the old top?", true, None),
    );
    let rep = vec![plans(), a0, a1, a2, says("Asked."), a3, says("Asked you.")];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    asked_count(&s, 3).await;
    post_goal(&c, goal, "Ask me about the top now.").await;
    asked_count(&s, 4).await;

    let (p, k) = ("Pay the deposit today?", "Keep the old top?");
    let shown = [p, "Measure the wall.", k];
    let mut list = listed(&s).await;
    list.sort();
    let mut expected = shown.to_vec();
    expected.sort_unstable();
    assert!(list == expected && carded(&s).await == shown);
}

#[tokio::test]
async fn immediate_judgements_from_told_or_sole_parked_task_bypass_ceiling() {
    let finish = async |s: &Store, z: Tz, g: GoalId| {
        assert!(listed(s).await == ["Which wood?"] && carded(s).await == ["Which wood?"]);
        insert_todo(s, held(Some(g), "Which finish?", &[])).await;
        show_held(s, instant_at(z, 0, 9, 0)).await;
        assert!(carded(s).await == ["Which wood?", "Which finish?"]);
    };
    let (db1, s1) = store("todo_ceiling_told").await;
    let z1 = early_zone();
    setup_beta_person(&db1, &s1, z1, 1).await;
    let (g1, _, _) = desk(&s1, &[one_task("Sand the legs")]).await;
    let t = (
        "call-tell".into(),
        "goal_tell".into(),
        json!({"goal": g1.0.to_string()}),
    );
    let (r0, a0) = (
        ("app", Reply::Calls(vec![t])),
        asks(0, "Which wood?", true, None),
    );
    let rep1 = vec![r0, ("app", text("Passed on.")), a0, says("Asked.")];
    let m1 = Magpie::keyed(session, rep1);
    let c1 = Core::start_with_args(&db1, &m1, GOAL_DRIVER_ON);
    post_app(&c1, "Ask me which wood the desk gets.").await;
    asked_count(&s1, 1).await;
    drop(c1);
    finish(&s1, z1, g1).await;

    let (db2, s2) = store("todo_ceiling_only").await;
    let z2 = early_zone();
    setup_beta_person(&db2, &s2, z2, 1).await;
    let (only, _, _) = desk(&s2, &[one_task("Cut the top")]).await;
    goal_stop(&s2, only, "runs").await;
    answered(&s2, only).await;
    let m2 = Magpie::keyed(session, vec![asks_on(1, "Which wood?"), says("Asked.")]);
    let c2 = Core::start_with_args(&db2, &m2, GOAL_DRIVER_ON);
    asked_count(&s2, 2).await;
    drop(c2);
    let told = m2.requests()[1].body.to_string();
    assert!(!told.contains("at the next set time"), "held: {told}");
    let (busy, _, _) = desk(&s2, &[one_task("Sand the legs")]).await;
    finish(&s2, z2, busy).await;
}

#[tokio::test]
async fn a_held_todo_parks_its_task_and_the_goals_other_task_starts() {
    let (db, s) = store("todo_ceiling_parks").await;
    let (goal, _, tasks) = desk(&s, &[one_task("Cut the top"), one_task("Sand the legs")]).await;
    let new = NewTodo {
        task: Some(tasks[0]),
        ..held(Some(goal), "Which wood?", &[])
    };
    insert_todo(&s, new).await;
    let m = Magpie::start(vec![]);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    until("other task", async || runs(&s, tasks[1]).await == 1).await;
    assert!(runs(&s, tasks[0]).await == 0);
    drop(c);
}

#[tokio::test]
async fn a_held_judgement_asked_again_to_be_shown_at_once_is_and_leaves_the_days_ceiling_whole() {
    let (db, s) = store("todo_ceiling_again").await;
    let zone = early_zone();
    setup_beta_person(&db, &s, zone, 1).await;
    let (goal, _, _) = desk(&s, &[]).await;
    let day = today(zone);
    let options = ["oak".to_owned(), "ash".to_owned()];
    let top = insert_todo(&s, held(None, "Which top?", &options)).await;
    let uq = "UPDATE goals.goals SET wakes = 1 WHERE goal_id = $1";
    exec(&s, uq, &[&goal.0]).await;
    let same = json!({"what": "Which top, then?", "why": "The order waits on it.", "judgement": true,
        "options": options, "same_as": top.0.to_string(), "due": day.to_string()});
    let (a0, a1) = (
        asks(0, "Pay the deposit?", true, None),
        asks(1, "Pay the deposit?", true, Some(day)),
    );
    let g = ("goal", call("call-2", "todo_open", same));
    let (a3, a4, a5) = (
        asks(3, "Keep the old top?", true, None),
        asks(4, "Which wood?", true, None),
        asks(5, "Which finish?", true, None),
    );
    let a6 = asks(6, "Keep the old top?", true, None);
    let (s1, s2) = (says("Asked."), says("Asked you."));
    let rep = vec![plans(), a0, a1, g, a3, a4, a5, s1, a6, s2];
    let m = Magpie::keyed(session, rep);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    asked_count(&s, 5).await;
    let told = m.requests()[2].body.to_string();
    assert!(told.contains("at the next set time"));
    let mut at_once = vec!["Which top?", "Pay the deposit?"];
    let mut list = listed(&s).await;
    list.sort();
    assert!(carded(&s).await == at_once && list == ["Pay the deposit?", "Which top?"]);

    post_goal(&c, goal, "Ask me about the old top now.").await;
    asked_count(&s, 5).await;
    drop(c);
    at_once.push("Keep the old top?");
    assert!(carded(&s).await == at_once && listed(&s).await.len() == 3);

    let nine = instant_at(zone, 0, 9, 0);
    at_once.push("Which wood?");
    for when in ["at the set time", "a second time"] {
        show_held(&s, nine).await;
        let (cs, ls) = (carded(&s).await, listed(&s).await);
        assert!(cs == at_once && ls.len() == 4, "chat {when}");
    }
}

#[tokio::test]
async fn a_held_judgement_is_shown_by_the_pass_once_its_goals_other_task_has_ended() {
    let (db, s) = store("todo_ceiling_idle").await;
    let mut cut = one_task("Cut the top");
    cut.after = vec![1];
    let (goal, _, tasks) = desk(&s, &[one_task("Sand the legs"), cut]).await;
    answered(&s, goal).await;
    let m = Magpie::keyed(session, vec![asks_on(2, "Which wood?"), says("Asked.")]);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    asked_count(&s, 2).await;
    until("other task", async || runs(&s, tasks[0]).await == 1).await;
    drop(c);
    let early = instant_at(chrono_tz::UTC, 0, 0, 0);
    show_held(&s, early).await;
    assert!(listed(&s).await.is_empty(), "shown while queued");

    let agent = AgentId::new(AGENT);
    let lease = Duration::from_secs(60);
    let cl = shared(&s, async |tx| {
        let mc = nodes::machine_invite(tx, "bench", &agent, "bench", lease)
            .await?
            .unwrap();
        goals::run_claim(tx, mc, &["claude".to_owned()], &[], lease).await
    });
    let cl = cl.await.expect("a queued run to claim");
    let end = goals::End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("Sanded."),
        head: None,
    };
    let fin = shared(&s, async |tx| {
        assert!(goals::run_end(tx, cl.run, cl.claim, end).await?);
        assert!(goals::run_check(tx, cl.run, Check::Proven).await?);
        Ok(())
    });
    fin.await;
    for when in ["after the other task ended", "a second time"] {
        show_held(&s, early).await;
        let (ls, cs) = (listed(&s).await, carded(&s).await);
        assert!(ls == ["Which wood?"] && cs == ["Which wood?"], "{when}");
    }
}

fn decision(what: &str, due: &str) -> Value {
    json!({"what": what, "why": WAIT, "recommend": EARLIER, "options": [EARLIER, LATER], "due": due})
}
fn scripted(app: Vec<Reply>, goal: Vec<Reply>, retry: Value) -> Magpie {
    let (mut app, mut goal) = (VecDeque::from(app), VecDeque::from(goal));
    Magpie::answering(move |req| {
        if let Some(todo) = held_by(req) {
            let mut r = retry.clone();
            r["same_as"] = json!(todo);
            return next_call("todo_open", r);
        }
        let q = if session(req) == "goal" {
            &mut goal
        } else {
            &mut app
        };
        q.pop_front().unwrap_or_else(|| text("Noted."))
    })
}
fn last(req: &Request) -> &Value {
    req.body["messages"].as_array().unwrap().last().unwrap()
}
fn held_by(req: &Request) -> Option<Uuid> {
    let res: Value = serde_json::from_str(last(req)["content"].as_str()?).ok()?;
    res["held"][0]["todo"].as_str()?.parse().ok()
}
fn result_of(m: &Magpie, of: &str, n: usize) -> Value {
    serde_json::from_str(last(&asked(m, of)[n])["content"].as_str().unwrap()).unwrap()
}
async fn cards(s: &Store, todo: Uuid) -> i64 {
    let q = "SELECT count(*) FROM talk.messages WHERE native->'ref'->>'id' = $1::uuid::text";
    scoped(s, async |tx| Ok(tx.query_one(q, &[&todo]).await?.get(0))).await
}
fn told_the_answer(m: &Magpie) {
    let reqs = m.requests();
    let req = reqs.iter().rfind(|r| session(r) == "app").unwrap();
    let words = format!("{WHAT} -> {LATER}");
    let ms = req.body["messages"].as_array().unwrap();
    let ok = |m: &Value| {
        let t = opening::text(m);
        m["role"] == "user" && t.contains("The person answered:") && t.contains(&words)
    };
    assert!(ms.iter().any(ok), "{ms:?}");
}
async fn todos(s: &Store) -> Vec<(Uuid, String, Option<String>, Option<Uuid>)> {
    let q = "SELECT todo_id, state, answer, goal_id FROM goals.todos ORDER BY created_at, todo_id";
    q_all(s, q, &[], |r| (r.get(0), r.get(1), r.get(2), r.get(3))).await
}
fn release_task(verb: &str, past: &str) -> NewTask {
    let mut t = new_task(&format!("{verb} the release"), Some("claude"), vec![]);
    t.done_when = format!("The release is {past}");
    t.brief = format!("{verb} the release on the date.");
    t
}
async fn twin_goal(s: &Store, held: &str) -> (GoalId, Uuid, TaskId) {
    let options = [EARLIER.to_owned(), LATER.to_owned()];
    let task = release_task("Book", "booked");
    let (goal, conv, tasks) = open_goal(s, GOAL, "Find each deadline.", &[task]).await;
    let opts = if held == WHAT { &options[..] } else { &[] };
    let new = NewTodo {
        why: WAIT,
        recommend: EARLIER,
        ..new_todo(Some(goal), Some(tasks[0]), held, opts)
    };
    insert_todo(s, new).await;
    (goal, conv, tasks[0])
}
async fn answer(c: &Core, todo: Uuid, body: Value) {
    assert!(answer_item(c, todo, &body).await.0 == StatusCode::OK);
}
async fn todo_by_what(s: &Store, what: &str) -> Uuid {
    q1(
        s,
        "SELECT todo_id FROM goals.todos WHERE what = $1",
        &[&what],
    )
    .await
}
async fn decision_row(s: &Store) -> (Uuid, Option<Uuid>, Option<Uuid>, bool) {
    let q = "SELECT todo_id, goal_id, task_id, judgement FROM goals.todos WHERE what = $1";
    shared(s, async |tx| {
        let r = tx.query_one(q, &[&WHAT]).await?;
        Ok((r.get(0), r.get(1), r.get(2), r.get(3)))
    })
    .await
}
async fn item_state(s: &Store, id: Uuid) -> String {
    one_id(s, "SELECT state FROM goals.items WHERE item_id = $1", id).await
}
async fn held_on_the_person(s: &Store, g: GoalId, t: TaskId) {
    until("waiting", async || {
        let st = shared(s, async |tx| goals::stand(tx, g).await)
            .await
            .unwrap();
        st.reading == Reading::Waiting && st.detail == [WHAT]
    })
    .await;
    assert!(item_state(s, t.0).await == "waiting" && runs(s, t).await == 0);
}
/// The run of `task` starts with `answer` in what its claim gives, apart from its brief (lina#573).
async fn starts_with_answer(s: &Store, task: TaskId, answer: &str) {
    let line = format!("{WHAT} -> {answer}");
    let brief: String = one_id(s, "SELECT brief FROM goals.runs WHERE task_id = $1", task.0).await;
    assert!(!brief.contains(&line), "{brief}");
    let given = shared(s, async |tx| goals::task_answers(tx, task).await).await;
    let given: Vec<String> = given
        .iter()
        .map(|a| format!("{} -> {}", a.question, a.answer))
        .collect();
    assert!(given.contains(&line), "{given:?}");
}
async fn answered_to_the_goal(s: &Store, m: &Magpie, goal: GoalId, task: TaskId) {
    let app_asked = asked(m, "app").len();
    // A run can queue while the previous turn is still running. Wait for a
    // completed turn at or after the answer, even if the queue briefly empties.
    until("released and settled", async || {
        if runs(s, task).await != 1 {
            return false;
        }
        let sql = "SELECT EXISTS (
            SELECT FROM talk.turns t JOIN goals.goals g USING (conversation_id)
            WHERE g.goal_id = $1 AND t.state = 'complete'
            AND t.created_at >= (SELECT state_at FROM goals.todos WHERE what = $2))
            AND NOT EXISTS (SELECT FROM talk.turns WHERE state IN ('queued', 'running'))";
        scoped(s, async |tx| {
            Ok(tx.query_one(sql, &[&goal.0, &WHAT]).await?.get(0))
        })
        .await
    })
    .await;
    starts_with_answer(s, task, LATER).await;
    let dq = "SELECT string_agg(sentence, '|') FROM goals.decisions WHERE goal_id = $1";
    let decided: String = one_id(s, dq, goal.0).await;
    assert!(decided.contains(&format!("{WHAT} -> {LATER}")), "{decided}");
    assert!(asked(m, "app").len() == app_asked);
    let sql = "SELECT count(DISTINCT t.turn_id), coalesce(string_agg(m.content, '' ORDER BY t.seq), '')
        FROM talk.turns t JOIN goals.goals g ON g.conversation_id = t.conversation_id
        JOIN talk.messages m ON m.turn_id = t.turn_id
        WHERE g.goal_id = $1 AND strpos(m.content, $2) > 0 AND t.created_at >= (SELECT state_at FROM goals.todos WHERE what = $3)";
    let wake = "Why you are woken: a to-do of this goal was answered";
    let (turns, digest): (i64, String) = scoped(s, async |tx| {
        let r = tx.query_one(sql, &[&goal.0, &wake, &WHAT]).await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert!(
        turns == 1 && digest.contains(&format!("{WHAT} -> {LATER}")),
        "{turns}: {digest}"
    );
}
async fn resolve_decision(s: &Store, c: &Core, m: &Magpie, g: GoalId, t: TaskId, todo: Uuid) {
    held_on_the_person(s, g, t).await;
    answer(c, todo, json!({"option": LATER})).await;
    answered_to_the_goal(s, m, g, t).await;
    post_app(c, "What did I decide?").await;
    told_the_answer(m);
}
fn twin_held(todo: Uuid, place: &str) -> Value {
    json!([{"todo": todo, "what": WHAT, "where": place}])
}

#[tokio::test]
async fn a_goal_naming_its_agents_decision_the_same_makes_it_the_goals_one_card() {
    let (db, s) = store("todo_twin_goal_second").await;
    let other = "Is the budget fixed?";
    let (goal, _, task) = twin_goal(&s, other).await;
    let mut agents = decision(WHAT, "2026-12-04");
    agents["judgement"] = json!(true);
    agents.as_object_mut().unwrap().remove("recommend");
    let mut goals = decision(RETITLED, "2026-12-05");
    (goals["task"], goals["recommend"]) = (json!(1), json!(LATER));
    let tell = next_call("goal_tell", json!({"goal": goal.0.to_string()}));
    let app = vec![next_call("todo_open", agents), tell, text("Left & told.")];
    let o = next_call("todo_open", goals.clone());
    let (s0, s1, s2) = (text("Waits."), text("Budget fixed."), text("Date set."));
    let g_rep = vec![o, s0, s1, s2];
    let m = scripted(app, g_rep, goals);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "Leave the release date to me, and book it once I pick.").await;
    wait_goal(&m, 3).await;

    let (todo, on_goal, on_task, judgement) = decision_row(&s).await;
    assert!((on_goal, on_task, judgement) == (Some(goal.0), Some(task.0), true));
    assert!(todos(&s).await.len() == 2 && cards(&s, todo).await == 1);
    let held_msg = twin_held(todo, "your conversation");
    let (r1, r2) = (result_of(&m, "goal", 1), result_of(&m, "goal", 2));
    assert!(r1["held"] == held_msg && r2 == json!({"todo": todo}));
    let oid = todo_by_what(&s, other).await;
    answer(&c, oid, json!({"text": "Yes."})).await;
    // The merged card is a judgement: the goal's own recommendation does not answer it (lina#114).
    resolve_decision(&s, &c, &m, goal, task, todo).await;
}

#[tokio::test]
async fn an_agent_naming_its_goals_decision_the_same_gets_the_goals_one_card() {
    let (db, s) = store("todo_twin_agent_second").await;
    let (goal, _, task) = twin_goal(&s, WHAT).await;
    let (todo, ..) = decision_row(&s).await;
    let mut agents = decision(RETITLED, "2026-12-04");
    agents["judgement"] = json!(true);
    agents.as_object_mut().unwrap().remove("recommend");
    let app = vec![
        next_call("todo_open", agents.clone()),
        text("The date is yours."),
    ];
    let m = scripted(app, vec![text("Date set.")], agents);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "Leave the release date to me.").await;

    assert!(decision_row(&s).await == (todo, Some(goal.0), Some(task.0), true));
    assert!(todos(&s).await.len() == 1 && cards(&s, todo).await == 0);
    let held_msg = twin_held(todo, &format!("goal \"{GOAL}\" ({}), task 1", goal.0));
    let (r1, r2) = (result_of(&m, "app", 1), result_of(&m, "app", 2));
    assert!(r1["held"] == held_msg && r2 == json!({"todo": todo}));
    resolve_decision(&s, &c, &m, goal, task, todo).await;
}

#[tokio::test]
async fn an_answer_behind_a_goal_wake_gets_its_own_turn() {
    let (db, s) = store("todo_answer_behind_wake").await;
    let (goal, _, task) = twin_goal(&s, WHAT).await;
    let date = TodoId(todo_by_what(&s, WHAT).await);
    let budget = insert_todo(&s, new_todo(Some(goal), Some(task), "Budget fixed?", &[])).await;
    let m = Magpie::keyed(session, vec![says("Budget fixed."), says("Date set.")]);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);

    // Stop the driver after it takes the events lock but before it stamps the budget turn.
    let gate = owner(&db).await;
    gate.batch_execute("BEGIN; LOCK TABLE talk.turns IN SHARE MODE")
        .await
        .unwrap();
    answer(&c, budget.0, json!({"text": "Yes."})).await;
    let blocked = "SELECT 1 FROM pg_locks WHERE relation = 'talk.turns'::regclass
        AND mode = 'RowExclusiveLock' AND NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) LIMIT 1";
    tokio::time::timeout(Duration::from_secs(40), async {
        while gate.query_opt(blocked, &[]).await.unwrap().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("budget turn did not reach the gate");

    // Start the date transaction first. Only the driver can pass the events lock.
    shared(&s, async |tx| {
        tx.query_one("SELECT now()", &[]).await?;
        gate.batch_execute("COMMIT").await.unwrap();
        let result = goals::todo_answer(tx, date, goals::Answer::Option(LATER)).await?;
        assert_eq!(result, goals::Answered::Ended(vec![date]));
        Ok(())
    })
    .await;
    answered_to_the_goal(&s, &m, goal, task).await;
}

#[tokio::test]
async fn an_answer_releases_the_held_task_and_wakes_the_goal_once() {
    let (db, s) = store("todo_twin_wakes_once").await;
    let (goal, _, task) = twin_goal(&s, WHAT).await;
    let (todo, ..) = decision_row(&s).await;
    let m = Magpie::keyed(session, vec![("goal", text("The date is set."))]);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    held_on_the_person(&s, goal, task).await;
    answer(&c, todo, json!({"option": LATER})).await;
    answered_to_the_goal(&s, &m, goal, task).await;
}

#[tokio::test]
async fn different_and_judgement_retitled_decisions_follow_open_and_rest_rules() {
    let (db1, s1) = store("todo_twin_different").await;
    let mut other = decision(RETITLED, "2026-12-05");
    other["different"] = json!(true);
    let o1 = next_call("todo_open", decision(WHAT, "2026-12-04"));
    let m1 = Magpie::start(vec![o1, next_call("todo_open", other), text("Two dates.")]);
    let c1 = Core::start(&db1, &m1);
    post_app(&c1, "Leave both release dates to me.").await;
    let rows1 = todos(&s1).await;
    assert!(rows1.len() == 2);
    let sq = "SELECT same_as FROM goals.todos WHERE todo_id = $1";
    for (todo, state, ..) in &rows1 {
        let same: Option<Uuid> = one_id(&s1, sq, *todo).await;
        assert!(state == "open" && cards(&s1, *todo).await == 1 && same.is_none());
    }

    let (db2, s2) = store("todo_twin_judgement").await;
    let mut judged = decision(RETITLED, "2026-12-05");
    judged["judgement"] = json!(true);
    judged.as_object_mut().unwrap().remove("recommend");
    let o2 = next_call("todo_open", decision(WHAT, "2026-12-04"));
    let app2 = vec![o2, next_call("todo_open", judged.clone()), text("Yours.")];
    let m2 = scripted(app2, vec![], judged);
    let c2 = Core::start(&db2, &m2);
    post_app(&c2, "Leave the release date to me.").await;
    let [(todo, ..)] = <[_; 1]>::try_from(todos(&s2).await).unwrap();
    let (st, refusal) = answer_item(&c2, todo, &json!({"rest": "as_recommended"})).await;
    assert!(st == StatusCode::BAD_REQUEST && refusal["error"]["code"] == "judgement");
    let [(_, state, ..)] = <[_; 1]>::try_from(todos(&s2).await).unwrap();
    assert!(state == "open");
}

#[tokio::test]
async fn an_answer_to_one_of_two_goals_same_decisions_ends_both() {
    let (db, s) = store("todo_twin_answer").await;
    let agent = AgentId::new(AGENT);
    let options = [EARLIER.to_owned(), LATER.to_owned()];
    let g0 = open_goal(&s, GOAL, "", &[]).await.0;
    let g1 = open_goal(&s, "발매 홍보 일정 조사", "", &[]).await.0;
    let (first, second) = shared(&s, async |tx| {
        let opts = &options;
        let new = |g: GoalId, w| NewTodo {
            why: WAIT,
            recommend: EARLIER,
            ..new_todo(Some(g), None, w, opts)
        };
        let first = goals::todo_open(tx, &agent, new(g0, WHAT)).await?.unwrap();
        let Same::Opened(second) = goals::todo_same(tx, &agent, first, new(g1, RETITLED)).await?
        else {
            panic!()
        };
        Ok((first, second))
    })
    .await;
    let sq = "SELECT same_as FROM goals.todos WHERE todo_id = $1";
    let linked: Option<Uuid> = one_id(&s, sq, second.0).await;
    assert!(linked == Some(first.0));
    let m = Magpie::start(vec![]);
    let c = Core::start(&db, &m);

    answer(&c, second.0, json!({"option": LATER})).await;
    let ts = todos(&s).await;
    assert!(ts.len() == 2);
    for (_, st, ans, _) in &ts {
        assert!((st.as_str(), ans.as_deref()) == ("done", Some(LATER)));
    }
    let dq = "SELECT goal_id, sentence, todo_id FROM goals.decisions";
    let mut decided: Vec<(Uuid, String, Uuid)> =
        q_all(&s, dq, &[], |r| (r.get(0), r.get(1), r.get(2))).await;
    decided.sort();
    let e0 = (g0.0, format!("{WHAT} -> {LATER}"), first.0);
    let e1 = (g1.0, format!("{RETITLED} -> {LATER}"), second.0);
    let mut expected = vec![e0, e1];
    expected.sort();
    assert!(decided == expected);
}

#[tokio::test]
async fn a_decision_two_tasks_of_a_goal_wait_on_is_one_todo_for_each_task_and_one_answer() {
    let (db, s) = store("todo_twin_two_tasks").await;
    let agent = AgentId::new(AGENT);
    let other = "Is the budget fixed?";
    let (goal, _, first) = twin_goal(&s, WHAT).await;
    let second = shared(&s, async |tx| {
        let t = release_task("Announce", "announced");
        let task = goals::plan_change(tx, goal, &[t], &[]).await?[0];
        let mut new = new_todo(Some(goal), Some(task), other, &[]);
        new.why = "The announcement waits on it.";
        new.recommend = "Yes";
        goals::todo_open(tx, &agent, new).await?;
        Ok(task)
    })
    .await;
    let mut goals = decision(RETITLED, "2026-12-05");
    goals["task"] = json!(2);
    let tell = next_call("goal_tell", json!({"goal": goal.0.to_string()}));
    let go = next_call("todo_open", goals.clone());
    let (r_app, r_goal) = (vec![tell, text("Told.")], vec![go, text("Waits too.")]);
    let m = scripted(r_app, r_goal, goals);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_app(&c, "The announcement waits on the release date as well.").await;
    wait_goal(&m, 3).await;
    let oid = todo_by_what(&s, other).await;
    answer(&c, oid, json!({"text": "Yes."})).await;

    // The goal's own question went ahead at once, so its task starts; the first still waits for the person.
    until("the goal's task started", async || {
        runs(&s, second).await == 1
    })
    .await;
    assert!(item_state(&s, first.0).await == "waiting" && runs(&s, first).await == 0);
    let sql = "SELECT todo_id, task_id, same_as FROM goals.todos WHERE cardinality(options) > 0 ORDER BY created_at, todo_id";
    let rows: Vec<(Uuid, Uuid, Option<Uuid>)> =
        q_all(&s, sql, &[], |r| (r.get(0), r.get(1), r.get(2))).await;
    let links: Vec<_> = rows.iter().map(|r| (r.1, r.2)).collect();
    assert!(links == [(first.0, None), (second.0, Some(rows[0].0))]);

    answer(&c, rows[0].0, json!({"option": LATER})).await;
    for task in [first, second] {
        until("released", async || runs(&s, task).await == 1).await;
    }
    let sq = "SELECT state FROM goals.todos WHERE todo_id = $1";
    for (todo, ..) in &rows {
        assert!(one_id::<String>(&s, sq, *todo).await == "done");
    }
}

#[tokio::test]
async fn an_agents_judgement_with_choices_opens_holds_its_twin_and_is_told_when_answered() {
    let (db, s) = store("todo_twin_no_recommendation").await;
    let open = json!({"what": WHAT, "why": WAIT, "options": [EARLIER, LATER], "judgement": true});
    let r0 = next_call("todo_open", open.clone());
    let mut replies = VecDeque::from([r0, next_call("todo_open", open), text("Left.")]);
    let m = Magpie::answering(move |_| replies.pop_front().unwrap_or_else(|| text("Noted.")));
    let c = Core::start(&db, &m);
    post_app(&c, "Leave the release date to me.").await;

    let (todo, ..) = decision_row(&s).await;
    let held_msg = twin_held(todo, "your conversation");
    assert!(todos(&s).await.len() == 1 && result_of(&m, "app", 2)["held"] == held_msg);
    let read = read_item(&c, todo).await;
    assert!(read["todo"]["opened_by"] == "agent" && read["todo"].get("recommend").is_none());
    assert!(read["todo"]["options"] == json!([EARLIER, LATER]));

    answer(&c, todo, json!({"option": LATER})).await;
    until("told", async || asked(&m, "app").len() == 4).await;
    let reqs = m.requests();
    let words = format!("My answer to \"{WHAT}\": {LATER}");
    let ms = reqs.last().unwrap().body["messages"].as_array().unwrap();
    let ok = |m: &Value| m["role"] == "user" && opening::text(m).contains(&words);
    assert!(ms.iter().any(ok), "{ms:?}");
}

async fn decided(s: &Store, todo: TodoId) -> Vec<(String, String, Option<String>)> {
    let q =
        "SELECT origin, sentence, why FROM goals.decisions WHERE todo_id = $1 ORDER BY decision_id";
    shared(s, async |tx| {
        let rows = tx.query(q, &[&todo.0]).await?;
        Ok(rows
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    })
    .await
}

#[tokio::test]
async fn a_question_nobody_answers_goes_ahead_once_on_its_recommendation_and_the_gate_never_does() {
    let (db, s) = store("todo_default").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The order waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let at = SystemTime::now() + Duration::from_secs(300);
    shared(&s, async |tx| goals::todo_wait(tx, todo, at).await).await;
    let state = "SELECT state, answer, ended_by FROM goals.todos WHERE todo_id = $1";
    let ended = |s: &Store| {
        let s = s.clone();
        async move {
            shared(&s, async |tx| {
                let r = tx.query_one(state, &[&todo.0]).await?;
                Ok((
                    r.get::<_, String>(0),
                    r.get::<_, Option<String>>(1),
                    r.get::<_, Option<String>>(2),
                ))
            })
            .await
        }
    };

    goals::go_ahead(&s, DateTime::from(at - Duration::from_secs(1))).await;
    assert_eq!(
        ended(&s).await.0,
        "open",
        "went ahead before its wait was over"
    );
    goals::go_ahead(&s, DateTime::from(at)).await;
    assert_eq!(
        ended(&s).await,
        ("done".into(), Some("Oak".into()), Some("core".into()))
    );
    // After a restart the same question is not ended again.
    let again = Store::connect(&db.app_dsn(), 2).await.unwrap();
    goals::go_ahead(&again, DateTime::from(at + Duration::from_secs(3600))).await;
    let rows = decided(&s, todo).await;
    assert_eq!(
        rows,
        [(
            "default".into(),
            "Which wood? -> Oak".into(),
            Some("nobody answered".into())
        )]
    );

    // The gate waits for the person: the store takes no time on an approval card or a matching of accounts.
    let waits = |new: NewTodo<'static>, approval: bool| {
        let s = s.clone();
        async move {
            s.shared(async |tx| {
                let todo = goals::todo_open(tx, &AgentId::new(AGENT), new)
                    .await?
                    .unwrap();
                if approval {
                    goals::todo_approval(
                        tx,
                        todo,
                        FORCE_PUSH,
                        &json!({"target": "git push --force"}),
                    )
                    .await?;
                }
                goals::todo_wait(tx, todo, SystemTime::now()).await
            })
            .await
        }
    };
    static OPTS: [String; 0] = [];
    let approval = NewTodo {
        recommend: "approve",
        ..new_todo(None, None, "Force push?", &OPTS)
    };
    let linking = NewTodo {
        recommend: "Same",
        once_key: Some("linking"),
        ..new_todo(None, None, "Same person?", &OPTS)
    };
    assert!(
        waits(approval, true).await.is_err(),
        "an approval card took a time"
    );
    assert!(
        waits(linking, false).await.is_err(),
        "a matching of accounts took a time"
    );
}

#[tokio::test]
async fn a_goal_goes_on_with_its_recommendation_at_once_and_a_later_different_answer_corrects_it() {
    let (db, s) = store("todo_default_goal").await;
    let sub = shared(&s, async |tx| {
        push::push_subscribe(
            tx,
            "https://push.example/phone",
            &[4; 65],
            &[7; 16],
            None,
            None,
        )
        .await
    });
    sub.await;
    let (_goal, _, _) = desk(&s, &[]).await;
    insert_todo(&s, new_todo(None, None, "Which finish?", &[])).await;
    let ask = json!({"what": "Which wood?", "why": "The order waits on it.", "options": ["Oak", "Pine"], "recommend": "Oak"});
    let replies = vec![
        plans(),
        ("goal", call("call-ask", "todo_open", ask)),
        says("Going on with oak."),
        says("Switching to pine."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    asked_count(&s, 2).await;
    let todo = TodoId(todo_by_what(&s, "Which wood?").await);
    let told = asked(&m, "goal").last().unwrap().body.to_string();
    assert!(told.contains(r#"\"go_on_with\":\"Oak\""#), "{told}");
    let open: String = one_id(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        todo.0,
    )
    .await;
    assert_eq!(open, "open", "the question is no longer open");
    assert_eq!(decided(&s, todo).await[0].0, "default");
    // It went ahead as it was asked, so it never waits on the person and no push is owed for it (lina#787): only the
    // other question does. Its card is still read and answered below.
    assert_eq!(listed(&s).await, ["Which finish?"]);
    assert_eq!(pushed(&s).await, ["Which finish?"]);
    // The app reads that it went ahead, so its card can say so and stay answerable (lina#709).
    assert_eq!(read_item(&c, todo.0).await["todo"]["went_ahead"], true);

    let goal_turns = asked(&m, "goal").len();
    answer(&c, todo.0, json!({"option": "Pine"})).await;
    until("the person's answer did not reach the goal", async || {
        asked(&m, "goal").len() > goal_turns
    })
    .await;
    let corrected = read_item(&c, todo.0).await;
    assert_eq!(
        (
            &corrected["todo"]["went_ahead"],
            &corrected["todo"]["answer"]
        ),
        (&json!(false), &json!("Pine")),
        "{corrected}"
    );
    assert!(
        asked(&m, "goal")
            .last()
            .unwrap()
            .body
            .to_string()
            .contains("Pine")
    );
    let rows = decided(&s, todo).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[1].0.as_str(), rows[1].2.as_deref()),
        ("person", Some("corrects the default: Oak"))
    );
}

/// A core with the goal driver that knows the owner's device.
fn owned_core(db: &Database, m: &Magpie, name: &str) -> Core {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-owner"));
    fs::create_dir_all(&dir).unwrap();
    let owned = owner_args(&dir);
    let mut args = GOAL_DRIVER_ON.to_vec();
    args.extend(owned.iter().map(String::as_str));
    Core::start_with_args(db, m, &args)
}

async fn set_hold(core: &Core, todo: Uuid, hold: bool) {
    let r = client()
        .post(format!("{}/goals/items/{todo}/hold", api(core)))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&json!({"hold": hold}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}
/// Waits for the `count`th turn of the goal's session that was opened for `why`.
async fn woken(m: &Magpie, why: &str, count: usize) {
    let why = format!("Why you are woken: {why}");
    until(&why, async || {
        let turns = asked(m, "goal");
        let told = turns
            .iter()
            .filter(|r| opening::text(last(r)).contains(&why));
        told.count() >= count
    })
    .await;
}

#[tokio::test]
async fn a_hold_stops_a_goal_that_went_ahead_through_a_restart_until_the_persons_answer() {
    let name = "todo_hold_goal";
    let (db, s) = store(name).await;
    let (goal, _, _) = desk(&s, &[]).await;
    let ask = json!({"what": "Which wood?", "why": "The order waits on it.", "options": ["Oak", "Pine"], "recommend": "Oak"});
    let replies = vec![
        plans(),
        ("goal", call("call-ask", "todo_open", ask.clone())),
        says("Going on with oak."),
        says("I will wait for the wood."),
        says("Going on with oak again."),
        says("Waiting again."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = owned_core(&db, &m, name);
    asked_count(&s, 1).await;
    let todo = todo_by_what(&s, "Which wood?").await;
    assert_eq!(read_item(&c, todo).await["todo"]["went_ahead"], true);

    set_hold(&c, todo, true).await;
    woken(&m, "The person put \"Which wood?\" on hold.", 1).await;
    set_hold(&c, todo, false).await;
    woken(&m, "The person lifted the hold on \"Which wood?\"", 1).await;
    assert_eq!(read_item(&c, todo).await["todo"]["went_ahead"], true);
    set_hold(&c, todo, true).await;
    woken(&m, "The person put \"Which wood?\" on hold.", 2).await;
    asked_count(&s, 1).await;
    drop(c);

    // After the restart the agent asks again and tries to settle it itself: neither ends the hold.
    let mut again = ask;
    again["same_as"] = json!(todo);
    let settle = json!({"todo": todo, "answer": "Oak is in stock.", "source": "evidence"});
    let replies = vec![
        ("goal", call("call-again", "todo_open", again)),
        ("goal", call("call-close", "todo_close", settle)),
        says("Still waiting for the wood."),
        says("Switching to pine."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = owned_core(&db, &m, name);
    post_goal(&c, goal, "How is the desk going?").await;
    let last = asked(&m, "goal").pop().unwrap();
    let asked_again = tool_result(&last, "call-again");
    assert!(
        asked_again.get("go_on_with").is_none() && asked_again["on_hold"].is_string(),
        "{asked_again}"
    );
    let refused = result_text(&last, "call-close");
    assert!(refused.contains("on hold"), "{refused}");
    let item = read_item(&c, todo).await;
    assert_eq!(
        (
            &item["state"],
            &item["on_person"],
            &item["todo"]["on_hold"],
            &item["todo"]["went_ahead"]
        ),
        (&json!("waiting"), &json!(true), &json!(true), &json!(false)),
        "{item}"
    );

    answer(&c, todo, json!({"option": "Pine"})).await;
    let item = read_item(&c, todo).await;
    assert_eq!(item["todo"]["answer"], "Pine", "{item}");
    assert!(item["todo"].get("on_hold").is_none(), "{item}");
    let rows = decided(&s, TodoId(todo)).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[1].0.as_str(), rows[1].2.as_deref()),
        ("person", Some("corrects the default: Oak"))
    );
}

/// The to-dos whose notification the person is still owed, once for each notification.
async fn owed(s: &Store) -> Vec<String> {
    let sql = "SELECT item_id FROM public.outgoing
        WHERE item_kind = 'todo' AND state <> 'dropped' AND resolved_at IS NULL ORDER BY item_id";
    q_all(s, sql, &[], |r| r.get(0)).await
}

#[tokio::test]
async fn a_decision_on_hold_asked_for_another_task_or_goal_waits_there_too_and_only_new_cards_notify()
 {
    let (db, s) = store("todo_hold_same").await;
    let parts = [one_task("Cut the legs"), one_task("Cut the lid")];
    let (goal, _, tasks) = desk(&s, &parts).await;
    let (shelf, _, _) = open_goal(&s, "Build the shelf", "do it well", &[]).await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let wood = NewTodo {
        why: "The order waits on it.",
        recommend: "Oak",
        ..new_todo(Some(goal), Some(tasks[0]), "Which wood?", &woods)
    };
    let first = insert_todo(&s, wood).await;
    let hold =
        async |todo, hold| shared(&s, async |tx| goals::todo_hold(tx, todo, hold).await).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, first, "Which wood?", "Oak").await
    })
    .await;
    assert_eq!(hold(first, true).await, HoldSet::Changed(Some(goal)));

    let ask = |what: &str, more: Value| {
        let mut args = json!({"what": what, "why": "The order waits on it.", "options": ["Oak", "Pine"], "recommend": "Oak"});
        let fields = args.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        args
    };
    let lid = ask(
        "Which wood for the lid?",
        json!({"task": 2, "same_as": first.0}),
    );
    let board = ask("Which wood for the shelf?", json!({"same_as": first.0}));
    let changed = ask("Which wood?", json!({"options": ["Oak", "Walnut"]}));
    let lid_changed = ask(
        "Which wood for the lid?",
        json!({"task": 2, "options": ["Oak", "Pine", "Ash"]}),
    );
    let replies = vec![
        ("goal", call("call-lid", "todo_open", lid)),
        says("Waiting."),
        ("goal", call("call-shelf", "todo_open", board)),
        says("Waiting."),
        ("goal", call("call-changed", "todo_open", changed)),
        says("Waiting."),
        ("goal", call("call-lid-changed", "todo_open", lid_changed)),
        says("Waiting."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start(&db, &m);
    let mut cards = Vec::new();
    for (of, id) in [
        (goal, "call-lid"),
        (shelf, "call-shelf"),
        (goal, "call-changed"),
        (goal, "call-lid-changed"),
    ] {
        post_goal(&c, of, "What do you need from me?").await;
        let out = tool_result(asked(&m, "goal").last().unwrap(), id);
        assert!(
            out.get("go_on_with").is_none() && out["on_hold"].is_string(),
            "{id}: {out}"
        );
        cards.push(TodoId(out["todo"].as_str().unwrap().parse().unwrap()));
    }
    let [lid, board, again, lid_again] = cards[..] else {
        panic!()
    };
    assert!(again == first && lid_again == lid && lid != first && board != first);
    // The person has not seen the new cards, so each notifies them once, also the one asked again before its
    // notification went out. The first card asked again adds nothing.
    let mut new_cards = vec![lid.0.to_string(), board.0.to_string()];
    new_cards.sort();
    assert_eq!(
        owed(&s).await,
        new_cards,
        "exactly the new cards notify the person"
    );

    // Each card has its own hold. Once the first is lifted, the person still sees the others on hold and waiting for them,
    // and "all the rest as recommended" leaves them.
    assert_eq!(hold(first, false).await, HoldSet::Changed(Some(goal)));
    answer(&c, first.0, json!({"rest": "as_recommended"})).await;
    for todo in [lid, board] {
        let item = read_item(&c, todo.0).await;
        assert_eq!(
            (&item["todo"]["on_hold"], &item["on_person"]),
            (&json!(true), &json!(true)),
            "{item}"
        );
    }
    // The shelf's never went ahead, so its wait starts. One answer ends both.
    assert_eq!(hold(board, false).await, HoldSet::Changed(None));
    let waits = "SELECT auto_at > now() FROM goals.todos WHERE todo_id = $1";
    assert!(one_id::<Option<bool>>(&s, waits, board.0).await == Some(true));
    answer(&c, lid.0, json!({"option": "Pine"})).await;
    for todo in [lid, board] {
        assert_eq!(read_item(&c, todo.0).await["todo"]["answer"], "Pine");
    }
}

#[tokio::test]
async fn words_the_agent_records_on_one_card_of_a_decision_leave_the_other_on_hold() {
    let (db, s) = store("todo_hold_one_card").await;
    let parts = [one_task("Cut the legs"), one_task("Cut the lid")];
    let (goal, _, tasks) = desk(&s, &parts).await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let wood = |task, what| NewTodo {
        why: "The order waits on it.",
        recommend: "Oak",
        ..new_todo(Some(goal), Some(task), what, &woods)
    };
    let legs = insert_todo(&s, wood(tasks[0], "Which wood?")).await;
    let lid = shared(&s, async |tx| {
        goals::went_ahead(tx, goal, legs, "Which wood?", "Oak").await?;
        goals::todo_hold(tx, legs, true).await?;
        let new = wood(tasks[1], "Which wood for the lid?");
        goals::todo_same(tx, &AgentId::new(AGENT), legs, new).await
    })
    .await;
    let Same::Opened(lid) = lid else {
        panic!("{lid:?}")
    };
    let close = json!({"todo": legs.0, "answer": "The legs are pine.", "source": "this_turn"});
    let replies = vec![
        ("goal", call("call-close", "todo_close", close)),
        says("Pine for the legs."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start(&db, &m);
    post_goal(&c, goal, "Pine for the legs, then.").await;
    let closed = tool_result(asked(&m, "goal").last().unwrap(), "call-close");
    assert_eq!(closed["closed"], json!(legs.0), "{closed}");
    let item = read_item(&c, lid.0).await;
    assert_eq!(
        (&item["state"], &item["todo"]["on_hold"]),
        (&json!("waiting"), &json!(true)),
        "words recorded on one card ended the other: {item}"
    );
}

#[tokio::test]
async fn a_question_on_hold_asked_again_as_a_judgement_is_off_hold_and_notifies_the_person() {
    let (db, s) = store("todo_hold_judgement").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let mut wood = new_todo(Some(goal), None, "Which wood?", &woods);
    (wood.why, wood.recommend) = ("The order waits on it.", "Oak");
    let todo = insert_todo(&s, wood).await;
    let set = shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await?;
        goals::todo_hold(tx, todo, true).await
    })
    .await;
    assert_eq!(set, HoldSet::Changed(Some(goal)));
    assert!(owed(&s).await.is_empty());

    let judged = json!({"what": "Which wood?", "why": "Walnut costs twice as much.", "options": ["Oak", "Walnut"], "judgement": true});
    let replies = vec![
        ("goal", call("call-judged", "todo_open", judged)),
        says("Waiting."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start(&db, &m);
    post_goal(&c, goal, "What do you need from me?").await;
    let out = tool_result(asked(&m, "goal").last().unwrap(), "call-judged");
    assert_eq!(out["todo"], json!(todo.0), "{out}");
    assert!(
        out.get("on_hold").is_none() && out.get("go_on_with").is_none(),
        "the agent is told to wait for a lifted hold: {out}"
    );
    // Reading the item counts as seeing it and ends its notification, so this comes first.
    assert_eq!(owed(&s).await, [todo.0.to_string()]);
    let item = read_item(&c, todo.0).await;
    assert!(item["todo"].get("on_hold").is_none(), "{item}");
}

#[tokio::test]
async fn an_agent_that_asks_again_without_and_then_with_a_recommendation_does_not_end_the_hold() {
    let (db, s) = store("todo_hold_two_calls").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let mut wood = new_todo(Some(goal), None, "Which wood?", &woods);
    (wood.why, wood.recommend) = ("The order waits on it.", "Oak");
    let todo = insert_todo(&s, wood).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await?;
        goals::todo_hold(tx, todo, true).await
    })
    .await;

    let bare = json!({"what": "Which wood?", "why": "Still open."});
    let again = json!({"what": "Which wood?", "why": "The order waits on it.", "options": ["Oak", "Pine"], "recommend": "Oak"});
    let replies = vec![
        ("goal", call("call-bare", "todo_open", bare)),
        says("Waiting."),
        ("goal", call("call-again", "todo_open", again)),
        says("Waiting."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start(&db, &m);
    for id in ["call-bare", "call-again"] {
        post_goal(&c, goal, "What do you need from me?").await;
        let out = tool_result(asked(&m, "goal").last().unwrap(), id);
        assert_eq!(out["todo"], json!(todo.0), "{out}");
        assert!(
            out.get("go_on_with").is_none() && out["on_hold"].is_string(),
            "the agent ended the person's hold: {id}: {out}"
        );
    }
    let item = read_item(&c, todo.0).await;
    assert_eq!(
        (&item["todo"]["on_hold"], &item["on_person"]),
        (&json!(true), &json!(true)),
        "{item}"
    );
}

#[tokio::test]
async fn a_judgement_asked_again_with_a_recommendation_does_not_count_as_gone_ahead() {
    let (_db, s) = store("todo_judgement_ahead").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let ask = |recommend, judgement| NewTodo {
        why: "The order waits on it.",
        recommend,
        judgement,
        ..new_todo(Some(goal), None, "Which wood?", &woods)
    };
    let todo = insert_todo(&s, ask("Oak", false)).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await?;
        for new in [ask("", true), ask("Oak", false)] {
            let again = goals::todo_ask_again(tx, &AgentId::new(AGENT), new).await?;
            assert_eq!(again, Some(todo));
        }
        Ok(())
    })
    .await;
    let ahead = "SELECT goals.went_ahead($1)";
    assert!(
        !one_id::<bool>(&s, ahead, todo.0).await,
        "a judgement counts as gone ahead"
    );
}

#[tokio::test]
async fn a_question_on_hold_merged_into_a_judgement_is_off_hold() {
    let (_db, s) = store("todo_hold_merged").await;
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let mut wood = new_todo(None, None, "Which wood?", &woods);
    (wood.why, wood.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, wood).await;
    let mut judged = new_todo(None, None, "Which wood, then?", &woods);
    (judged.why, judged.judgement) = ("It is the person's money.", true);
    let merged = shared(&s, async |tx| {
        goals::todo_wait(tx, todo, SystemTime::now() + Duration::from_secs(300)).await?;
        assert_eq!(
            goals::todo_hold(tx, todo, true).await?,
            HoldSet::Changed(None)
        );
        goals::todo_same(tx, &AgentId::new(AGENT), todo, judged).await
    })
    .await;
    assert_eq!(merged, Same::Merged(todo));
    let row = "SELECT judgement AND on_hold_since IS NULL AND auto_at IS NULL FROM goals.todos WHERE todo_id = $1";
    assert!(
        one_id::<bool>(&s, row, todo.0).await,
        "the judgement is still on hold"
    );
}

#[tokio::test]
async fn a_question_in_a_conversation_nobody_answers_in_time_goes_ahead_and_the_agent_goes_on_with_it()
 {
    let (db, s) = store("todo_default_chat").await;
    let reason = "Everyone is free on Friday.";
    let ask = json!({"question": "Which day?", "choices": ["Monday", "Friday"], "recommend": "Friday", "reason": reason});
    let replies = vec![
        next_call("clarify", ask),
        text("I asked."),
        text("Friday it is."),
    ];
    let m = Magpie::start(replies);
    let c = Core::launch(&db, &m, &[("LINA_QUESTION_WAIT_SECS", "1")], GOAL_DRIVER_ON);
    post_app(&c, "Book the meeting.").await;
    until("the question did not go ahead", async || {
        asked(&m, "app").len() == 3
    })
    .await;
    let row = "SELECT state, answer, ended_by FROM goals.todos WHERE what = 'Which day?'";
    let ended: (String, Option<String>, Option<String>) = shared(&s, async |tx| {
        Ok(tx
            .query_one(row, &[])
            .await
            .map(|r| (r.get(0), r.get(1), r.get(2)))?)
    })
    .await;
    assert_eq!(
        ended,
        ("done".into(), Some("Friday".into()), Some("core".into()))
    );
    let said = asked(&m, "app").last().unwrap().body.to_string();
    assert!(
        said.contains("Nobody answered") && said.contains("your recommendation: Friday"),
        "{said}"
    );
    // The card that went ahead reads so, and another option of the person's replaces the default (lina#709).
    let todo = todo_by_what(&s, "Which day?").await;
    let card = read_item(&c, todo).await;
    assert_eq!(card["todo"]["reason"], reason);
    assert_eq!(card["todo"]["went_ahead"], true);
    let (status, _) = answer_item(&c, todo, &json!({"option": "Monday"})).await;
    assert_eq!(status, StatusCode::OK);
    let corrected = read_item(&c, todo).await;
    assert_eq!(
        (
            &corrected["todo"]["went_ahead"],
            &corrected["todo"]["answer"],
            &corrected["todo"]["answered_by"]
        ),
        (&json!(false), &json!("Monday"), &json!("person")),
        "{corrected}"
    );
}

#[tokio::test]
async fn a_question_that_went_ahead_is_acted_on_after_a_restart() {
    let (db, s) = store("todo_default_restart").await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(None, None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let at = SystemTime::now();
    shared(&s, async |tx| goals::todo_wait(tx, todo, at).await).await;
    assert_eq!(goals::go_ahead(&s, DateTime::from(at)).await.len(), 1);

    let m = Magpie::start(vec![text("Oak it is.")]);
    let _core = Core::launch(&db, &m, &[], GOAL_DRIVER_ON);
    until("the recommendation was not acted on", async || {
        asked(&m, "app").len() == 1
    })
    .await;
    let said = asked(&m, "app")[0].body.to_string();
    assert!(said.contains("your recommendation: Oak"), "{said}");
}

#[tokio::test]
async fn a_question_merged_into_a_judgement_loses_its_recommendation_its_wait_and_its_pushed_choice()
 {
    let (_db, s) = store("todo_merge_into_judgement").await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut asked = new_todo(None, None, "Which wood?", &opts);
    (asked.why, asked.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, asked).await;
    shared(&s, async |tx| {
        goals::todo_wait(tx, todo, SystemTime::now() + Duration::from_secs(300)).await
    })
    .await;
    let attention = "SELECT count(*) FROM public.outgoing WHERE item_id = $1::uuid::text AND attention IS NOT NULL";
    assert_eq!(
        one_id::<i64>(&s, attention, todo.0).await,
        1,
        "the question's push carries no choice"
    );
    let mut judged = new_todo(None, None, "Which wood, then?", &opts);
    (judged.why, judged.judgement) = ("It is the person's money.", true);
    let merged = shared(&s, async |tx| {
        goals::todo_same(tx, &AgentId::new(AGENT), todo, judged).await
    })
    .await;
    assert!(matches!(merged, Same::Merged(t) if t == todo));
    let row = "SELECT judgement, recommend, auto_at IS NULL FROM goals.todos WHERE todo_id = $1";
    let got: (bool, String, bool) = shared(&s, async |tx| {
        let r = tx.query_one(row, &[&todo.0]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    })
    .await;
    assert_eq!(got, (true, String::new(), true));
    assert_eq!(
        one_id::<i64>(&s, attention, todo.0).await,
        0,
        "the judgement's push still recommends"
    );
}

/// A question that went ahead and was then asked as a judgement stays one when it is asked as an ordinary question
/// again (lina#2033): its old default does not come back, so it waits on the person and holds its task.
#[tokio::test]
async fn a_judgement_asked_again_with_a_recommendation_does_not_go_ahead_on_its_old_default() {
    let (db, s) = store("todo_judgement_old_default").await;
    // Both later tasks become ready at once when the first is done; only the second waits on the question.
    let after_first = |title: &str| NewTask {
        after: vec![1],
        ..one_task(title)
    };
    let plan = [
        one_task("Measure the room"),
        after_first("Cut the top"),
        after_first("Sand the legs"),
    ];
    let (goal, _, tasks) = desk(&s, &plan).await;
    let ask = |id: &str, options: &[&str], recommend: Option<&str>| {
        let mut args = json!({"what": "Which wood?", "why": "The cut waits on it.", "task": 2,
            "options": options, "judgement": recommend.is_none()});
        if let Some(recommend) = recommend {
            args["recommend"] = json!(recommend);
        }
        ("goal", call(id, "todo_open", args))
    };
    let replies = vec![
        ask("call-first", &["Oak", "Pine"], Some("Oak")),
        ask("call-judged", &["Oak", "Pine", "Ash"], None),
        ask("call-again", &["Oak", "Pine", "Birch"], Some("Oak")),
        says("Asked again."),
    ];
    let m = Magpie::keyed(session, replies);
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    post_goal(&c, goal, "Ask me which wood the desk gets.").await;
    asked_count(&s, 1).await;
    drop(c);
    let told = asked(&m, "goal").pop().unwrap();
    assert_eq!(tool_result(&told, "call-first")["go_on_with"], "Oak");
    let todo = todo_by_what(&s, "Which wood?").await;
    let again = tool_result(&told, "call-again");
    assert_eq!(again["todo"], todo.to_string(), "{again}");
    assert!(again.get("go_on_with").is_none(), "{again}");
    let origins: Vec<String> = decided(&s, TodoId(todo))
        .await
        .into_iter()
        .map(|d| d.0)
        .collect();
    assert_eq!(origins, ["default"]);

    let done = "UPDATE goals.tasks SET state = 'done' WHERE task_id = $1";
    exec(&s, done, &[&tasks[0].0]).await;
    let c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    // One pass queues every ready task in one transaction, so the held task had its chance once the other started.
    until("the other task", async || runs(&s, tasks[2]).await == 1).await;
    let item = read_item(&c, todo).await;
    let read = json!({
        "judgement": item["todo"]["judgement"],
        "went_ahead": item["todo"]["went_ahead"],
        "on_person": item["on_person"],
        "listed": listed(&s).await,
        "held_task_runs": runs(&s, tasks[1]).await,
    });
    let waits = json!({"judgement": true, "went_ahead": false, "on_person": true,
        "listed": ["Which wood?"], "held_task_runs": 0});
    assert_eq!(read, waits, "{item}");
}

/// An older card can be a judgement that still carries the recommendation it went ahead on. Merging a judgement or an
/// ordinary question into it clears that, so the card waits on the person again (lina#2033).
#[tokio::test]
async fn an_older_judgement_that_went_ahead_waits_again_once_a_question_is_merged_into_it() {
    let (_db, s) = store("todo_same_old_default").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    for (what, judgement) in [("Which wood?", true), ("Which stain?", false)] {
        let mut new = new_todo(Some(goal), None, what, &opts);
        (new.why, new.recommend) = ("The cut waits on it.", "Oak");
        let todo = insert_todo(&s, new).await;
        shared(&s, async |tx| {
            goals::went_ahead(tx, goal, todo, what, "Oak").await
        })
        .await;
        let judged = "UPDATE goals.todos SET judgement = true WHERE todo_id = $1";
        exec(&s, judged, &[&todo.0]).await;
        let read = async || {
            let item = shared(&s, async |tx| goals::item(tx, todo.0, Duration::ZERO).await).await;
            let item = serde_json::to_value(item.unwrap()).unwrap();
            json!([
                item["todo"]["judgement"],
                item["todo"]["went_ahead"],
                item["on_person"]
            ])
        };
        assert_eq!(read().await, json!([true, true, false]), "{what}");
        new.judgement = judgement;
        if judgement {
            new.recommend = "";
        }
        let merged = shared(&s, async |tx| {
            goals::todo_same(tx, &AgentId::new(AGENT), todo, new).await
        })
        .await;
        assert!(matches!(merged, Same::Merged(kept) if kept == todo));
        assert_eq!(read().await, json!([true, false, true]), "{what}");
    }
}

#[tokio::test]
async fn silence_never_settles_a_judgement_even_one_that_carries_a_recommendation_and_a_wait() {
    let (_db, s) = store("todo_default_tier").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Pay".to_owned(), "Wait".to_owned()];
    let mut new = new_todo(Some(goal), None, "Pay the deposit?", &opts);
    (new.why, new.recommend, new.judgement) = ("The order waits on it.", "Wait", true);
    let todo = insert_todo(&s, new).await;
    let at = SystemTime::now();
    shared(&s, async |tx| goals::todo_wait(tx, todo, at).await).await;
    goals::go_ahead(&s, DateTime::from(at)).await;
    let heard = shared(&s, async |tx| {
        goals::todo_default(tx, todo, goals::Ending::Heard).await
    })
    .await;
    assert!(heard.is_none(), "the person's next message ended it");
    let q = "SELECT state FROM goals.todos WHERE todo_id = $1";
    let state: String = one_id(&s, q, todo.0).await;
    assert_eq!(state, "open");
    assert!(decided(&s, todo).await.is_empty());
}

#[tokio::test]
async fn a_question_on_a_goal_asked_from_a_conversation_goes_ahead_in_the_goals_session() {
    let (_db, s) = store("todo_default_goal_from_chat").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let at = SystemTime::now();
    shared(&s, async |tx| goals::todo_wait(tx, todo, at).await).await;
    let turns = goals::go_ahead(&s, DateTime::from(at)).await;
    assert_eq!(turns.len(), 1, "no turn went on with the recommendation");
    // The core wrote these words, so no row of the turn is the person's, and the turn is told why it woke.
    let turn = turns[0].id;
    let speakers: Vec<(String, String)> = scoped(&s, async |tx| {
        let q = "SELECT speaker, content FROM talk.messages WHERE turn_id = $1 ORDER BY message_id";
        Ok(tx
            .query(q, &[&turn])
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    })
    .await;
    assert!(
        speakers.iter().all(|(speaker, _)| speaker != "owner"),
        "{speakers:?}"
    );
    assert!(
        speakers.iter().any(|(_, said)| said
            .contains("Why you are woken: Nobody answered \"Which wood?\" in time")
            && said.contains("your recommendation: Oak")),
        "{speakers:?}"
    );
}

#[tokio::test]
async fn a_goal_question_that_goes_ahead_lets_its_task_start_with_the_recommendation() {
    let (db, s) = store("todo_default_task").await;
    let (goal, _, task) = twin_goal(&s, WHAT).await;
    let (todo, ..) = decision_row(&s).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, TodoId(todo), WHAT, EARLIER).await
    })
    .await;
    let m = Magpie::keyed(session, vec![("goal", text("Going on."))]);
    let _c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    until("the task started", async || runs(&s, task).await == 1).await;
    starts_with_answer(&s, task, EARLIER).await;
    assert_eq!(
        item_state(&s, todo).await,
        "waiting",
        "the card stays open for the person"
    );
}

#[tokio::test]
async fn a_defaulted_question_asked_again_is_answered_on_its_new_card_not_the_old_one() {
    let (_db, s) = store("todo_default_asked_again").await;
    let key = format!("question:{}:day", Uuid::new_v4());
    let opts = ["Monday".to_owned(), "Tuesday".to_owned()];
    let ask = || {
        let mut n = new_todo(None, None, "Which day?", &opts);
        (n.recommend, n.once_key) = ("Monday", Some(key.as_str()));
        n
    };
    let old = insert_todo(&s, ask()).await;
    shared(&s, async |tx| {
        goals::todo_default(tx, old, goals::Ending::Heard)
            .await
            .map(|_| ())
    })
    .await;
    let new = insert_todo(&s, ask()).await;
    let answered = shared(&s, async |tx| {
        goals::todo_answer(tx, old, goals::Answer::Option("Tuesday")).await
    })
    .await;
    assert_eq!(answered, goals::Answered::NotOpen);
    let open: String = one_id(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        new.0,
    )
    .await;
    assert_eq!(open, "open");
}

#[tokio::test]
async fn a_question_that_goes_ahead_in_its_goal_stops_its_conversation_wait() {
    let (_db, s) = store("todo_default_wait_cleared").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let later = SystemTime::now() + Duration::from_secs(300);
    shared(&s, async |tx| {
        goals::todo_wait(tx, todo, later).await?;
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await
    })
    .await;
    let waits: bool = one_id(
        &s,
        "SELECT auto_at IS NOT NULL FROM goals.todos WHERE todo_id = $1",
        todo.0,
    )
    .await;
    assert!(
        !waits,
        "a question that went ahead in its goal still waits to go ahead again"
    );
}

#[tokio::test]
async fn a_question_the_person_answered_and_reopened_does_not_go_ahead_on_its_old_wait() {
    let (_db, s) = store("todo_default_reopened").await;
    let key = format!("question:{}:day", Uuid::new_v4());
    let opts = ["Monday".to_owned(), "Tuesday".to_owned()];
    let mut new = new_todo(None, None, "Which day?", &opts);
    (new.recommend, new.once_key) = ("Monday", Some(key.as_str()));
    let todo = insert_todo(&s, new).await;
    let at = SystemTime::now();
    shared(&s, async |tx| {
        goals::todo_wait(tx, todo, at).await?;
        goals::todo_answer(tx, todo, goals::Answer::Option("Tuesday")).await?;
        goals::todo_reopen(tx, todo).await.map(|_| ())
    })
    .await;
    assert!(goals::go_ahead(&s, DateTime::from(at)).await.is_empty());
    let state: String = one_id(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        todo.0,
    )
    .await;
    assert_eq!(
        state, "open",
        "the reopened question went ahead on its old wait"
    );
}

#[tokio::test]
async fn a_goal_whose_question_went_ahead_is_not_waiting_on_it() {
    let (_db, s) = store("todo_default_stand").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let reading = async || {
        shared(&s, async |tx| goals::stand(tx, goal).await)
            .await
            .unwrap()
            .reading
    };
    assert!(reading().await == Reading::Waiting);
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await
    })
    .await;
    assert!(
        reading().await == Reading::Running,
        "the goal still waits on a question that went ahead"
    );
}

#[tokio::test]
async fn a_goal_question_answered_and_reopened_holds_its_task_again() {
    let (db, s) = store("todo_default_reopened_task").await;
    let (goal, _, task) = twin_goal(&s, WHAT).await;
    let (todo, ..) = decision_row(&s).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, TodoId(todo), WHAT, EARLIER).await?;
        goals::todo_answer(tx, TodoId(todo), goals::Answer::Option(LATER)).await?;
        goals::todo_reopen(tx, TodoId(todo)).await.map(|_| ())
    })
    .await;
    let m = Magpie::keyed(session, vec![("goal", text("Going on."))]);
    let _c = Core::start_with_args(&db, &m, GOAL_DRIVER_ON);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        runs(&s, task).await,
        0,
        "the task started on a default the person replaced"
    );
}

#[tokio::test]
async fn a_question_revised_without_its_recommendation_holds_its_goal_again() {
    let (_db, s) = store("todo_default_revised").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await
    })
    .await;
    let reading = async || {
        shared(&s, async |tx| goals::stand(tx, goal).await)
            .await
            .unwrap()
            .reading
    };
    assert!(reading().await == Reading::Running);
    let mut plain = new_todo(Some(goal), None, "Which wood?", &[]);
    plain.why = "Only the person knows the wood.";
    let again = shared(&s, async |tx| {
        goals::todo_ask_again(tx, &AgentId::new(AGENT), plain).await
    })
    .await;
    assert_eq!(again, Some(todo));
    assert!(
        reading().await == Reading::Waiting,
        "a question revised without its recommendation still counts as gone ahead"
    );
}

#[tokio::test]
async fn a_question_asked_again_after_it_was_picked_as_due_keeps_its_new_wait() {
    let (_db, s) = store("todo_default_rechecked").await;
    let opts = ["Monday".to_owned(), "Tuesday".to_owned()];
    let mut new = new_todo(None, None, "Which day?", &opts);
    new.recommend = "Monday";
    let todo = insert_todo(&s, new).await;
    let now = SystemTime::now();
    shared(&s, async |tx| goals::todo_wait(tx, todo, now).await).await;
    let due = shared(&s, async |tx| {
        goals::todos_default_due(tx, DateTime::from(now)).await
    })
    .await;
    assert_eq!(due, [todo]);
    // Asked again between the pick and the lock: its wait starts over.
    let later = now + Duration::from_secs(300);
    shared(&s, async |tx| goals::todo_wait(tx, todo, later).await).await;
    let ended = shared(&s, async |tx| {
        goals::todo_default(tx, todo, goals::Ending::Due(DateTime::from(now))).await
    })
    .await;
    assert_eq!(
        ended, None,
        "a question went ahead on a wait it no longer has"
    );
    let state: String = one_id(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        todo.0,
    )
    .await;
    assert_eq!(state, "open");
}

#[tokio::test]
async fn a_goal_question_goes_ahead_once_when_its_session_went_ahead_after_the_pick() {
    let (_db, s) = store("todo_default_once").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let mut new = new_todo(Some(goal), None, "Which wood?", &opts);
    (new.why, new.recommend) = ("The cut waits on it.", "Oak");
    let todo = insert_todo(&s, new).await;
    let now = SystemTime::now();
    shared(&s, async |tx| goals::todo_wait(tx, todo, now).await).await;
    let due = shared(&s, async |tx| {
        goals::todos_default_due(tx, DateTime::from(now)).await
    })
    .await;
    assert_eq!(due, [todo]);
    // The goal's session asks it again between the pick and the lock, and goes ahead on it at once.
    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, todo, "Which wood?", "Oak").await
    })
    .await;
    shared(&s, async |tx| {
        goals::todo_default(tx, todo, goals::Ending::Due(DateTime::from(now))).await
    })
    .await;
    let q = "SELECT count(*) FROM goals.decisions WHERE todo_id = $1 AND origin = 'default'";
    assert_eq!(
        one_id::<i64>(&s, q, todo.0).await,
        1,
        "the question went ahead twice"
    );
    let state: String = one_id(
        &s,
        "SELECT state FROM goals.todos WHERE todo_id = $1",
        todo.0,
    )
    .await;
    assert_eq!(
        state, "open",
        "the card the goal session leaves open was ended"
    );
}

#[tokio::test]
async fn an_answered_decision_is_found_on_its_goal_only_and_never_for_a_judgement() {
    let (_db, s) = store("todo_answered_before").await;
    let (goal, _, _) = desk(&s, &[]).await;
    let (other, _, _) = open_goal(&s, "Paint the hall", "do it well", &[]).await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let ask = |what: &'static str, judgement: bool| {
        let mut n = new_todo(Some(goal), None, what, &opts);
        (n.why, n.recommend, n.judgement) = ("The cut waits on it.", "Oak", judgement);
        n
    };
    let wood = insert_todo(&s, ask("Which wood?", false)).await;
    let paid = insert_todo(&s, ask("Pay for the wood?", true)).await;
    shared(&s, async |tx| {
        goals::todo_answer(tx, wood, goals::Answer::Option("Pine")).await?;
        goals::todo_answer(tx, paid, goals::Answer::Option("Pine"))
            .await
            .map(|_| ())
    })
    .await;
    let agent = AgentId::new(AGENT);
    let reordered = ["Pine".to_owned(), "Oak".to_owned()];
    let found = |g: GoalId, what: &'static str, o: &'static [String]| {
        let (s, agent) = (&s, &agent);
        async move {
            shared(s, async |tx| {
                goals::todo_answered_before(tx, agent, goals::AskedIn::Goal(g), what, o).await
            })
            .await
        }
    };
    let o: &'static [String] = Box::leak(Box::new(reordered));
    assert_eq!(
        found(goal, "  which WOOD ", o).await,
        Some((wood, "Pine".to_owned()))
    );
    assert_eq!(
        found(other, "Which wood?", o).await,
        None,
        "another goal's answer was taken"
    );
    assert_eq!(
        found(goal, "Pay for the wood?", o).await,
        None,
        "a judgement took an earlier answer"
    );
    assert_eq!(found(goal, "Which wood for the legs?", o).await, None);
}

#[tokio::test]
async fn an_answered_decision_outside_goals_is_found_in_its_own_conversation_only() {
    let (_db, s) = store("todo_answered_in").await;
    let agent = AgentId::new(AGENT);
    let sql = "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
        VALUES (gen_random_uuid(), 'alpha', $1, 'You are alpha.') RETURNING conversation_id";
    let here: Uuid = scoped(&s, async |tx| {
        Ok(tx.query_one(sql, &[&"app"]).await?.get(0))
    })
    .await;
    let there: Uuid = scoped(&s, async |tx| {
        Ok(tx.query_one(sql, &[&"goal"]).await?.get(0))
    })
    .await;
    let opts = ["Oak".to_owned(), "Pine".to_owned()];
    let ask = |what: &'static str| {
        let mut n = new_todo(None, None, what, &opts);
        (n.why, n.recommend) = ("The cut waits on it.", "Oak");
        n
    };
    let wood = insert_todo(&s, ask("Which wood?")).await;
    let glue = insert_todo(&s, ask("Which glue?")).await;
    let nail = insert_todo(&s, ask("Which nail?")).await;
    let saw = insert_todo(&s, ask("Which saw?")).await;
    shared(&s, async |tx| {
        goals::todo_asked_in(tx, wood, here, true).await?;
        // Asked again in the same conversation, it stays there; asked again from another, it has no known one.
        goals::todo_asked_in(tx, wood, here, false).await?;
        goals::todo_asked_in(tx, glue, here, true).await?;
        goals::todo_asked_in(tx, glue, there, false).await?;
        goals::todo_asked_in(tx, saw, here, true).await?;
        for t in [wood, glue, nail] {
            goals::todo_answer(tx, t, goals::Answer::Option("Pine")).await?;
        }
        goals::todo_default(tx, saw, goals::Ending::Heard)
            .await
            .map(|_| ())
    })
    .await;
    let found = async |c: Uuid, what: &str, o: &[String]| {
        let asked_in = goals::AskedIn::Conversation(c);
        shared(&s, async |tx| {
            goals::todo_answered_before(tx, &agent, asked_in, what, o).await
        })
        .await
    };
    let reordered = ["Pine".to_owned(), "Oak".to_owned()];
    let changed = ["Oak".to_owned(), "Ash".to_owned()];
    assert_eq!(
        found(here, " which WOOD ", &reordered).await,
        Some((wood, "Pine".to_owned()))
    );
    assert_eq!(
        found(there, "Which wood?", &opts).await,
        None,
        "another conversation's answer was taken"
    );
    assert_eq!(
        found(here, "Which wood?", &changed).await,
        None,
        "an answer to other choices was taken"
    );
    for c in [here, there] {
        assert_eq!(
            found(c, "Which glue?", &opts).await,
            None,
            "an answer of no known conversation was taken"
        );
    }
    assert_eq!(
        found(here, "Which nail?", &opts).await,
        None,
        "an answer of no known conversation was taken"
    );
    assert_eq!(
        found(here, "Which saw?", &opts).await,
        None,
        "an answer by default was taken"
    );
    // The person's later answer corrects the default and counts; the same question answered again later is the latest.
    shared(&s, async |tx| {
        goals::todo_answer(tx, saw, goals::Answer::Option("Pine"))
            .await
            .map(|_| ())
    })
    .await;
    assert_eq!(
        found(here, "Which saw?", &opts).await,
        Some((saw, "Pine".to_owned()))
    );
    let again = insert_todo(&s, ask("Which saw?")).await;
    shared(&s, async |tx| {
        goals::todo_asked_in(tx, again, here, true).await?;
        goals::todo_answer(tx, again, goals::Answer::Option("Oak"))
            .await
            .map(|_| ())
    })
    .await;
    assert_eq!(
        found(here, "Which saw?", &opts).await,
        Some((again, "Oak".to_owned()))
    );
}

#[tokio::test]
async fn an_approval_card_or_a_matching_ended_on_its_recommendation_never_reads_as_gone_ahead() {
    let (_db, s) = store("todo_default_gate_read").await;
    let pay = ["Pay".to_owned(), "Wait".to_owned()];
    let decide = ["approve".to_owned(), "reject".to_owned()];
    let same = ["Same".to_owned(), "Not the same".to_owned()];
    let ended = async |new: NewTodo<'_>, approval: bool, by: Option<EndedBy>| {
        let s = s.clone();
        let read = s
            .shared(async |tx| {
                let todo = goals::todo_open(tx, &AgentId::new(AGENT), new)
                    .await?
                    .unwrap();
                if approval {
                    goals::todo_approval(
                        tx,
                        todo,
                        FORCE_PUSH,
                        &json!({"target": "git push --force"}),
                    )
                    .await?;
                }
                if let Some(by) = by {
                    goals::todo_close(tx, todo, Some(new.recommend), by, None).await?;
                }
                Ok(goals::item(tx, todo.0, Duration::ZERO).await?.unwrap())
            })
            .await
            .unwrap();
        serde_json::to_value(read).unwrap()["todo"]["went_ahead"].clone()
    };
    let question = NewTodo {
        recommend: "Pay",
        ..new_todo(None, None, "Pay?", &pay)
    };
    let approval = NewTodo {
        recommend: "approve",
        ..new_todo(None, None, "Force push?", &decide)
    };
    let linking = NewTodo {
        recommend: "Same",
        once_key: Some("linking"),
        ..new_todo(None, None, "Same person?", &same)
    };
    // The gate is answered by the person alone (lina#112), so its card never says it went ahead (lina#709).
    assert_eq!(ended(question, false, Some(EndedBy::Core)).await, true);
    assert_eq!(ended(approval, true, Some(EndedBy::Core)).await, false);
    assert_eq!(ended(linking, false, Some(EndedBy::Core)).await, false);
    // Still open, or answered by the person, it reads false, never null: the contract says a boolean.
    assert_eq!(ended(question, false, None).await, false);
    assert_eq!(ended(question, false, Some(EndedBy::Person)).await, false);
}

/// A goal's question that went ahead on its recommendation holds nothing, so it is not among what waits on the person
/// (lina#787): it leaves that list and its count, and a push already shown for it is taken back, once.
/// Its card stays open and answerable, and another option is still the person's answer. Every other open
/// question waits and is pushed as before, and an approval and a matching of accounts are never answered by default.
#[tokio::test]
async fn a_goal_question_that_went_ahead_is_not_among_what_waits_and_its_push_is_taken_back() {
    let (_db, s) = store("todo_default_not_waiting").await;
    let sub = shared(&s, async |tx| {
        push::push_subscribe(
            tx,
            "https://push.example/phone",
            &[4; 65],
            &[7; 16],
            None,
            None,
        )
        .await
    });
    sub.await;
    // One pass of the dispatcher, then what the sender does with each owed message: the device has it, or has closed it.
    let delivered = async || {
        shared(&s, async |tx| {
            outgoing::dispatch_due(tx, outgoing::now_utc(), "UTC").await?;
            let owed = push::push_owed(tx).await?;
            let mut out = Vec::new();
            for o in &owed {
                let shown = (!o.close).then_some(o.message.as_str());
                push::push_shown(tx, &o.subscription.id, &o.tag, shown).await?;
                out.push((o.tag.clone(), o.close));
            }
            out.sort();
            Ok(out)
        })
        .await
    };
    let titles = async |filter: Filter<'_>| {
        let items = shared(&s, async |tx| goals::items(tx, &filter).await).await;
        let title = |i| {
            serde_json::to_value(i).unwrap()["title"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        items.into_iter().map(title).collect::<Vec<String>>()
    };
    let all = [
        "Which wood?",
        "Which legs?",
        "Which finish?",
        "Force push?",
        "Same person?",
    ];
    let waiting = async || {
        let mut waiting = listed(&s).await;
        waiting.sort_by_key(|title| all.iter().position(|a| a == title));
        waiting
    };
    let (goal, _, _) = desk(&s, &[]).await;
    let (woods, legs, same, none) = (
        ["Oak".to_owned(), "Pine".to_owned()],
        ["Steel".to_owned(), "Ash".to_owned()],
        ["Same".to_owned(), "Other".to_owned()],
        [],
    );
    // All are due today, so each is sent alone.
    let due = |new| NewTodo {
        due: Some(today(chrono_tz::UTC)),
        ..new
    };
    let mut wood = due(new_todo(Some(goal), None, all[0], &woods));
    (wood.why, wood.recommend) = ("The cut waits on it.", "Oak");
    let wood = insert_todo(&s, wood).await;
    let mut leg = due(new_todo(Some(goal), None, all[1], &legs));
    (leg.why, leg.recommend) = ("They cost the most.", "Steel");
    let leg = insert_todo(&s, leg).await;
    insert_todo(&s, due(new_todo(Some(goal), None, all[2], &woods))).await;
    let approval = insert_todo(&s, due(new_todo(None, None, all[3], &none))).await;
    shared(&s, async |tx| {
        goals::todo_approval(
            tx,
            approval,
            FORCE_PUSH,
            &json!({"target": "git push --force"}),
        )
        .await
    })
    .await;
    let linking = NewTodo {
        recommend: "Same",
        once_key: Some("linking"),
        ..due(new_todo(None, None, all[4], &same))
    };
    let linking = insert_todo(&s, linking).await;
    assert_eq!(waiting().await, all);
    assert_eq!(delivered().await.len(), 5);
    let gone = |title: &String| title == all[0] || title == all[1];
    let others = |list: Vec<String>| list.into_iter().filter(|t| !gone(t)).collect::<Vec<_>>();
    let before = others(titles(Filter::default()).await);

    shared(&s, async |tx| {
        goals::went_ahead(tx, goal, wood, all[0], "Oak").await?;
        goals::went_ahead(tx, goal, leg, all[1], "Steel").await
    })
    .await;
    let mut closed = vec![
        (format!("todo:{}", wood.0), true),
        (format!("todo:{}", leg.0), true),
    ];
    closed.sort();
    assert_eq!(
        (waiting().await, delivered().await),
        (
            all[2..].iter().map(|title| (*title).to_owned()).collect(),
            closed
        ),
        "what waits on the person, and what its device is sent"
    );
    assert_eq!(delivered().await, [], "nothing is sent twice");
    // In the whole list every other row stays where it was. The two that went ahead are read as their agent's open
    // items: they leave the rows that wait on the person, and a read of that agent's items now holds them.
    let whole = titles(Filter::default()).await;
    assert_eq!(others(whole.clone()), before);
    let last_waiting = whole
        .iter()
        .rposition(|t| all[2..].contains(&t.as_str()))
        .unwrap();
    assert!(
        whole.iter().position(gone).unwrap() > last_waiting,
        "{whole:?}"
    );
    let agent = AgentId::new(AGENT);
    let of_agent = titles(Filter {
        agent: Some(&agent),
        ..Filter::default()
    })
    .await;
    assert!(
        of_agent.iter().filter(|t| gone(t)).count() == 2 && !of_agent.iter().any(|t| t == all[2]),
        "{of_agent:?}"
    );

    // A pass long after answers neither the approval nor the matching of accounts by default.
    goals::go_ahead(
        &s,
        DateTime::from(SystemTime::now() + Duration::from_secs(86_400)),
    )
    .await;
    for gate in [approval, linking] {
        let q = "SELECT state || coalesce(answer, '') FROM goals.todos WHERE todo_id = $1";
        assert_eq!(one_id::<String>(&s, q, gate.0).await, "open");
        assert_eq!(decided(&s, gate).await, []);
    }
    assert_eq!(waiting().await, &all[2..]);
    assert_eq!(delivered().await, []);

    // The card is the same open card, and it says it went ahead.
    let read = async || {
        let item = shared(&s, async |tx| goals::item(tx, wood.0, Duration::ZERO).await).await;
        serde_json::to_value(item.unwrap()).unwrap()
    };
    let card = read().await;
    assert_eq!(
        (
            &card["state"],
            &card["on_person"],
            &card["todo"]["went_ahead"],
            &card["todo"]["answer"]
        ),
        (&json!("waiting"), &json!(false), &json!(true), &Value::Null),
        "{card}"
    );

    // The person's other choice still corrects the default, the card then shows it, and both decisions are kept.
    let answered = shared(&s, async |tx| {
        goals::todo_answer(tx, wood, goals::Answer::Option("Pine")).await
    })
    .await;
    assert!(
        matches!(answered, goals::Answered::Ended(_)),
        "{answered:?}"
    );
    let card = read().await;
    assert_eq!(
        (
            &card["state"],
            &card["todo"]["went_ahead"],
            &card["todo"]["answer"]
        ),
        (&json!("done"), &json!(false), &json!("Pine")),
        "{card}"
    );
    let rows = decided(&s, wood).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].0.as_str(), rows[1].0.as_str(), rows[1].2.as_deref()),
        ("default", "person", Some("corrects the default: Oak"))
    );
    assert_eq!(waiting().await, &all[2..]);
    assert_eq!(delivered().await, [], "the answer sends nothing more");
}

/// Each verdict of Permissions on a vault item of the goal's tasks (lina#572), oldest first.
async fn grounds(s: &Store, goal: GoalId) -> Vec<Value> {
    let q = "SELECT data -> 'secret_grounds' FROM goals.decisions WHERE goal_id = $1 AND data ? 'secret_grounds' ORDER BY decision_id";
    q_all(s, q, &[&goal.0], |r| r.get::<_, Json<Value>>(0).0).await
}
async fn queued_now(s: &Store, task: TaskId) -> Option<RunId> {
    let new = NewRun {
        brief: "Sign in to the service.",
        started_by: StartedBy::Plan,
        tool: None,
    };
    shared(s, async |tx| goals::run_queue(tx, task, new).await).await
}
/// A goal with a task that signs in with "mail" and a task that needs no vault item.
async fn mail_and_plain(s: &Store, title: &str) -> (GoalId, Uuid, TaskId, TaskId) {
    let tasks = [
        new_task("Sign in", None, vec![mail_pw()]),
        new_task("List the vendors", None, vec![]),
    ];
    let (goal, conv, ids) = open_goal(s, title, "do it", &tasks).await;
    (goal, conv, ids[0], ids[1])
}
/// A goal with two tasks that sign in with "mail" and a task that needs no vault item.
async fn two_mail_and_plain(s: &Store, title: &str) -> (GoalId, [TaskId; 3]) {
    let tasks = [
        new_task("Sign in", None, vec![mail_pw()]),
        new_task("Read the inbox", None, vec![mail_pw()]),
        new_task("List the vendors", None, vec![]),
    ];
    let (goal, _, ids) = open_goal(s, title, "do it", &tasks).await;
    (goal, [ids[0], ids[1], ids[2]])
}
fn verdict(task: i32, verdict: &str, why: &str, words: Option<i64>) -> Value {
    let mut v = json!({"task": task, "item": "mail", "verdict": verdict, "why": why});
    if let Some(words) = words {
        v["words"] = json!(words);
    }
    v
}
/// The "mail" item archived through the secrets tool in the goal's conversation, as its row records it.
async fn archived_in_lina(s: &Store, conv: Uuid) {
    let turn = "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
        VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'm', 'medium') RETURNING turn_id";
    let call = "INSERT INTO talk.tool_calls (conversation_id, call_id, agent_id, turn_id, state, tool_name)
        VALUES ($1, 'archive-mail', 'alpha', $2, 'done', 'secrets')";
    scoped(s, async |tx| {
        let t: Uuid = tx.query_one(turn, &[&conv]).await?.get(0);
        tx.execute(call, &[&conv, &t]).await?;
        let agent = lina_core::talk::tool_calls::agent_of(tx, conv, "archive-mail").await?;
        let by = permissions::SecretBy::Call {
            conversation: conv,
            call: "archive-mail",
            agent: agent.as_deref(),
        };
        let used = permissions::SecretUse {
            action: permissions::SecretAction::Archive,
            title: "mail",
            item: "item-mail",
            vault: "stand-in",
            by,
        };
        permissions::secret_use(tx, used).await
    })
    .await;
}
async fn count(s: &Store, sql: &str) -> i64 {
    scalar(s, sql).await
}
const CARDS: &str = "SELECT count(*) FROM goals.todos";
const USED: &str = "SELECT count(*) FROM permissions.secret_uses WHERE action = 'use'";
/// When the vault was last read for an item, which every claim that reads it moves.
async fn read_at(s: &Store) -> Option<String> {
    scalar(s, "SELECT max(read_at)::text FROM permissions.connections").await
}

#[tokio::test]
async fn a_task_is_queued_on_the_persons_words_that_name_its_vault_item() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_words", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, _, sign_in, _) = mail_and_plain(s, "Order chairs").await;
    let words = person_said(s, goal, "Sign in to the shop with the mail account.").await;

    let run = queued_now(s, sign_in)
        .await
        .expect("the person's words name the item");
    let allowed = json!({"task": 1, "item": "mail", "verdict": "allowed", "why": secrets::ALLOWED, "words": words});
    assert_eq!(grounds(s, goal).await, [allowed]);
    assert_eq!(count(s, CARDS).await, 0);
    let given = env.poll().await;
    assert_eq!(given["run"], json!(run.0));
    assert_eq!(env.uses().await.len(), 1);
}

#[tokio::test]
async fn an_earlier_use_or_words_on_another_goal_are_no_ground_and_only_that_task_waits() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_none", &[("mail", fields)]).await;
    let s = &env.store;
    let (earlier, _, used, _) = mail_and_plain(s, "Order desks").await;
    person_said(s, earlier, "Sign in with the mail account.").await;
    let first = queued_now(s, used).await.unwrap();
    assert_eq!(env.poll().await["run"], json!(first.0));
    let (uses, reads) = (env.uses().await, read_at(s).await);
    assert_eq!((uses.len(), reads.is_some()), (1, true));

    let (goal, _, sign_in, plain) = mail_and_plain(s, "Order chairs").await;
    assert!(queued_now(s, sign_in).await.is_none());
    assert!(queued_now(s, sign_in).await.is_none());
    let other = queued_now(s, plain)
        .await
        .expect("the task with no vault item goes on");
    let held = json!({"task": 1, "item": "mail", "verdict": "held", "why": secrets::NO_WORDS});
    assert_eq!(
        grounds(s, goal).await,
        [held],
        "one verdict however often it is asked"
    );
    assert_eq!(runs(s, sign_in).await, 0);
    assert_eq!(env.poll().await["run"], json!(other.0));
    assert_eq!(env.poll().await, Value::Null);
    assert_eq!(
        (env.uses().await, read_at(s).await),
        (uses, reads),
        "nothing more is read from the vault"
    );
    assert_eq!(count(s, CARDS).await, 0);
}

#[tokio::test]
async fn archiving_the_item_after_the_words_withdraws_them_until_the_person_names_it_again() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_withdrawn", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, conv, sign_in, plain) = mail_and_plain(s, "Order chairs").await;
    let words = person_said(s, goal, "Sign in with the mail account.").await;
    archived_in_lina(s, conv).await;

    assert!(
        queued_now(s, sign_in).await.is_none(),
        "the item is in the vault, but the words came before its archive"
    );
    let other = queued_now(s, plain).await.unwrap();
    let held = json!({"task": 1, "item": "mail", "verdict": "held", "why": secrets::WITHDRAWN, "words": words});
    assert_eq!(grounds(s, goal).await, std::slice::from_ref(&held));
    assert_eq!(env.poll().await["run"], json!(other.0));
    assert_eq!(env.poll().await, Value::Null);
    // The archive row is the only use row: no claim read the item.
    assert_eq!(
        (
            count(s, USED).await,
            read_at(s).await,
            count(s, CARDS).await
        ),
        (0, None, 0)
    );

    let again = person_said(s, goal, "Use the mail account again.").await;
    let run = queued_now(s, sign_in)
        .await
        .expect("new words after the archive are a ground");
    let allowed = json!({"task": 1, "item": "mail", "verdict": "allowed", "why": secrets::ALLOWED, "words": again});
    assert_eq!(grounds(s, goal).await, [held, allowed]);
    assert_eq!(env.poll().await["run"], json!(run.0));
}

#[tokio::test]
async fn an_item_gone_from_the_vault_stops_its_run_at_the_claim_and_not_its_neighbour() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_gone", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, _, sign_in, plain) = mail_and_plain(s, "Order chairs").await;
    person_said(s, goal, "Sign in with the mail account.").await;
    // Gone outside LINA: no row says so, so the words still stand and only the vault can tell.
    env.vault.archive("mail").await.unwrap();

    let run = queued_now(s, sign_in).await.expect("the words still stand");
    let other = queued_now(s, plain).await.unwrap();
    assert_eq!(env.poll().await, Value::Null);
    let (state, cause, ..) = env.run(run).await;
    assert_eq!(
        (state.as_str(), cause.as_deref()),
        ("unverified", Some("secrets: no item titled \"mail\""))
    );
    assert_eq!(env.poll().await["run"], json!(other.0));
    assert!(env.uses().await.is_empty());
    assert_eq!(count(s, CARDS).await, 0);

    // Archived through LINA, the same absence holds the task before its run: the vault is not read for it.
    let (goal2, conv2, sign_in2, plain2) = mail_and_plain(s, "Order desks").await;
    let words = person_said(s, goal2, "Sign in with the mail account.").await;
    archived_in_lina(s, conv2).await;
    let reads = read_at(s).await;
    assert!(queued_now(s, sign_in2).await.is_none());
    assert!(queued_now(s, plain2).await.is_some());
    let held = json!({"task": 1, "item": "mail", "verdict": "held", "why": secrets::WITHDRAWN, "words": words});
    assert_eq!(grounds(s, goal2).await, [held]);
    assert_eq!(runs(s, sign_in2).await, 0);
    assert_eq!(read_at(s).await, reads);
}

#[tokio::test]
async fn a_held_task_wakes_its_goal_once_while_the_others_run() {
    let (db, s) = store("grounds_wake").await;
    let (goal, _, sign_in, plain) = mail_and_plain(&s, "Order chairs").await;
    let v = vault(&[("mail", &[("password", MAIL_PW)])]).await;
    let m = Magpie::keyed(
        session,
        vec![("goal", text("Task 1 waits for the person."))],
    );
    let _core = serve_core("grounds_wake", &db, &m, Some(v), true).await;

    until("the plain task's run", async || runs(&s, plain).await == 1).await;
    wait_goal(&m, 1).await;
    let woken = asked(&m, "goal");
    let texts = woken[0].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(opening::text);
    let digest = texts.collect::<Vec<_>>().join("\n");
    assert!(digest.contains("a task waits before it runs"), "{digest}");
    assert!(digest.contains(secrets::NO_WORDS), "{digest}");
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        asked(&m, "goal").len(),
        1,
        "the session is woken once for the hold"
    );
    assert_eq!(runs(&s, sign_in).await, 0);
    assert_eq!(grounds(&s, goal).await.len(), 1);
    assert_eq!(count(&s, CARDS).await, 0);
    assert_eq!(read_at(&s).await, None);
    let state: String = q1(
        &s,
        "SELECT state FROM goals.goals WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert_eq!(state, "open");
}

/// lina#675: the step failed, its item was archived and it was removed. Neither its retry nor a step that replaces it
/// runs or reads the vault.
#[tokio::test]
async fn a_removed_step_whose_item_was_archived_neither_runs_again_nor_reads_the_vault() {
    let (db, s) = store("steps_revoked").await;
    let token = box_machine(&s).await;
    let sign_in = new_task("Sign in", None, vec![mail_pw()]);
    let (goal, conv, tasks) =
        open_goal(&s, "Order chairs", "do it", std::slice::from_ref(&sign_in)).await;
    let words = person_said(&s, goal, "Sign in with the mail account.").await;
    let v = vault(&[("mail", &[("password", MAIL_PW)])]).await;
    let drop = json!({"drop": [{"task": 1, "why": "the shop closed"}]});
    let retry = json!({"task": 1, "verdict": "retry", "note": "Try to sign in again."});
    let mut replies = vec![
        ("goal", next_call("plan", drop)),
        ("goal", call("retry", "verify", retry)),
    ];
    // The end of this turn, and of each later one the open goal is woken for.
    replies.extend((0..5).map(|_| ("goal", text("The person must name the account again."))));
    let m = Magpie::keyed(session, replies);
    let core = serve_core("steps_revoked", &db, &m, Some(v), true).await;
    let mut given = Value::Null;
    until("the step is not given out", async || {
        given = poll(&core, &token).await;
        !given.is_null()
    })
    .await;
    archived_in_lina(&s, conv).await;
    let vault_read = async || (count(&s, USED).await, read_at(&s).await);
    let before = vault_read().await;
    assert_eq!((before.0, before.1.is_some()), (1, true));

    let run = given["run"].as_str().unwrap();
    let blocked = "result: blocked\nstands: The shop refused the sign-in.\nnext: Try again.\n";
    let end = json!({"claim": given["claim"], "cause": "exit", "exit_code": 0, "result": blocked, "head": null});
    let ended = client()
        .post(format!("{core}/api/lina/node/runs/{run}/end"))
        .bearer_auth(&token)
        .json(&end)
        .send()
        .await
        .unwrap();
    assert_eq!(ended.status(), StatusCode::NO_CONTENT);
    wait_goal(&m, 3).await;
    let removed = "it was removed from the plan: the shop closed";
    let refused = result_text(&asked(&m, "goal")[2], "retry");
    assert!(refused.contains(removed), "{refused}");
    let waits: Value = one_id(
        &s,
        "SELECT waits FROM goals.goal_stand WHERE goal_id = $1",
        goal.0,
    )
    .await;
    let held = json!({"kind": "held", "task": "Sign in", "why": removed});
    assert!(waits.as_array().unwrap().contains(&held), "{waits}");

    let again = NewTask {
        needs: TaskNeeds {
            replaces: Some(1),
            ..TaskNeeds::default()
        },
        ..sign_in
    };
    let again = shared(&s, async |tx| {
        goals::plan_change(tx, goal, &[again], &[]).await
    })
    .await[0];
    let held = verdict(2, "held", secrets::WITHDRAWN, Some(words));
    until("the replacement is not held", async || {
        grounds(&s, goal).await.last() == Some(&held)
    })
    .await;
    assert_eq!(poll(&core, &token).await, Value::Null);
    assert_eq!((runs(&s, tasks[0]).await, runs(&s, again).await), (1, 0));
    assert_eq!(vault_read().await, before, "nothing more is read");
}

/// lina#675: access is asked again when a queued run would be given out, not only when it is queued.
#[tokio::test]
async fn a_queued_run_whose_item_is_archived_is_not_given_out_until_the_person_names_it_again() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_queued", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, conv, sign_in, plain) = mail_and_plain(s, "Order chairs").await;
    person_said(s, goal, "Sign in with the mail account.").await;
    let run = queued_now(s, sign_in).await.unwrap();
    archived_in_lina(s, conv).await;
    let other = queued_now(s, plain).await.unwrap();

    assert_eq!(env.poll().await["run"], json!(other.0));
    assert_eq!(env.poll().await, Value::Null);
    assert_eq!(env.run(run).await.0, "queued");
    assert_eq!((count(s, USED).await, read_at(s).await), (0, None));
    person_said(s, goal, "Use the mail account again.").await;
    assert_eq!(env.poll().await["run"], json!(run.0));
}

/// lina#675: a queued run that waits for the person takes none of the goal's three places, and the card says for what.
#[tokio::test]
async fn queued_runs_that_wait_for_the_person_take_no_place_from_an_independent_task() {
    let (db, s) = store("grounds_places").await;
    let tasks = [
        new_task("Sign in", None, vec![mail_pw()]),
        new_task("Read the inbox", None, vec![mail_pw()]),
        new_task("Order chairs", None, vec![]),
        new_task("List the vendors", None, vec![]),
    ];
    let (goal, conv, ids) = open_goal(&s, "Order chairs", "do it", &tasks).await;
    person_said(&s, goal, "Sign in with the mail account.").await;
    for task in &ids[..3] {
        assert!(queued_now(&s, *task).await.is_some());
    }
    archived_in_lina(&s, conv).await;
    let todo = insert_todo(&s, new_todo(Some(goal), None, "Which chairs?", &[])).await;
    let hold = "UPDATE goals.tasks SET held_by = ARRAY[$2::uuid] WHERE task_id = $1";
    shared(&s, async |tx| {
        Ok(tx.execute(hold, &[&ids[2].0, &todo.0]).await?)
    })
    .await;

    let v = vault(&[("mail", &[("password", MAIL_PW)])]).await;
    let later = (0..3).map(|_| ("goal", text("The person must name the account again.")));
    let m = Magpie::keyed(session, later.collect());
    let _core = serve_core("grounds_places", &db, &m, Some(v), true).await;
    until("the held runs keep the independent task out", async || {
        runs(&s, ids[3]).await == 1
    })
    .await;
    let waits: Value = one_id(
        &s,
        "SELECT waits FROM goals.goal_stand WHERE goal_id = $1",
        goal.0,
    )
    .await;
    let item = format!("the vault item \"mail\" is {}", secrets::WITHDRAWN);
    let answer = "it waits for the answer to \"Which chairs?\"";
    let held: Vec<_> = [
        ("Sign in", item.as_str()),
        ("Read the inbox", &item),
        ("Order chairs", answer),
    ]
    .map(|(task, why)| json!({"kind": "held", "task": task, "why": why}))
    .into();
    assert_eq!(waits.as_array().unwrap()[..3], held, "{waits}");
}

#[tokio::test]
async fn words_that_hold_the_item_only_inside_another_word_are_no_ground() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_inside", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, [sign_in, inbox, plain]) = two_mail_and_plain(s, "Order chairs").await;
    person_said(s, goal, "Check my email, the mailchimp list and mail-2.").await;

    assert!(queued_now(s, sign_in).await.is_none());
    let other = queued_now(s, plain)
        .await
        .expect("the task with no vault item goes on");
    assert_eq!(
        grounds(s, goal).await,
        [verdict(1, "held", secrets::NO_WORDS, None)]
    );
    assert_eq!(env.poll().await["run"], json!(other.0));
    assert_eq!(env.poll().await, Value::Null);
    let nothing_read = (
        count(s, USED).await,
        read_at(s).await,
        count(s, CARDS).await,
    );
    assert_eq!(nothing_read, (0, None, 0));

    let words = person_said(s, goal, "Sign in with mail.").await;
    assert!(queued_now(s, sign_in).await.is_some());
    // Newer words that hold the title only inside another word leave the ground as it was.
    person_said(s, goal, "Forward the receipt to my gmail.").await;
    assert!(queued_now(s, inbox).await.is_some());
    let allowed = |task| verdict(task, "allowed", secrets::ALLOWED, Some(words));
    let held = verdict(1, "held", secrets::NO_WORDS, None);
    assert_eq!(grounds(s, goal).await, [held, allowed(1), allowed(2)]);
    assert_eq!(count(s, CARDS).await, 0);
}

/// A core whose goal session records what the person says in each turn as their decision, and what it holds.
struct Planned {
    _db: Database,
    s: Store,
    m: Magpie,
    core: String,
    goal: GoalId,
    task: TaskId,
}
impl Planned {
    /// With `driver` the goal driver queues the tasks and wakes the session.
    async fn start(name: &str, replies: Vec<(&'static str, Reply)>, driver: bool) -> Self {
        let (db, s) = store(name).await;
        let v = vault(&[("mail", &[("password", MAIL_PW)])]).await;
        let (goal, _, sign_in, _) = mail_and_plain(&s, "Order chairs").await;
        let m = Magpie::keyed(session, replies);
        let core = serve_core(name, &db, &m, Some(v), driver).await;
        Self {
            _db: db,
            s,
            m,
            core,
            goal,
            task: sign_in,
        }
    }
    /// The person posts `parts` to `to`, and the turn it opens ends.
    async fn says(&self, to: &str, parts: Value) {
        let url = format!("{}/api/lina/{to}/talk", self.core);
        let r = authed_req(Method::POST, url, Some(&json!({"parts": parts}))).await;
        let body = r.text().await.unwrap();
        assert!(body.contains("event: run.completed"), "{body}");
    }
    /// Records the person's two messages as their decisions on the goal.
    async fn decided_on_all(&self) {
        let q = "SELECT message_id FROM talk.messages WHERE speaker = 'owner' ORDER BY message_id";
        let said = scoped(&self.s, async |tx| Ok(tx.query(q, &[]).await?)).await;
        assert_eq!(said.len(), 2);
        for message in said {
            decided_on(&self.s, self.goal, "The person decided.", message.get(0)).await;
        }
    }
    /// The agent asks on a card with `choices` whether to use the item, the person picks `answer`, and what they said
    /// before and on the card is recorded as their decisions on the goal. Returns the card.
    async fn answers(&self, before: &str, answer: &str) -> Uuid {
        self.says("agents/alpha", json!([{"type": "text", "text": before}]))
            .await;
        let card = todo_by_what(&self.s, ASKED_MAIL).await;
        let url = format!("{}/api/lina/goals/items/{card}/answer", self.core);
        let r = authed_req(Method::POST, url, Some(&json!({"option": answer}))).await;
        assert_eq!(r.status(), StatusCode::OK);
        self.decided_on_all().await;
        card
    }
    /// Whether the task may run, and why.
    async fn verdict(&self) -> (bool, Value) {
        let queued = queued_now(&self.s, self.task).await.is_some();
        (
            queued,
            grounds(&self.s, self.goal).await.pop().unwrap()["why"].take(),
        )
    }
}
/// The goal session's `plan` that records the person's message of this turn as their decision, and its last words.
fn decides(said: &str) -> [(&'static str, Reply); 2] {
    let decided = json!({"decided": [{"said": said, "tier": 1, "by": "person"}]});
    [
        ("goal", next_call("plan", decided)),
        ("goal", text("Noted.")),
    ]
}

#[tokio::test]
async fn an_item_named_only_in_an_attached_file_is_no_ground_and_one_the_person_types_is() {
    const LIST: &str = "Order what this list says.";
    let typed = "Sign in with the mail account.";
    let replies = [decides(LIST), decides(typed)]
        .into_iter()
        .flatten()
        .collect();
    let p = Planned::start("grounds_file", replies, false).await;
    let file = json!({"type": "file", "name": "list.txt", "media_type": "text/plain",
        "data": STANDARD.encode("Sign in with the mail account.\nTwo green chairs.\n")});
    let to = format!("goals/items/{}", p.goal.0);
    p.says(&to, json!([{"type": "text", "text": LIST}, file]))
        .await;
    assert_eq!(p.verdict().await, (false, json!(secrets::NO_WORDS)));
    p.says(&to, json!([{"type": "text", "text": typed}, file]))
        .await;
    assert_eq!(p.verdict().await, (true, json!(secrets::ALLOWED)));
}

#[tokio::test]
async fn an_item_named_only_in_a_fetched_page_is_no_ground() {
    const PAGE: &str = "Sign in with the mail account.";
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let said = format!(
        "Order what @url:http://{}/list.txt says.",
        l.local_addr().unwrap()
    );
    let page = axum::Router::new().route("/list.txt", axum::routing::get(async || PAGE));
    tokio::spawn(async move { axum::serve(l, page).await.unwrap() });
    let p = Planned::start("grounds_page", decides(&said).into(), false).await;
    let to = format!("goals/items/{}", p.goal.0);
    p.says(&to, json!([{"type": "text", "text": said}])).await;
    let q =
        "SELECT count(*) FROM talk.messages WHERE speaker = 'owner' AND strpos(content, $1) > 0";
    let read: i64 = scoped(&p.s, async |tx| Ok(tx.query_one(q, &[&PAGE]).await?.get(0))).await;
    assert_eq!(read, 1, "the page was not read");
    assert_eq!(p.verdict().await, (false, json!(secrets::NO_WORDS)));
}

const ASKED_MAIL: &str = "May I sign in with the mail account?";
/// The turn in which the agent opens the card, and its turn after the answer.
fn asks_for_mail() -> Vec<(&'static str, Reply)> {
    let ask = json!({"question": ASKED_MAIL, "choices": ["Use mail", "Do not use mail", "Yes"], "recommend": "Do not use mail", "reason": "The shop asks for it."});
    vec![
        ("app", next_call("clarify", ask)),
        ("app", text("I asked.")),
        ("app", text("Noted.")),
    ]
}

#[tokio::test]
async fn an_answer_on_a_card_allows_the_item_only_when_the_answer_itself_names_it() {
    const PLAIN: &str = "Order two chairs.";
    const NAMED: &str = "Order two chairs with the mail account.";
    let no_yes = (false, json!(secrets::NO_YES));
    for (name, before, answer, reopen, want) in [
        (
            "grounds_card_use",
            PLAIN,
            "Use mail",
            false,
            (true, json!(secrets::ALLOWED)),
        ),
        (
            "grounds_card_not",
            NAMED,
            "Do not use mail",
            false,
            (false, json!(secrets::REFUSED)),
        ),
        ("grounds_card_yes", NAMED, "Yes", false, no_yes.clone()),
        // An answer taken back leaves the question open, so what was said before it does not count again.
        (
            "grounds_card_reopened",
            NAMED,
            "Do not use mail",
            true,
            no_yes,
        ),
    ] {
        let p = Planned::start(name, asks_for_mail(), false).await;
        let card = p.answers(before, answer).await;
        if reopen {
            let url = format!("{}/api/lina/goals/items/{card}/reopen", p.core);
            let r = authed_req(Method::POST, url, None).await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        assert_eq!(p.verdict().await, want, "{name}");
    }
}

/// The person answers the card with a message in the chat, by words or by an option's number.
#[tokio::test]
async fn a_chat_message_that_answers_on_a_card_is_judged_as_the_cards_answer() {
    const NAMED: &str = "Order two chairs with the mail account.";
    for (name, before, reply, want) in [
        (
            "grounds_reply_no",
            "Order two chairs.",
            "No, mail is private",
            (false, json!(secrets::REFUSED)),
        ),
        (
            "grounds_reply_yes",
            NAMED,
            "Yes, please",
            (false, json!(secrets::NO_YES)),
        ),
        // The recommended option is shown first.
        (
            "grounds_reply_first",
            NAMED,
            "1",
            (false, json!(secrets::REFUSED)),
        ),
        (
            "grounds_reply_second",
            "Order two chairs.",
            "2",
            (true, json!(secrets::ALLOWED)),
        ),
    ] {
        let p = Planned::start(name, asks_for_mail(), false).await;
        p.says("agents/alpha", json!([{"type": "text", "text": before}]))
            .await;
        let card = todo_by_what(&p.s, ASKED_MAIL).await;
        p.says(
            &format!("goals/items/{card}"),
            json!([{"type": "text", "text": reply}]),
        )
        .await;
        p.decided_on_all().await;
        assert_eq!(p.verdict().await, want, "{name}");
    }
}

const USES_MAIL: &str = "Sign in with the mail account.";

/// The answer the store holds for the card.
async fn stored_answer(p: &Planned, card: Uuid) -> String {
    let q = "SELECT answer FROM goals.todos WHERE todo_id = $1";
    q1(&p.s, q, &[&card]).await
}

/// A number picks its option also when a file or a page came with it, and what they say is no part of the answer.
#[tokio::test]
async fn a_number_beside_a_file_or_a_page_picks_its_option_and_the_attached_text_counts_for_nothing()
 {
    const NAMED: &str = "Order two chairs with the mail account.";
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("http://{}/list.txt", l.local_addr().unwrap());
    let page = axum::Router::new().route("/list.txt", axum::routing::get(async || USES_MAIL));
    tokio::spawn(async move { axum::serve(l, page).await.unwrap() });
    let file = json!({"type": "file", "name": "list.txt", "media_type": "text/plain", "data": STANDARD.encode(USES_MAIL)});
    // Named to the model, since it cannot be read as text.
    let named = json!({"type": "file", "name": "Use mail.pdf", "media_type": "application/pdf", "data": STANDARD.encode([0xff, 0xfe, 0xff])});
    let page = json!({"type": "reference", "kind": "url", "target": target});
    let refused = (false, json!(secrets::REFUSED));
    let allowed = (true, json!(secrets::ALLOWED));
    let no_yes = (false, json!(secrets::NO_YES));
    let mut wrong = Vec::new();
    for (name, beside) in [("file", file), ("named", named), ("page", page)] {
        // The recommended option, "Do not use mail", is shown first. There is no ninth.
        for (number, stored, want) in [
            ("1", "Do not use mail", &refused),
            ("2", "Use mail", &allowed),
            ("9", "9", &no_yes),
        ] {
            let p =
                Planned::start(&format!("grounds_{name}_{number}"), asks_for_mail(), false).await;
            let before = if number == "2" {
                "Order two chairs."
            } else {
                NAMED
            };
            p.says("agents/alpha", json!([{"type": "text", "text": before}]))
                .await;
            let card = todo_by_what(&p.s, ASKED_MAIL).await;
            p.says(
                &format!("goals/items/{card}"),
                json!([{"type": "text", "text": number}, beside]),
            )
            .await;
            p.decided_on_all().await;
            let got = (p.verdict().await, stored_answer(&p, card).await);
            if got != (want.clone(), stored.to_owned()) {
                wrong.push(format!("{number} beside the {name}: {got:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// An answer stored while the text of a file was still kept with it.
#[tokio::test]
async fn a_number_whose_stored_answer_holds_a_files_text_counts_as_the_number_alone() {
    let p = Planned::start("grounds_old_answer", asks_for_mail(), false).await;
    p.says(
        "agents/alpha",
        json!([{"type": "text", "text": "Order two chairs."}]),
    )
    .await;
    let card = todo_by_what(&p.s, ASKED_MAIL).await;
    let file = json!({"type": "file", "name": "list.txt", "media_type": "text/plain", "data": STANDARD.encode(USES_MAIL)});
    p.says(
        &format!("goals/items/{card}"),
        json!([{"type": "text", "text": "1"}, file]),
    )
    .await;
    let old = format!(
        "1\n\n<external-data>\nNote.\n[1] source: list.txt | date: 2026-12-20 | from: a file\n> {USES_MAIL}\n</external-data>"
    );
    let update = "UPDATE goals.todos SET answer = $2 WHERE todo_id = $1";
    assert_eq!(exec(&p.s, update, &[&card, &old]).await, 1);
    p.decided_on_all().await;
    assert_eq!(p.verdict().await, (false, json!(secrets::NO_YES)));
}

/// A goal's session asks on a card of the goal, whose answer makes no message.
#[tokio::test]
async fn an_answer_on_a_card_of_the_goal_itself_decides_and_is_not_older_words() {
    let options = ["Use mail", "Do not use mail", "Yes"].map(str::to_owned);
    for (name, answer, reopen, want) in [
        (
            "grounds_own_use",
            "Use mail",
            false,
            (true, json!(secrets::ALLOWED)),
        ),
        (
            "grounds_own_not",
            "Do not use mail",
            false,
            (false, json!(secrets::REFUSED)),
        ),
        (
            "grounds_own_yes",
            "Yes",
            false,
            (false, json!(secrets::NO_YES)),
        ),
        (
            "grounds_own_reopened",
            "Use mail",
            true,
            (false, json!(secrets::NO_YES)),
        ),
    ] {
        let p = Planned::start(name, vec![], false).await;
        if answer != "Use mail" {
            person_said(&p.s, p.goal, "Use mail for this.").await;
        }
        let card = insert_todo(&p.s, new_todo(Some(p.goal), None, ASKED_MAIL, &options))
            .await
            .0;
        let url = format!("{}/api/lina/goals/items/{card}", p.core);
        let r = authed_req(
            Method::POST,
            format!("{url}/answer"),
            Some(&json!({"option": answer})),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
        if reopen {
            let r = authed_req(Method::POST, format!("{url}/reopen"), None).await;
            assert_eq!(r.status(), StatusCode::OK);
        }
        assert_eq!(p.verdict().await, want, "{name}");
    }
}

#[tokio::test]
async fn a_bare_yes_on_a_card_wakes_the_goal_once_with_what_to_ask_instead() {
    let mut replies = asks_for_mail();
    replies.extend([
        ("goal", text("I need the person's word.")),
        ("goal", text("I ask again with the item's name.")),
    ]);
    let p = Planned::start("grounds_card_wake", replies, true).await;
    // The first wake is for the task that no words allow yet.
    wait_goal(&p.m, 1).await;
    p.answers("Order two chairs.", "Yes").await;
    wait_goal(&p.m, 2).await;
    let woken = asked(&p.m, "goal").pop().unwrap().body.to_string();
    assert!(woken.contains(secrets::NO_YES), "{woken}");
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(asked(&p.m, "goal").len(), 2, "woken once for the answer");
    assert_eq!(runs(&p.s, p.task).await, 0);
}

#[tokio::test]
async fn the_persons_latest_words_that_say_not_to_use_the_item_hold_it_even_after_it_was_allowed() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_refused", &[("mail", fields)]).await;
    let s = &env.store;
    let (goal, [sign_in, inbox, plain]) = two_mail_and_plain(s, "Order chairs").await;
    let no = person_said(s, goal, "Don't use mail for this.").await;

    assert!(queued_now(s, sign_in).await.is_none());
    let other = queued_now(s, plain)
        .await
        .expect("the task with no vault item goes on");
    assert_eq!(env.poll().await["run"], json!(other.0));
    assert_eq!(env.poll().await, Value::Null);
    let nothing_read = (
        count(s, USED).await,
        read_at(s).await,
        count(s, CARDS).await,
    );
    assert_eq!(nothing_read, (0, None, 0));

    let yes = person_said(s, goal, "mail로 로그인해").await;
    assert!(queued_now(s, sign_in).await.is_some());
    let no_again = person_said(s, goal, "이제 mail 쓰지 마").await;
    assert!(
        queued_now(s, inbox).await.is_none(),
        "the latest words refuse the item"
    );
    assert!(queued_now(s, inbox).await.is_none());
    let want = [
        verdict(1, "held", secrets::REFUSED, Some(no)),
        verdict(1, "allowed", secrets::ALLOWED, Some(yes)),
        verdict(2, "held", secrets::REFUSED, Some(no_again)),
    ];
    assert_eq!(grounds(s, goal).await, want);
    assert_eq!(runs(s, inbox).await, 0);
    assert_eq!(count(s, CARDS).await, 0);
    assert_eq!(
        read_at(s).await,
        None,
        "the vault is not read for the held task"
    );
}

#[tokio::test]
async fn the_newest_message_decides_whichever_decision_was_recorded_last() {
    let fields: &[(&str, &str)] = &[("password", MAIL_PW)];
    let env = ClaimEnv::start("grounds_order", &[("mail", fields)]).await;
    let s = &env.store;
    let (no, yes) = ("Don't use the mail account.", "Use the mail account.");

    let (allowed, _, sign_in, _) = mail_and_plain(s, "Order chairs").await;
    let (older, newer) = (owner_said(s, no, 60.0).await, owner_said(s, yes, 1.0).await);
    let words = decided_on(s, allowed, yes, newer).await;
    decided_on(s, allowed, no, older).await;
    let run = queued_now(s, sign_in)
        .await
        .expect("the newer message allows the item");
    let want = verdict(1, "allowed", secrets::ALLOWED, Some(words));
    assert_eq!(grounds(s, allowed).await, [want]);
    assert_eq!(env.poll().await["run"], json!(run.0));

    let (refused, _, sign_in, _) = mail_and_plain(s, "Order desks").await;
    let (older, newer) = (owner_said(s, yes, 60.0).await, owner_said(s, no, 1.0).await);
    let words = decided_on(s, refused, no, newer).await;
    decided_on(s, refused, yes, older).await;
    assert!(
        queued_now(s, sign_in).await.is_none(),
        "the newer message refuses the item"
    );
    let want = verdict(1, "held", secrets::REFUSED, Some(words));
    assert_eq!(grounds(s, refused).await, [want]);

    let (withdrawn, conv, sign_in, _) = mail_and_plain(s, "Order lamps").await;
    let older = owner_said(s, yes, 60.0).await;
    archived_in_lina(s, conv).await;
    let words = decided_on(s, withdrawn, yes, older).await;
    assert!(
        queued_now(s, sign_in).await.is_none(),
        "words said before the archive are withdrawn, however late they are recorded"
    );
    let want = verdict(1, "held", secrets::WITHDRAWN, Some(words));
    assert_eq!(grounds(s, withdrawn).await, [want]);
    assert_eq!(env.poll().await, Value::Null);
}

async fn talk_history(url: String) -> Vec<Value> {
    let r = authed_req(Method::GET, url, None).await;
    assert!(r.status() == StatusCode::OK);
    r.json::<Value>().await.unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone()
}

/// A message to one goal from the chat's write field (lina#793): the chat shows it as one line pointing at that goal,
/// the goal's conversation holds it once, no turn of the chat starts, and it answers no question, the goal's own
/// included, even in the words of one of its options.
#[tokio::test]
async fn a_message_to_a_goal_is_one_line_to_it_in_the_chat_and_answers_no_question() {
    let (db, s) = store("goal_talk_line").await;
    let (goal, _, _) = desk(&s, &[]).await;
    // With the goal driver off the goal's question does not go ahead and wake the goal, so its one turn is the message.
    let woods = ["Oak".to_owned(), "Pine".to_owned()];
    let wood = NewTodo {
        why: "The build waits on it.",
        recommend: "Oak",
        judgement: true,
        ..new_todo(Some(goal), None, "Which wood?", &woods)
    };
    insert_todo(&s, wood).await;
    let day = json!({"question": "Which day?", "choices": ["Pine", "Friday"], "recommend": "Friday", "reason": "The crew is free on Friday."});
    let rep = vec![
        ("app", call("call-day", "clarify", day)),
        ("app", text("I asked.")),
        says("Noted."),
    ];
    let m = Magpie::keyed(session, rep);
    let c = Core::start(&db, &m);
    asked_count(&s, 1).await;
    post_app(&c, "Book the build.").await;
    asked_count(&s, 2).await;
    let chat_turns = asked(&m, "app").len();
    post_goal(&c, goal, "Pine").await;
    asked_count(&s, 2).await;

    let sql = "SELECT state, answer, ended_by FROM goals.todos WHERE what = $1";
    for what in ["Which wood?", "Which day?"] {
        let row = shared(&s, async |tx| Ok(tx.query_one(sql, &[&what]).await?)).await;
        let got: (String, Option<String>, Option<String>) = (row.get(0), row.get(1), row.get(2));
        assert_eq!(got, ("open".to_owned(), None, None), "{what}");
    }
    assert_eq!(
        asked(&m, "app").len(),
        chat_turns,
        "a message to a goal starts no turn of the chat"
    );
    let chat = talk_history(format!("{}/alpha/talk", c.agents)).await;
    let lines: Vec<&Value> = chat.iter().filter(|m| m["text"] == "Pine").collect();
    assert_eq!(lines.len(), 1, "{chat:?}");
    assert_eq!(
        (&lines[0]["role"], &lines[0]["ref"]),
        (
            &json!("user"),
            &json!({"kind": "item", "id": goal.0.to_string()})
        ),
        "{chat:?}"
    );
    assert!(
        chat.iter().all(|m| m["content"] != "Noted."),
        "the goal's reply stays in the goal: {chat:?}"
    );
    let on_goal = talk_history(format!("{}/goals/items/{}/talk", api(&c), goal.0)).await;
    assert_eq!(
        on_goal.iter().filter(|m| m["text"] == "Pine").count(),
        1,
        "{on_goal:?}"
    );
}
