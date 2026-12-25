//! A goal step that waits for a connection starts on one thing only: a read by the goal's own agent through the
//! connection as it is now (lina#856).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{Json, Router, routing};
use lina_core::permissions::mcp_oauth::Version;
use tokio::sync::Notify;
use tokio_postgres::NoTls;

use crate::common::*;

const ORDER: &str = "Order the chairs";
const SHIP: &str = "Ship the chairs";
/// Bounds each wait for a signal of the mock server.
const WAIT: Duration = Duration::from_secs(30);

/// The replies of the scripted model, each for the next request of its session. A test adds more as it goes on.
#[derive(Clone, Default)]
struct Script(Arc<Mutex<Vec<(&'static str, Reply)>>>);

impl Script {
    fn add(&self, replies: impl IntoIterator<Item = (&'static str, Reply)>) {
        self.0.lock().unwrap().extend(replies);
    }

    /// One turn of `of` that calls `tool` and ends.
    fn turn(&self, of: &'static str, tool: &str, args: Value) {
        self.add([(of, call(tool, args)), (of, text("That is all."))]);
    }

    fn serve(&self) -> Magpie {
        let script = self.clone();
        Magpie::answering_with_background(aside, move |req| {
            let of = who(req);
            let mut replies = script.0.lock().unwrap();
            match replies.iter().position(|(key, _)| *key == of) {
                Some(next) => replies.remove(next).1,
                None => text("Nothing to add."),
            }
        })
    }
}

/// A request that offers no tools is no session's: the core reads facts out of what a turn read.
fn aside(req: &Request) -> Option<Reply> {
    let tools = req.body["tools"].as_array().map_or(0, Vec::len);
    (tools == 0).then(|| text(r#"{"facts":[],"conclusions":[]}"#))
}

fn who(req: &Request) -> &'static str {
    if content(&req.body["messages"][0]).contains("You are beta, a LINA agent.") {
        "beta"
    } else {
        session(req)
    }
}

/// A server with one read-only tool. `work` and `home` are two accounts on it that need a sign-in; `notes` needs none.
#[derive(Default)]
struct Mail {
    base: String,
    home: PathBuf,
    /// A read answers with a tool error.
    failing: AtomicBool,
    /// A read says it started and waits for `release`.
    holding: AtomicBool,
    started: Notify,
    release: Notify,
}

impl Mail {
    async fn start(name: &str) -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mail = Arc::new(Self {
            base: format!("http://{}", listener.local_addr().unwrap()),
            home: temp_dir(name),
            ..Self::default()
        });
        let base = mail.base.clone();
        let endpoints = json!({
            "authorization_endpoint": "https://example.org/login",
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register")
        });
        let token = json!({"access_token": "sample-access", "refresh_token": "sample-refresh"});
        let served = Arc::clone(&mail);
        let mock = Router::new()
            .route(
                "/metadata",
                routing::get(move || async move { Json(endpoints) }),
            )
            .route(
                "/register",
                routing::post(|| async { Json(json!({"client_id": "mail"})) }),
            )
            .route("/token", routing::post(move || async move { Json(token) }))
            .route(
                "/mcp",
                routing::post(move |Json(msg): Json<Value>| async move {
                    let result = served.answer(&msg).await;
                    Json(json!({"jsonrpc": "2.0", "id": msg["id"], "result": result}))
                }),
            );
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        mail.write(json!({}));
        mail
    }

    async fn answer(&self, msg: &Value) -> Value {
        match msg["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion": msg["params"]["protocolVersion"], "capabilities": {"tools": {}},
                    "serverInfo": {"name": "mail", "version": "1"}})
            }
            Some("tools/list") => {
                json!({"tools": [{"name": "look", "description": "Reads one row.",
                    "inputSchema": {"type": "object", "properties": {}}, "annotations": {"readOnlyHint": true}}]})
            }
            Some("tools/call") => {
                if self.holding.load(SeqCst) {
                    self.started.notify_one();
                    self.release.notified().await;
                }
                json!({"content": [{"type": "text", "text": "one row"}], "isError": self.failing.load(SeqCst)})
            }
            _ => json!({}),
        }
    }

    /// Writes `mcp.json` with the three servers, the entry of `notes` holding `extra` too.
    fn write(&self, extra: Value) {
        let url = format!("{}/mcp", self.base);
        let account = |label: &str| {
            json!({"url": url, "auth": "oauth", "account": label,
                "oauth": {"metadata_url": format!("{}/metadata", self.base)}})
        };
        let mut notes = json!({"url": url});
        notes
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let servers = json!({"work": account("work"), "home": account("personal"), "notes": notes});
        let file = json!({"mcpServers": servers}).to_string();
        std::fs::write(self.home.join("mcp.json"), file).unwrap();
    }

    /// The core with the goal driver, whose owner signs in from their phone.
    fn core(&self, db: &Database, magpie: &Magpie) -> Core {
        self.core_with(db, magpie, GOAL_DRIVER_ON)
    }

    fn core_with(&self, db: &Database, magpie: &Magpie, driver: &[&str]) -> Core {
        let owner = owner_args(&self.home);
        let args: Vec<&str> = driver
            .iter()
            .copied()
            .chain(owner.iter().map(String::as_str))
            .collect();
        let env = [("LINA_HOME", self.home.to_str().unwrap())];
        Core::launch(db, magpie, &env, &args)
    }

    /// `alpha` reads through `route` in its own conversation, and `meanwhile` runs while the server holds that read.
    async fn read_during(
        &self,
        core: &Core,
        script: &Script,
        route: &str,
        meanwhile: impl Future<Output = ()>,
    ) {
        self.holding.store(true, SeqCst);
        script.turn("app", &format!("mcp__{route}_look"), json!({}));
        let change = async {
            tokio::time::timeout(WAIT, self.started.notified())
                .await
                .expect("the read reaches the server");
            meanwhile.await;
            self.holding.store(false, SeqCst);
            self.release.notify_one();
        };
        tokio::join!(talk(core, "Read one row."), change);
    }
}

fn task(title: &str, connection: Value) -> Value {
    json!({"title": title, "purpose": title, "done_when": format!("{title}: RESULT.md names notes.md"),
        "proof": [{"kind": "file", "what": "notes.md"}], "kind": "other",
        "brief": format!("{title}, and upload notes.md."), "waits_for_connection": connection})
}

fn give(db: &Database, agent: &str, servers: &str) {
    db.lina_core(&["agent", "set", agent, "--mcp-servers", servers]);
}

async fn planned(s: &Store, goal: GoalId, title: &str) -> TaskId {
    let sql = format!("SELECT task_id FROM goals.tasks WHERE goal_id = $1 AND title = '{title}'");
    TaskId(wait_id(s, "the task was not planned", &sql, goal.0).await)
}

/// The to-do `task` waits on.
async fn wait_of(s: &Store, task: TaskId) -> Uuid {
    let sql = "SELECT held_by[1] FROM goals.tasks WHERE task_id = $1 AND held_by <> '{}'";
    wait_id(s, "the task waits on nothing", sql, task.0).await
}

async fn start_flow(core: &Core, agent: &str, route: &str) -> Value {
    // The core refuses a label other than the one in `mcp.json`.
    let account = if route == "home" { "personal" } else { "work" };
    let key = json!({"agent": agent, "route": route, "account": account});
    let (status, flow) = post_json(core, "/oauth/flows", Some(&key), true).await;
    assert!((200..300).contains(&status), "{flow}");
    flow
}

/// Hands `flow` the callback that carries `state`, and gives the status it is answered with.
async fn callback(core: &Core, flow: &Value, state: &Value) -> u16 {
    let path = format!(
        "/oauth/flows/{}/complete",
        flow["flow_id"].as_str().unwrap()
    );
    let query = format!("state={}&code=sample-code", state.as_str().unwrap());
    post_json(core, &path, Some(&json!({"query": query})), true)
        .await
        .0
}

async fn sign_in(core: &Core, agent: &str, route: &str) {
    let flow = start_flow(core, agent, route).await;
    assert_eq!(callback(core, &flow, &flow["state"]).await, 200);
}

async fn connection(core: &Core, agent: &str, route: &str) -> Value {
    let view = get_json(core, "/mcp/connections").await;
    let rows = view["connections"].as_array().unwrap();
    rows.iter()
        .find(|row| row["agent"] == agent && row["route"] == route)
        .unwrap()
        .clone()
}

/// Whether the last read of `agent` through `route` worked; null when none counts for the connection as it is now.
async fn read_ok(core: &Core, agent: &str, route: &str) -> Value {
    connection(core, agent, route).await["read"]["ok"].clone()
}

async fn sign_out(core: &Core, agent: &str, route: &str) {
    let row = connection(core, agent, route).await;
    let path = format!("/oauth/grants/{}/revoke", row["grant_id"].as_str().unwrap());
    let (status, ended) = post_json(core, &path, None, true).await;
    assert_eq!((status, &ended["revoked"]), (200, &json!(true)), "{ended}");
}

/// Saves the last read of `agent` through `route`, as a turn does when the read ends.
async fn save_read(s: &Store, agent: &str, route: &str, version: &Version, ok: bool) {
    let sql =
        "INSERT INTO permissions.mcp_checks (agent_id, route, kind, entry, sign_in, ok, detail)
        VALUES ($1, $2, 'read', $3, $4, $5, '{}') ON CONFLICT (agent_id, route, kind)
        DO UPDATE SET entry = EXCLUDED.entry, sign_in = EXCLUDED.sign_in, ok = EXCLUDED.ok";
    scoped(s, agent, async |tx| {
        tx.execute(
            sql,
            &[&agent, &route, &version.entry, &version.sign_in, &ok],
        )
        .await?;
        Ok(())
    })
    .await;
}

/// Holds each insert into `table` that meets `when`, until the connection given back unlocks 856.
async fn hold_inserts(db: &Database, table: &str, when: &str) -> tokio_postgres::Client {
    let (owner, connected) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connected);
    owner
        .batch_execute(&format!(
            "CREATE FUNCTION talk.hold() RETURNS trigger LANGUAGE plpgsql AS $$
                BEGIN PERFORM pg_advisory_xact_lock(856); RETURN NEW; END $$;
            CREATE TRIGGER hold BEFORE INSERT ON {table}
                FOR EACH ROW WHEN ({when}) EXECUTE FUNCTION talk.hold();
            SELECT pg_advisory_lock(856);"
        ))
        .await
        .unwrap();
    owner
}

/// How many sessions wait for the advisory lock of `key`, an SQL expression. The dispatcher of notifications passes on
/// its own clock, so its wait is left out.
async fn waiting_for(owner: &tokio_postgres::Client, key: &str) -> i64 {
    let sql = format!(
        "SELECT count(*) FROM pg_locks JOIN pg_database ON pg_database.oid = pg_locks.database
            WHERE datname = current_database() AND locktype = 'advisory' AND NOT granted
                AND ((classid::bigint << 32) | objid::bigint) = {key}
                AND pid NOT IN (SELECT pid FROM pg_stat_activity WHERE query LIKE '%/* dispatch */%')"
    );
    owner.query_one(&sql, &[]).await.unwrap().get(0)
}

/// What a step of `goal` that needs the `work` account of `alpha` waits on.
async fn wait_for(s: &Store, goal: GoalId, now: Option<&Version>) -> Option<Uuid> {
    shared(s, async |tx| {
        goals::connection::wait(tx, goal, &alpha(), "work", Some("work"), now).await
    })
    .await
    .map(|todo| todo.0)
}

#[tokio::test]
async fn only_a_read_by_the_goals_agent_starts_the_step_that_waits_for_that_account() {
    let (db, s) = store_agents("connection_wait", &["alpha", "beta"]).await;
    give(&db, "alpha", "work,home");
    give(&db, "beta", "work");
    let mail = Mail::start("connection_wait").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let script = Script::default();
    let add = [
        task(ORDER, json!({"route": "work", "account": "work"})),
        task(SHIP, json!({"route": "home"})),
    ];
    script.turn("goal", "plan", json!({"add": add}));
    let m = script.serve();
    let core = mail.core(&db, &m);
    let order = planned(&s, goal, ORDER).await;
    let ship = planned(&s, goal, SHIP).await;
    let (work, home) = (wait_of(&s, order).await, wait_of(&s, ship).await);
    let waits = async || {
        assert_eq!(todo_state(&s, work).await, "open");
        assert!(runs(&s, order).await.is_empty());
    };

    // The step and the to-do on the person's list both say which connection is waited for.
    let shown = item(&core, order.0).await;
    let wanted = json!({"route": "work", "account": "work"});
    assert_eq!(shown["state"], "waiting");
    assert_eq!(shown["task"]["waits_for_connection"], wanted);
    let shown = item(&core, work).await;
    assert_eq!(shown["on_person"], true);
    assert_eq!(shown["todo"]["connection"], wanted);

    // Callbacks: the other account's, then the right one twice. A sign-in alone starts nothing.
    let to_work = start_flow(&core, "alpha", "work").await;
    let to_home = start_flow(&core, "alpha", "home").await;
    assert_eq!(callback(&core, &to_work, &to_home["state"]).await, 400);
    assert_eq!(callback(&core, &to_home, &to_home["state"]).await, 200);
    assert_eq!(callback(&core, &to_work, &to_work["state"]).await, 200);
    assert_eq!(callback(&core, &to_work, &to_work["state"]).await, 409);
    sign_in(&core, "beta", "work").await;
    waits().await;
    assert_eq!(todo_state(&s, home).await, "open");

    // The agent's first read fails.
    mail.failing.store(true, SeqCst);
    script.turn("app", "mcp__work_look", json!({}));
    talk(&core, "Read one row.").await;
    assert_eq!(read_ok(&core, "alpha", "work").await, false);
    waits().await;
    mail.failing.store(false, SeqCst);

    // Another agent reads the same account.
    script.turn("beta", "mcp__work_look", json!({}));
    talk_agent(&core, "beta", "Read one row.").await;
    assert_eq!(read_ok(&core, "beta", "work").await, true);
    waits().await;

    // The agent reads its other account, which starts the other step only.
    script.turn("app", "mcp__home_look", json!({}));
    talk(&core, "Read one row.").await;
    wait_runs(&s, ship, 1).await;
    waits().await;

    // Its read through the account the step waits for starts the step, and one more read starts nothing again.
    for _ in 0..2 {
        script.turn("app", "mcp__work_look", json!({}));
        talk(&core, "Read one row.").await;
        assert_eq!(read_ok(&core, "alpha", "work").await, true);
        wait_runs(&s, order, 1).await;
    }
    let ended = "SELECT ended_by FROM goals.todos WHERE todo_id = $1";
    assert_eq!(q1::<String>(&s, ended, &[&work]).await, "core");
    assert_eq!(goal_runs(&s, goal).await.len(), 2);
}

#[tokio::test]
async fn a_read_that_ends_after_a_stop_or_a_changed_connection_starts_nothing() {
    let (db, s) = store("connection_wait_late").await;
    give(&db, "alpha", "work,notes");
    let mail = Mail::start("connection_wait_late").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let script = Script::default();
    let add = [
        task(ORDER, json!({"route": "work"})),
        task(SHIP, json!({"route": "notes"})),
    ];
    script.turn("goal", "plan", json!({"add": add}));
    let m = script.serve();
    let core = mail.core(&db, &m);
    let order = planned(&s, goal, ORDER).await;
    let ship = planned(&s, goal, SHIP).await;
    let (work, notes) = (wait_of(&s, order).await, wait_of(&s, ship).await);
    sign_in(&core, "alpha", "work").await;

    // The goal stops while the read is on its way. The read worked, and the step still waits once the goal resumes.
    // The core tells the stop in a turn of the same conversation, behind the read. It ends before the next message
    // comes, or that message would join it.
    let stop = async {
        assert!(shared(&s, async |tx| goals::goal_stop(tx, goal, "enough").await).await);
        until("the stop is not told", async || {
            app_turns(&s).await == ["running", "queued"]
        })
        .await;
    };
    mail.read_during(&core, &script, "work", stop).await;
    until("the turn that tells the stop does not end", async || {
        app_turns(&s).await == ["complete", "complete"]
    })
    .await;
    assert_eq!(read_ok(&core, "alpha", "work").await, true);
    assert_eq!(todo_state(&s, work).await, "open");
    assert!(shared(&s, async |tx| goals::goal_resume(tx, goal).await).await);

    // The account is signed in to again while the read is on its way.
    let again = sign_in(&core, "alpha", "work");
    mail.read_during(&core, &script, "work", again).await;
    assert_eq!(read_ok(&core, "alpha", "work").await, Value::Null);
    assert_eq!(todo_state(&s, work).await, "open");

    // The account is signed out after the server has answered and before the core saves the read.
    let owner = hold_inserts(&db, "talk.messages", "NEW.role = 'tool'").await;
    script.turn("app", "mcp__work_look", json!({}));
    let out = async {
        until("the result of the read is not held", async || {
            waiting_for(&owner, "856").await > 0
        })
        .await;
        sign_out(&core, "alpha", "work").await;
        owner
            .batch_execute("SELECT pg_advisory_unlock(856); DROP TRIGGER hold ON talk.messages;")
            .await
            .unwrap();
    };
    tokio::join!(talk(&core, "Read one row."), out);
    assert_eq!(todo_state(&s, work).await, "open");
    sign_in(&core, "alpha", "work").await;

    // The server is taken off the agent's list while the read is on its way. The read worked, and the step still waits
    // once the server is back on the list.
    let remove = async { give(&db, "alpha", "work") };
    mail.read_during(&core, &script, "notes", remove).await;
    give(&db, "alpha", "work,notes");
    assert_eq!(read_ok(&core, "alpha", "notes").await, true);
    assert_eq!(todo_state(&s, notes).await, "open");

    // The server's entry changes while the read is on its way.
    let change = async { mail.write(json!({"timeout": 50})) };
    mail.read_during(&core, &script, "notes", change).await;
    assert_eq!(read_ok(&core, "alpha", "notes").await, Value::Null);
    assert_eq!(todo_state(&s, notes).await, "open");
    assert!(goal_runs(&s, goal).await.is_empty());

    // Each step was still waiting: a read through the connection as it is now starts it.
    for (route, step) in [("work", order), ("notes", ship)] {
        script.turn("app", &format!("mcp__{route}_look"), json!({}));
        talk(&core, "Read one row.").await;
        wait_runs(&s, step, 1).await;
    }
}

/// A read can end after the plan looked at the connection and before it saves the step. The wait looks again under the
/// lock such a read is saved under.
#[tokio::test]
async fn no_wait_opens_once_the_agent_has_read_through_the_connection_as_the_plan_found_it() {
    let (_db, s) = store_agents("connection_wait_seen", &["alpha", "beta"]).await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let version = |entry: &str, sign_in: Option<u128>| Version {
        entry: entry.to_owned(),
        sign_in: sign_in.map(Uuid::from_u128),
    };
    let now = version("entry", Some(2));
    let todo = wait_for(&s, goal, Some(&now)).await;
    assert!(todo.is_some(), "no read yet");

    let others = [
        ("beta", "work", version("entry", Some(2)), true),
        ("alpha", "home", version("entry", Some(2)), true),
        ("alpha", "work", version("earlier entry", Some(2)), true),
        ("alpha", "work", version("entry", Some(1)), true),
        ("alpha", "work", version("entry", None), true),
        ("alpha", "work", version("entry", Some(2)), false),
    ];
    for (n, (agent, route, read, ok)) in others.iter().enumerate() {
        save_read(&s, agent, route, read, *ok).await;
        assert_eq!(wait_for(&s, goal, Some(&now)).await, todo, "read {n}");
    }

    save_read(&s, "alpha", "work", &now, true).await;
    assert_eq!(wait_for(&s, goal, Some(&now)).await, None);
    // The plan found the account signed out, so no earlier read counts.
    assert_eq!(wait_for(&s, goal, None).await, todo);
}

#[tokio::test]
async fn an_answer_does_not_stand_for_the_read_and_the_goal_session_reads_but_sends_nothing() {
    let (db, s) = store("connection_wait_answer").await;
    give(&db, "alpha", "files");
    let home = temp_dir("connection_wait_answer");
    let log = home.join("calls.log");
    let server = json!({"command": env!("CARGO_BIN_EXE_mcp-fixture"), "args": [log]});
    let file = json!({"mcpServers": {"files": server}}).to_string();
    std::fs::write(home.join("mcp.json"), file).unwrap();
    let (goal, conv, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let script = Script::default();
    let connection = json!({"route": "files"});
    script.turn(
        "goal",
        "plan",
        json!({"add": [task(ORDER, connection.clone())]}),
    );
    let m = script.serve();
    let core = driver_home(&db, &m, &home);
    let order = planned(&s, goal, ORDER).await;
    let wait = wait_of(&s, order).await;

    // The to-do says beforehand that it takes no answer.
    let accepts = item(&core, wait).await["todo"]["accepts"].clone();
    assert_eq!(accepts, json!({"options": [], "reason": "no_answer"}));

    // Neither the person's words, their check, nor the agent's own word ends the wait.
    let path = format!("/goals/items/{wait}/answer");
    for words in ["It works.", ""] {
        post_err(&core, &path, json!({"text": words}), 409, "waits_for_read").await;
    }
    script.add([
        ("app", close_todo(wait, "It works.", "evidence")),
        ("app", text("It stays open.")),
    ]);
    talk(&core, "Close it.").await;
    let closing = asked(&m, "app").pop().unwrap();
    assert!(tool_results(&closing)[0]["error"].is_string());
    assert_eq!(todo_state(&s, wait).await, "open");
    assert!(runs(&s, order).await.is_empty());

    // The goal's session has its agent's connection for reads alone. Its read starts the step, and a step planned
    // after it has nothing left to wait for.
    script.add([
        ("goal", call("mcp__files_echo", json!({"text": "send"}))),
        ("goal", call("mcp__files_look", json!({"text": "read"}))),
        (
            "goal",
            call("plan", json!({"add": [task(SHIP, connection)]})),
        ),
        ("goal", text("Both steps go on.")),
    ]);
    wait_settled(&s, conv).await;
    talk_item(&core, goal.0, "Go on.").await;
    wait_runs(&s, order, 1).await;
    let ship = planned(&s, goal, SHIP).await;
    wait_runs(&s, ship, 1).await;
    let calls = std::fs::read_to_string(&log).unwrap();
    let calls: Vec<&str> = calls
        .lines()
        .filter_map(|line| line.strip_prefix("call "))
        .collect();
    assert_eq!(calls, ["look"]);
}

/// The turn runs its own tool calls, so it must go on with them while the check of a read waits for a lock that one of
/// them holds.
#[tokio::test]
async fn a_read_that_ends_while_a_plan_of_the_same_answer_is_saved_does_not_block_the_turn() {
    let (db, s) = store("connection_wait_same_answer").await;
    give(&db, "alpha", "notes");
    let mail = Mail::start("connection_wait_same_answer").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let script = Script::default();
    // The engine passes results on in the order of the calls, so the read comes first.
    let look = ("look".to_owned(), "mcp__notes_look".to_owned(), json!({}));
    let add = json!({"add": [task(ORDER, json!({"route": "notes"}))]});
    let plan = ("plan".to_owned(), "plan".to_owned(), add);
    script.add([
        ("goal", Reply::Calls(vec![look, plan])),
        ("goal", text("The step goes on.")),
    ]);
    let m = script.serve();
    // No goal driver, which takes the events lock too. The loop that tells of run activity still does, every 10 s.
    let core = mail.core_with(&db, &m, &[]);

    // The plan saves its step under the events lock.
    let owner = hold_inserts(&db, "goals.tasks", "true").await;
    mail.holding.store(true, SeqCst);
    let mut turn = std::pin::pin!(talk_item(&core, goal.0, "Go on."));
    let read_ends = async {
        tokio::time::timeout(WAIT, mail.started.notified())
            .await
            .expect("the read reaches the server");
        until("the plan is not held", async || {
            waiting_for(&owner, "856").await > 0
        })
        .await;
        mail.holding.store(false, SeqCst);
        mail.release.notify_one();
        // One of the two is that loop, which stays in line until the plan ends. The other is the check of the read.
        until(
            "the check of the read does not wait for the plan",
            async || waiting_for(&owner, "hashtextextended('public.events', 0)").await == 2,
        )
        .await;
        owner
            .batch_execute("SELECT pg_advisory_unlock(856)")
            .await
            .unwrap();
    };
    tokio::select! {
        _ = &mut turn => panic!("the turn ends while its plan is held"),
        () = read_ends => {}
    }
    tokio::time::timeout(WAIT, turn)
        .await
        .expect("the turn ends once its plan goes on");

    // The check was saved before the turn ended, and it ended the wait the plan had opened.
    assert_eq!(read_ok(&core, "alpha", "notes").await, true);
    let wait = wait_of(&s, planned(&s, goal, ORDER).await).await;
    assert_eq!(todo_state(&s, wait).await, "done");
}

#[tokio::test]
async fn a_step_waits_only_for_a_connection_of_its_agent_and_a_dropped_step_ends_its_wait() {
    let (db, s) = store("connection_wait_drop").await;
    give(&db, "alpha", "work");
    let mail = Mail::start("connection_wait_drop").await;
    let (goal, _, _) = open_goal(&s, "alpha", "Order chairs", "Order the chairs.", &[]).await;
    let script = Script::default();
    let plan = |connection| {
        (
            "goal",
            call("plan", json!({"add": [task(ORDER, connection)]})),
        )
    };
    let mut handed = task(ORDER, json!({"route": "work"}));
    handed["agent"] = json!("beta");
    script.add([
        ("goal", call("plan", json!({"add": [handed]}))),
        plan(json!({"route": "home"})),
        plan(json!({"route": "work", "account": "personal"})),
        plan(json!({"route": "work"})),
        (
            "goal",
            call("plan", json!({"drop": [{"task": 1, "why": "Not needed."}]})),
        ),
        ("goal", text("The step is dropped.")),
    ]);
    let m = script.serve();
    let _core = mail.core(&db, &m);
    wait_asked(&m, "goal", 6).await;
    let requests = asked(&m, "goal");
    let refused: Vec<bool> = tool_results(&requests[5])
        .iter()
        .map(|result| result["error"].is_string())
        .collect();
    assert_eq!(refused, [true, true, true, false, false]);
    let waits = "SELECT state, ended_by FROM goals.todos WHERE goal_id = $1 AND once_key LIKE 'connection:%'";
    let waits: Vec<(String, Option<String>)> = rows2(&s, waits, &[&goal.0]).await;
    assert_eq!(waits, [("done".to_owned(), Some("core".to_owned()))]);
    assert!(goal_runs(&s, goal).await.is_empty());
}
