//! One agent hands a part of its goal to another as a linked goal (lina#1321): the first goal waits for it as for a
//! task and goes on when it is done, and each agent works only in its own conversations.

use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "these tests start their core with no arguments")]
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, Reading, Stand};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const PART: &str = "Look up vendors";

/// The plain subagent is offered `artifact`, a goal session `plan`, whose agent its system prompt names, and every
/// other request is a conversation's.
fn session(request: &Request) -> &'static str {
    let offered = |name: &str| {
        let tools = request.body["tools"].as_array();
        tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == name))
    };
    if offered("artifact") {
        "worker"
    } else if !offered("plan") {
        "app"
    } else if content(&request.body["messages"][0]).contains("You are alpha, a LINA agent.") {
        "alpha"
    } else {
        "beta"
    }
}

/// One session's requests, in the order they were answered.
fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect()
}

fn content(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
}

/// The results of the tool calls a request carries, in call order.
fn results(request: &Request) -> Vec<Value> {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(content(message)).unwrap())
        .collect()
}

/// One call of the tool, under an id no other call of the test binary has.
fn calling(name: &str, arguments: Value) -> (String, String, Value) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    (id, name.to_owned(), arguments)
}

fn call(name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![calling(name, arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn done(line: &str) -> Value {
    json!({"state": "done", "line": line, "worked": ["The part came back."], "failed": []})
}

/// A plan that hands the one part to `agent`.
fn handing(agent: &str) -> Value {
    json!({"add": [{
        "title": PART,
        "purpose": "Find five chair vendors",
        "done_when": "vendors.md lists five vendors",
        "kind": "other",
        "brief": "Find five chair vendors.",
        "agent": agent,
    }]})
}

fn opening() -> [(&'static str, Reply); 2] {
    let goal = json!({"title": "Buy chairs", "purpose": "Chairs to sit on", "direction": "Have beta look up five vendors."});
    [
        ("app", call("goal_open", goal)),
        ("app", text("The goal is open.")),
    ]
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A store with alpha and beta served.
async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    for agent in ["alpha", "beta"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// The first column of the rows `sql` gives, read as `agent`, whose memory rows are the only ones it sees.
async fn column<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    store: &Store,
    agent: &str,
    sql: &str,
) -> Vec<T> {
    store
        .scoped(&AgentId::new(agent), async |transaction| {
            let rows = transaction.query(sql, &[]).await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

/// The one value `sql` gives.
async fn one<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    store: &Store,
    agent: &str,
    sql: &str,
) -> T {
    let mut values = column(store, agent, sql).await;
    assert_eq!(values.len(), 1, "{sql}");
    values.remove(0)
}

/// Every conversation that holds a turn or a message of the agent.
async fn conversations(store: &Store, agent: &str) -> Vec<String> {
    column(
        store,
        agent,
        "SELECT conversation_id::text FROM memory.turns UNION SELECT conversation_id FROM memory.messages ORDER BY 1",
    )
    .await
}

/// Whether the agent has no turn queued or running.
async fn settled(store: &Store, agent: &str) -> bool {
    let sql = "SELECT NOT EXISTS (SELECT FROM memory.turns WHERE state IN ('queued', 'running'))";
    one(store, agent, sql).await
}

async fn stand(store: &Store, goal: Uuid) -> Stand {
    store
        .shared(async |transaction| work::stand(transaction, GoalId(goal)).await)
        .await
        .unwrap()
        .unwrap()
}

/// The messages of a talk history.
async fn history(core: &Core, path: &str) -> Vec<Value> {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .get(format!("{api}{path}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    let body: Value = response.json().await.unwrap();
    body["messages"].as_array().unwrap().clone()
}

/// How many messages of the history point at the item.
fn cards(history: &[Value], item: Uuid) -> usize {
    let card = json!({"kind": "item", "id": item.to_string()});
    history
        .iter()
        .filter(|message| message["ref"] == card)
        .count()
}

/// Posts the person's message to alpha and reads its turn to the end.
async fn talk(core: &Core, message: &str) {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

#[tokio::test]
async fn the_first_goal_waits_for_the_handed_part_and_goes_on_when_it_is_done() {
    let (database, store) = store("handoff_done").await;
    let (gate, held) = mpsc::channel();
    // beta's own part is not code, so the core runs it with its plain subagent and verifies it like any run.
    let own = json!({"add": [{
        "title": "Read the vendor sites",
        "purpose": "Read what the vendors publish",
        "done_when": "RESULT.md names vendors.md",
        "kind": "other",
        "brief": "Write vendors.md.",
        "tool": "subagent",
    }]});
    let line = "Five vendors are in vendors.md.";
    let result = "result: done\nstands: Five vendors are listed.\nnext: Pick one.\nartifacts: vendors.md\n\nSee the file.";
    let mut replies = Vec::from(opening());
    replies.extend([
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", Reply::GatedCalls(vec![calling("plan", own)], held)),
        ("beta", text("One look-up is planned.")),
        (
            "worker",
            call(
                "artifact",
                json!({"name": "vendors.md", "text": "Five vendors."}),
            ),
        ),
        ("worker", text(result)),
        ("beta", call("goal_set", done(line))),
        ("beta", text("My part is done.")),
        ("alpha", call("goal_set", done("The vendors are listed."))),
        ("alpha", text("The goal is done.")),
    ]);
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Buy chairs, and have beta look up five vendors.").await;

    until(
        "alpha's plan turn did not end with beta woken",
        async || {
            asked(&magpie, "beta").len() == 1
                && asked(&magpie, "alpha").len() == 2
                && settled(&store, "alpha").await
        },
    )
    .await;
    let goal: Uuid = one(
        &store,
        "alpha",
        "SELECT goal_id FROM work.goals WHERE agent = 'alpha'",
    )
    .await;
    let task: Uuid = one(
        &store,
        "alpha",
        "SELECT task_id FROM work.tasks WHERE doer = 'beta'",
    )
    .await;
    let linked: Uuid = one(
        &store,
        "beta",
        "SELECT goal_id FROM work.goals WHERE agent = 'beta' AND state = 'open'",
    )
    .await;
    let carried: Uuid = one(
        &store,
        "beta",
        "SELECT task_id FROM work.goals WHERE agent = 'beta'",
    )
    .await;
    assert_eq!(carried, task);
    assert_eq!(
        results(&asked(&magpie, "alpha")[1]),
        [json!({"tasks": [{"n": 1, "title": PART, "goal": linked}]})]
    );
    let woken = &asked(&magpie, "beta")[0];
    let digest = content(&woken.body["messages"][1]);
    assert!(
        digest.contains("Direction: Find five chair vendors.\nStand: running"),
        "{digest}"
    );
    assert!(
        digest.contains("Decided:\n- vendors.md lists five vendors"),
        "{digest}"
    );
    let app = history(&core, "/agents/alpha/talk").await;
    assert_eq!(cards(&app, linked), 1, "{app:?}");
    let waiting = stand(&store, goal).await;
    assert_eq!(waiting.reading, Reading::Waiting);
    assert_eq!(waiting.detail, [format!("beta: {PART}")]);
    // The words of the handoff are alpha's own reply, in its goal's talk.
    let talked = history(&core, &format!("/work/items/{goal}/talk")).await;
    assert!(
        talked
            .iter()
            .any(|message| content(message) == "I handed the vendor look-up to beta."),
        "{talked:?}"
    );

    gate.send(()).unwrap();
    until("alpha did not end its goal", async || {
        let sql = "SELECT state FROM work.goals WHERE agent = 'alpha'";
        one::<String>(&store, "alpha", sql).await == "done"
            && asked(&magpie, "alpha").len() == 4
            && settled(&store, "alpha").await
            && settled(&store, "beta").await
    })
    .await;
    let handed: Vec<String> = column(
        &store,
        "alpha",
        "SELECT unnest(ARRAY[t.state, t.line, (SELECT count(*) FROM work.runs r WHERE r.task_id = t.task_id)::text])
         FROM work.tasks t WHERE t.doer = 'beta'",
    )
    .await;
    assert_eq!(handed, ["done", line, "0"]);
    let run: Vec<String> = column(
        &store,
        "beta",
        "SELECT concat_ws(' ', r.tool, r.state, r.verified_by)
         FROM work.runs r JOIN work.tasks t USING (task_id) JOIN work.goals g USING (goal_id)
         WHERE g.agent = 'beta'",
    )
    .await;
    assert_eq!(run, ["subagent proven core"]);
    let woken = &asked(&magpie, "alpha")[2];
    let digest = content(&woken.body["messages"][1]);
    // What beta ended with reaches alpha.
    assert!(
        digest.contains(&format!(
            "[done] done when: vendors.md lists five vendors; handed to beta: {line}"
        )),
        "{digest}"
    );
    assert!(
        digest.contains("Why you are woken: decide what is next"),
        "{digest}"
    );

    // alpha's turns and messages are in its two conversations and beta's in its goal's alone, so every turn of
    // alpha's conversations ran as alpha.
    let own: Vec<String> = column(
        &store,
        "alpha",
        "SELECT conversation_id::text FROM memory.conversations ORDER BY 1",
    )
    .await;
    assert_eq!(own.len(), 2);
    assert_eq!(conversations(&store, "alpha").await, own);
    let part: Vec<String> = column(
        &store,
        "beta",
        "SELECT conversation_id::text FROM work.goals WHERE agent = 'beta'",
    )
    .await;
    assert_eq!(conversations(&store, "beta").await, part);
    // Every answer on alpha's talk path is alpha's; the rest there are the two goals' cards.
    let app = history(&core, "/agents/alpha/talk").await;
    let answers: Vec<&str> = app
        .iter()
        .filter(|message| message["role"] == "assistant" && !content(message).is_empty())
        .map(content)
        .collect();
    assert_eq!(answers, ["The goal is open."]);
    assert_eq!((cards(&app, goal), cards(&app, linked)), (1, 1));
}

#[tokio::test]
async fn a_part_goes_only_to_another_served_agent_and_dropping_it_stops_the_linked_goal() {
    let (database, store) = store("handoff_dropped").await;
    // beta's session is held for the whole test.
    let (_gate, held) = mpsc::channel();
    let why = "The person bought them already.";
    let mut replies = Vec::from(opening());
    replies.extend([
        ("alpha", call("plan", handing("alpha"))),
        ("alpha", call("plan", handing("gamma"))),
        ("alpha", call("plan", handing("beta"))),
        (
            "alpha",
            call(
                "verify",
                json!({"task": 1, "verdict": "retry", "note": "again"}),
            ),
        ),
        (
            "alpha",
            call("plan", json!({"drop": [{"task": 1, "why": why}]})),
        ),
        ("alpha", text("I took the part back.")),
        ("beta", Reply::GatedCalls(Vec::new(), held)),
    ]);
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Buy chairs, and have beta look up five vendors.").await;

    until("alpha did not drop the part", async || {
        asked(&magpie, "alpha").len() >= 6
    })
    .await;
    let results = results(&asked(&magpie, "alpha")[5]);
    let [own, unknown, handed, retried, _] = results.as_slice() else {
        panic!("five results expected: {results:?}");
    };
    assert_eq!(
        own["error"],
        "you cannot hand a part to yourself: plan it with no agent"
    );
    assert_eq!(
        unknown["error"],
        "the core serves no agent 'gamma'; it serves: alpha, beta"
    );
    // The refused calls planned nothing, so the part handed to beta is the first task.
    assert_eq!(handed["tasks"][0]["n"], 1);
    // A handed task takes no run.
    assert!(retried["error"].is_string(), "{retried}");
    let runs: i64 = one(&store, "alpha", "SELECT count(*) FROM work.runs").await;
    assert_eq!(runs, 0);
    let linked: Vec<String> = column(
        &store,
        "beta",
        "SELECT concat_ws(' | ', goal_id, state, state_why) FROM work.goals WHERE agent = 'beta'",
    )
    .await;
    let goal = handed["tasks"][0]["goal"].as_str().unwrap();
    assert_eq!(linked, [format!("{goal} | stopped | {why}")]);
}

#[tokio::test]
async fn a_linked_goal_that_stops_gives_the_first_goal_the_move_with_its_why() {
    let (database, store) = store("handoff_part_stopped").await;
    let why = "No vendor ships here.";
    let mut replies = Vec::from(opening());
    replies.extend([
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        (
            "beta",
            call("goal_set", json!({"state": "stopped", "why": why})),
        ),
        ("beta", text("I stopped my part.")),
        (
            "alpha",
            call("goal_set", json!({"state": "stopped", "why": why})),
        ),
        ("alpha", text("The goal is stopped.")),
    ]);
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Buy chairs, and have beta look up five vendors.").await;

    until("alpha was not woken for the stopped part", async || {
        asked(&magpie, "alpha").len() == 4 && settled(&store, "alpha").await
    })
    .await;
    let woken = &asked(&magpie, "alpha")[2];
    let digest = content(&woken.body["messages"][1]);
    assert!(
        digest.contains(&format!("; handed to beta, whose goal stopped: {why}")),
        "{digest}"
    );
    assert!(
        digest.contains("Why you are woken: decide what is next"),
        "{digest}"
    );
}

#[tokio::test]
async fn stopping_the_first_goal_stops_every_linked_goal_under_it() {
    let (database, store) = store("handoff_stopped").await;
    let (gate, held) = mpsc::channel();
    // The session of the part beta hands back is held for the whole test.
    let (_part, part_held) = mpsc::channel();
    // beta's own task takes no machine here, so its run stays queued; beta hands a part on, to alpha.
    let own = json!({
        "title": "Call the vendors",
        "purpose": "Ask the vendors for prices",
        "done_when": "RESULT.md has their prices",
        "kind": "other",
        "brief": "Ask each vendor for a price.",
    });
    let mut both = handing("alpha");
    both["add"].as_array_mut().unwrap().insert(0, own);
    let mut replies = Vec::from(opening());
    replies.extend([
        ("alpha", call("plan", handing("beta"))),
        ("alpha", text("I handed the vendor look-up to beta.")),
        ("beta", Reply::GatedCalls(vec![calling("plan", both)], held)),
        ("beta", text("Both are planned.")),
        ("alpha", Reply::GatedCalls(Vec::new(), part_held)),
    ]);
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Buy chairs, and have beta look up five vendors.").await;

    until("alpha's plan turn did not end", async || {
        asked(&magpie, "alpha").len() == 2 && settled(&store, "alpha").await
    })
    .await;
    let goal: Uuid = one(
        &store,
        "alpha",
        "SELECT goal_id FROM work.goals WHERE agent = 'alpha' AND task_id IS NULL",
    )
    .await;
    gate.send(()).unwrap();
    until("beta's own task was not queued", async || {
        let sql = "SELECT state FROM work.runs";
        asked(&magpie, "beta").len() == 2
            && settled(&store, "beta").await
            && column::<String>(&store, "beta", sql).await == ["queued"]
    })
    .await;

    let why = "The person cancelled the order.";
    let stopped = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            work::goal_stop(transaction, GoalId(goal), why).await
        })
        .await
        .unwrap();
    assert!(stopped);
    let goals: Vec<String> = column(
        &store,
        "alpha",
        "SELECT concat_ws(' | ', agent, state, state_why) FROM work.goals ORDER BY created_at",
    )
    .await;
    assert_eq!(
        goals,
        ["alpha", "beta", "alpha"].map(|agent| format!("{agent} | stopped | {why}"))
    );
    let runs: Vec<String> = column(&store, "beta", "SELECT state FROM work.runs").await;
    assert_eq!(runs, ["cancelled"]);
}
