//! The goal session (lina#1080, build 3 design on lina#1306) through the real `lina-core serve`, a mock magpie keyed by
//! session and a scripted runner on the runner protocol: a line in the conversation becomes a goal with one card and
//! tasks; a run the core rejects is followed up once by a rule, and that follow-up keeps a brief the session revised;
//! after that the session asks the person; a usage
//! limit leaves its run waiting for the reset, and a retry waits for room under the live limit; a goal is done only
//! when every run has a verdict, and the core writes no message for it; and the person's words reach a goal's session
//! once, at its next wake or its next step, again after a wake that failed (three in a row at most) or at the next turn
//! after the person stopped the one that carried them, while the conversation's own steps carry one note on the goals.

use lina_mock_magpie as magpie;
mod opening;
mod server;
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Answer, Check, Claim, End, GoalId, NewRun, NewTask, NewTodo, OpenedBy, Reading, RunId,
    SettingsEdit, SettingsWrite, Stand, StartedBy, TaskId, TaskKind,
};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use tokio::net::TcpListener;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// A result that names the file its run made; the run is proven only once that file is uploaded.
const NOTES: &str = "result: done\nstands: Five vendors are listed.\nnext: Pick one.\nartifacts: notes.md\n\nSee the file.";

const BLOCKED: &str = "result: blocked\nstands: The vendors' site was down.\nnext: Try again later.\n\nNothing was read.";

/// The cause the core gives a run whose result names a file it never uploaded.
const NOT_UPLOADED: &str = "exit: notes.md was not uploaded";

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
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

/// The messages of a request after its system prompt.
fn messages(request: &Request) -> Vec<Value> {
    request.body["messages"].as_array().unwrap()[1..].to_vec()
}

fn content(message: &Value) -> String {
    opening::text(message)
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

fn failed() -> Reply {
    Reply::Status(500, r#"{"error":{"message":"magpie broke"}}"#.to_owned())
}

fn done(line: &str) -> Value {
    json!({"state": "done", "line": line, "worked": ["The rules followed the runs up."], "failed": []})
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A store with alpha served.
async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// What a scripted machine says it has.
fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true})
}

/// A machine named box, joined, and its token.
async fn machine(store: &Store) -> String {
    let token = "synthetic-token-box".to_owned();
    let joined = store
        .shared(async |transaction| {
            let keeper = AgentId::new("alpha");
            work::machine_invite(transaction, "box", &keeper, "box", Duration::from_secs(600))
                .await?;
            work::machine_join(transaction, "box", &token).await
        })
        .await
        .unwrap();
    assert!(joined.is_some());
    token
}

fn task(title: &str, kind: TaskKind) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title}: RESULT.md names notes.md"),
        kind,
        brief: format!("{title}, and upload notes.md."),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

/// alpha's open goal in a conversation of kind goal, with these tasks planned, as its session would plan them.
async fn goal(store: &Store, title: &str, tasks: Vec<NewTask>) -> (GoalId, Uuid, Vec<TaskId>) {
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                title,
                "do it well",
                None,
                None,
            )
            .await?;
            let tasks = if tasks.is_empty() {
                Vec::new()
            } else {
                work::plan_change(transaction, goal, &tasks, &[]).await?
            };
            Ok((goal, conversation, tasks))
        })
        .await
        .unwrap()
}

/// A goal with one task of another kind than code.
async fn one_task(store: &Store) -> (GoalId, Uuid, TaskId) {
    let (goal, conversation, tasks) = goal(
        store,
        "Find chair vendors",
        vec![task("Collect vendors", TaskKind::Other { doer: None })],
    )
    .await;
    (goal, conversation, tasks[0])
}

async fn stand(store: &Store, goal: GoalId) -> Stand {
    store
        .shared(async |transaction| work::stand(transaction, goal).await)
        .await
        .unwrap()
        .unwrap()
}

/// Waits until the goal reads `reading` with this detail, and returns that stand.
async fn reads(store: &Store, goal: GoalId, reading: Reading, detail: &[&str]) -> Stand {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let now = stand(store, goal).await;
        if now.reading == reading && now.detail == detail {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "the goal reads {now:?}, not {reading:?} {detail:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[derive(Debug)]
struct Run {
    id: RunId,
    attempt: i32,
    state: String,
    started_by: String,
    verified_by: Option<String>,
    cause: String,
    brief: String,
    not_before: SystemTime,
    claim: Option<Uuid>,
}

/// The runs of the task, first attempt first, or of every task of the goal when `task` is the goal's id.
async fn runs_where(store: &Store, column: &str, id: Uuid) -> Vec<Run> {
    let sql = format!(
        "SELECT r.run_id, r.attempt, r.state, r.started_by, r.verified_by, r.cause, r.brief, r.not_before, r.claim
         FROM work.runs r JOIN work.tasks t USING (task_id) WHERE t.{column} = $1 ORDER BY t.n, r.attempt"
    );
    store
        .shared(async |transaction| {
            Ok(transaction
                .query(&sql, &[&id])
                .await?
                .iter()
                .map(|row| Run {
                    id: RunId(row.get(0)),
                    attempt: row.get(1),
                    state: row.get(2),
                    started_by: row.get(3),
                    verified_by: row.get(4),
                    cause: row.get(5),
                    brief: row.get(6),
                    not_before: row.get(7),
                    claim: row.get(8),
                })
                .collect())
        })
        .await
        .unwrap()
}

async fn runs(store: &Store, task: TaskId) -> Vec<Run> {
    runs_where(store, "task_id", task.0).await
}

async fn goal_runs(store: &Store, goal: GoalId) -> Vec<Run> {
    runs_where(store, "goal_id", goal.0).await
}

/// One value the shared read of `sql` with the one parameter `id` gives.
async fn one<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    store: &Store,
    sql: &str,
    id: Uuid,
) -> T {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction.query_one(sql, &[&id]).await?.get(0))
        })
        .await
        .unwrap()
}

async fn goal_state(store: &Store, goal: GoalId) -> String {
    one(
        store,
        "SELECT state FROM work.goals WHERE goal_id = $1",
        goal.0,
    )
    .await
}

/// The states of the turns of alpha's conversations other than a goal's.
async fn app_turns(store: &Store) -> Vec<String> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT t.state FROM memory.turns t JOIN memory.conversations c USING (conversation_id)
                     WHERE c.kind <> 'goal' ORDER BY t.seq",
                    &[],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap()
}

/// Whether no turn of the conversation is queued or running.
async fn settled(store: &Store, conversation: Uuid) -> bool {
    one(
        store,
        "SELECT NOT EXISTS (SELECT FROM memory.turns WHERE conversation_id = $1 AND state IN ('queued', 'running'))",
        conversation,
    )
    .await
}

/// The conversation's turns in order, each as (id, state).
async fn turns(store: &Store, conversation: Uuid) -> Vec<(String, String)> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT turn_id::text, state FROM memory.turns WHERE conversation_id = $1 ORDER BY seq",
                    &[&conversation],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap()
}

/// alpha's messages from the person, oldest first, each as (conversation, native).
async fn persons(store: &Store) -> Vec<(String, Value)> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT conversation_id, coalesce(native, '{}') FROM memory.messages
                     WHERE role = 'user' AND speaker = 'owner' ORDER BY message_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap()
}

/// The id of the person's message with these words.
async fn said_id(store: &Store, words: &str) -> i64 {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT message_id FROM memory.messages
                     WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0",
                    &[&words],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// How many of alpha's messages point at the item.
async fn pointing(store: &Store, item: Uuid) -> i64 {
    one(
        store,
        "SELECT count(*) FROM memory.messages WHERE native #>> '{ref,id}' = $1::uuid::text",
        item,
    )
    .await
}

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

async fn get(core: &Core, path: &str) -> Value {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response.json().await.unwrap()
}

/// The messages of a talk history.
async fn history(core: &Core, path: &str) -> Vec<Value> {
    get(core, path).await["messages"]
        .as_array()
        .unwrap()
        .clone()
}

/// How many messages of alpha's talk history point at the item.
async fn cards(core: &Core, item: Uuid) -> usize {
    let card = json!({"kind": "item", "id": item.to_string()});
    history(core, "/agents/alpha/talk")
        .await
        .iter()
        .filter(|message| message["ref"] == card)
        .count()
}

/// The goal's runs queued or running.
async fn live(store: &Store, goal: GoalId) -> usize {
    goal_runs(store, goal)
        .await
        .iter()
        .filter(|run| ["queued", "running"].contains(&run.state.as_str()))
        .count()
}

/// Posts the person's message to alpha and reads its turn to the end: the data of each frame, by its event.
async fn talk(core: &Core, message: &str) -> Vec<(String, Value)> {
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
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name));
            Some((
                field("event: ")?.to_owned(),
                serde_json::from_str(field("data: ")?).unwrap(),
            ))
        })
        .collect()
}

/// Stops every turn of alpha, as the person's stop does.
async fn stop(core: &Core) {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk/stop", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

/// A scripted runner: the machine's token on the core's runner paths.
struct Runner {
    client: reqwest::Client,
    base: String,
    token: String,
}

/// A run the runner was given.
struct Given {
    run: RunId,
    claim: Uuid,
    brief: String,
}

impl Runner {
    fn new(core: &Core, token: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: format!("{}/runner", api(core)),
            token: token.to_owned(),
        }
    }

    /// The run one poll gives, if any.
    async fn poll(&self) -> Option<Given> {
        let response = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token)
            .json(&json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts()}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let answer: Value = response.json().await.unwrap();
        let run = &answer["run"];
        let id = |key: &str| run[key].as_str().unwrap().parse::<Uuid>().unwrap();
        (!run.is_null()).then(|| Given {
            run: RunId(id("run")),
            claim: id("claim"),
            brief: run["brief"].as_str().unwrap().to_owned(),
        })
    }

    /// The next run, once one is given.
    async fn take(&self) -> Given {
        let mut given = None;
        until("no run is given", async || {
            given = self.poll().await;
            given.is_some()
        })
        .await;
        given.unwrap()
    }

    async fn end(&self, given: &Given, report: Value) -> StatusCode {
        let mut report = report;
        report["claim"] = json!(given.claim);
        self.client
            .post(format!("{}/runs/{}/end", self.base, given.run.0))
            .bearer_auth(&self.token)
            .json(&report)
            .send()
            .await
            .unwrap()
            .status()
    }

    /// Ends the run as its tool exited with this result.
    async fn exit(&self, given: &Given, result: &str) {
        let report = json!({"cause": "exit", "exit_code": 0, "result": result, "head": null});
        assert_eq!(self.end(given, report).await, StatusCode::NO_CONTENT);
    }

    async fn upload(&self, given: &Given, name: &str, bytes: &'static [u8]) {
        let sha256: String = lina_core::artifacts::sha256(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let response = self
            .client
            .put(format!(
                "{}/runs/{}/artifacts/{name}",
                self.base, given.run.0
            ))
            .bearer_auth(&self.token)
            .header("x-lina-claim", given.claim.to_string())
            .header("x-lina-sha256", sha256)
            .body(bytes)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
}

/// A goal session's prompt is the prompt of a conversation, then how to drive a goal (lina#1511).
#[tokio::test]
async fn a_goal_sessions_prompt_is_a_conversations_then_goal_md() {
    let (database, _store) = store("goal_prompt").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "Find chair vendors", "purpose": "Chairs to choose from", "direction": "Five office chair vendors."}),
                ),
            ),
            ("app", text("The goal is open.")),
            ("goal", text("Nothing to plan yet.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Find me five office chair vendors.").await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;

    let base = [
        include_str!("../../../library/base/how-lina-works.md"),
        include_str!("../../../library/base/talking-to-the-person.md"),
        include_str!("../../../library/base/cards-and-questions.md"),
    ]
    .map(str::trim)
    .join("\n\n");
    let requests = asked(&magpie, "goal");
    // On the engine the calendar opens the turn's first message, and the system prompt is the stored prompt alone.
    opening::digest(&requests[0].body["messages"][1]);
    let system = requests[0].body["messages"][0]["content"].as_str().unwrap();
    let rest = system.strip_prefix(&base).unwrap_or_else(|| {
        let opening: String = system.chars().take(300).collect();
        panic!("{opening:?} does not start with the base texts")
    });
    assert_eq!(
        rest,
        format!(
            "\n\nYou are alpha, a LINA agent.\n\n{}",
            include_str!("../src/goal.md").trim()
        )
    );
}

#[tokio::test]
async fn a_line_in_the_conversation_becomes_a_goal_with_tasks() {
    let (database, store) = store("goal_w1").await;
    let (gate, held) = mpsc::channel();
    let add = |title: &str, done_when: &str| json!({"title": title, "purpose": format!("{title}, as asked"), "done_when": done_when, "kind": "other", "brief": format!("{title}.")});
    let plan = json!({"add": [
        add("Collect vendors", "RESULT.md names vendors.md, which lists five vendors"),
        add("Collect prices", "RESULT.md names prices.md, which gives each vendor's price"),
    ]});
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "Find chair vendors", "purpose": "Chairs with a price", "direction": "Five office chair vendors, with prices."}),
                ),
            ),
            ("app", text("The goal is open; its session plans it.")),
            ("goal", Reply::GatedCalls(vec![calling("plan", plan)], held)),
            ("goal", text("Two tasks are planned.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let frames = talk(&core, "Find me five office chair vendors with prices.").await;

    let goals: Vec<(Uuid, Uuid, String)> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT g.goal_id, g.conversation_id, c.kind
                     FROM work.goals g JOIN memory.conversations c USING (conversation_id)
                     WHERE g.agent = 'alpha'",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    assert_eq!(goals.len(), 1);
    let (goal, conversation, kind) = goals.into_iter().next().unwrap();
    let goal = GoalId(goal);
    assert_eq!(kind, "goal");
    // The goal's one card is in the conversation it was asked in, and the turn that opened the goal streamed it whole.
    assert_eq!(cards(&core, goal.0).await, 1);
    let card = json!({"kind": "item", "id": goal.0.to_string()});
    let at = frames
        .iter()
        .position(|(event, data)| event == "message.started" && data["message"]["ref"] == card)
        .unwrap_or_else(|| panic!("the card was not streamed: {frames:?}"));
    let (event, data) = &frames[at + 1];
    assert_eq!(
        (event.as_str(), &data["message_id"], &data["content"]),
        (
            "assistant.completed",
            &frames[at].1["message"]["id"],
            &json!("")
        )
    );

    // The driver wakes the new goal's session to plan it, on a digest of the record.
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let woken = reads(&store, goal, Reading::Running, &["plan"]).await;
    let first = opening::digest(&messages(&asked(&magpie, "goal")[0])[0]);
    assert!(first.contains("Goal: Find chair vendors"), "{first}");
    assert!(first.contains("Why you are woken: plan"), "{first}");

    gate.send(()).unwrap();
    let planned = reads(
        &store,
        goal,
        Reading::Waiting,
        &["queued: Collect vendors", "queued: Collect prices"],
    )
    .await;
    assert!(planned.since > woken.since);
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    assert_eq!(asked(&magpie, "goal").len(), 2);

    let tasks: Vec<(Uuid, String)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT task_id, done_when FROM work.tasks WHERE goal_id = $1 ORDER BY n",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(
        tasks
            .iter()
            .map(|(_, done_when)| done_when.as_str())
            .collect::<Vec<_>>(),
        [
            "RESULT.md names vendors.md, which lists five vendors",
            "RESULT.md names prices.md, which gives each vendor's price"
        ]
    );
    // One event for each row a change made: the goal opened and woken, each task planned, each run queued.
    let runs = goal_runs(&store, goal).await;
    let mut expected = vec![("goal".to_owned(), goal.0, 2)];
    expected.extend(tasks.iter().map(|(task, _)| ("task".to_owned(), *task, 1)));
    expected.extend(runs.iter().map(|run| ("run".to_owned(), run.id.0, 1)));
    expected.sort();
    let mut events: Vec<(String, Uuid, i64)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT kind, id::uuid, count(*) FROM memory.events WHERE source = 'work' GROUP BY kind, id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap();
    events.sort();
    assert_eq!(events, expected);

    let items = get(&core, &format!("/work/items?conversation={conversation}")).await;
    let items = items["items"].as_array().unwrap();
    let kinds: Vec<&str> = items
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.iter().filter(|kind| **kind == "goal").count(), 1);
    let mut done_when: Vec<&str> = items
        .iter()
        .filter(|item| item["kind"] == "task")
        .map(|item| item["task"]["done_when"].as_str().unwrap())
        .collect();
    done_when.sort_unstable();
    assert_eq!(
        done_when,
        [
            "RESULT.md names prices.md, which gives each vendor's price",
            "RESULT.md names vendors.md, which lists five vendors"
        ]
    );

    // The plan is the items: the goal counts its tasks, and its card is still the one.
    let read = items.iter().find(|item| item["kind"] == "goal").unwrap();
    assert_eq!(read["goal"]["tasks_verified"], 0);
    assert_eq!(read["goal"]["tasks_planned"], 2);
    assert_eq!(cards(&core, goal.0).await, 1);

    // The goal's talk shows the session's own reply, and neither a report nor the digest.
    let talked = history(&core, &format!("/work/items/{}/talk", goal.0)).await;
    assert!(
        talked
            .iter()
            .any(|message| content(message) == "Two tasks are planned."),
        "{talked:?}"
    );
    assert!(
        talked
            .iter()
            .all(|message| message["ref"]["kind"] != "report"
                && !content(message).contains("[LINA goal]")),
        "{talked:?}"
    );
}

#[tokio::test]
async fn a_goal_finishes_through_a_failed_run_and_a_restart() {
    let (database, store) = store("goal_w2").await;
    let token = machine(&store).await;
    let (goal, _, task) = one_task(&store).await;
    let (gate, held) = mpsc::channel();
    // The finish report is the session's own, in its words; the goal's line is its own sentence too.
    let line = "Pick the vendor you want, and I will ask for a quote.";
    let stands = "Five chair vendors are listed in notes.md.";
    let report = json!({"title": "Five chair vendors", "summary": "Five vendors with their prices.",
                        "body": "## Vendors\n\nThe five vendors are in notes.md.", "line": line});
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                Reply::GatedCalls(vec![calling("report", report)], held),
            ),
            ("goal", call("goal_set", done(stands))),
            ("goal", text("The goal is done.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    let first = runner.take().await;
    let claimed = reads(
        &store,
        goal,
        Reading::Waiting,
        &["run on box: Collect vendors"],
    )
    .await;

    // The core dies before the run ends; its end is written while the core is down, and the next core verifies it.
    drop(core);
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(NOTES),
        head: None,
    };
    let ended = store
        .shared(async |transaction| {
            work::run_end(transaction, first.run, Claim(first.claim), end).await
        })
        .await
        .unwrap();
    assert!(ended);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the rejected run was not followed up", async || {
        runs(&store, task).await.len() == 2
    })
    .await;
    let both = runs(&store, task).await;
    assert_eq!(
        (both[0].state.as_str(), both[0].verified_by.as_deref()),
        ("rejected", Some("core"))
    );
    assert_eq!(both[0].cause, NOT_UPLOADED);
    assert_eq!(
        (both[1].state.as_str(), both[1].started_by.as_str()),
        ("queued", "rule")
    );
    assert_eq!(
        both[1].brief,
        format!(
            "{}\n\nThe last run was rejected: {NOT_UPLOADED}\n\nIts result:\n{NOTES}",
            both[0].brief
        ),
        "a task whose brief was never revised is followed up from that brief"
    );
    let followed = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert!(followed.since > claimed.since);
    assert!(magpie.requests().is_empty());

    // The follow-up uploads its file, so it is proven; with every task done the session is woken and ends the goal.
    let runner = Runner::new(&core, &token);
    let second = runner.take().await;
    assert_eq!(second.run, both[1].id);
    runner.upload(&second, "notes.md", b"five vendors").await;
    runner.exit(&second, NOTES).await;
    // The proven run moves the goal's item by itself, before the session's wake changes anything.
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let proven = get(&core, &format!("/work/items/{}", goal.0)).await;
    assert_eq!(proven["goal"]["tasks_verified"], 1);
    assert_eq!(proven["goal"]["tasks_planned"], 1);
    gate.send(()).unwrap();
    let ended = reads(&store, goal, Reading::Done, &[]).await;
    assert!(ended.since > followed.since);
    assert_eq!(goal_state(&store, goal).await, "done");
    let both = runs(&store, task).await;
    assert_eq!(both[1].state, "proven");
    let conversation = one(
        &store,
        "SELECT conversation_id FROM work.goals WHERE goal_id = $1",
        goal.0,
    )
    .await;
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    let woken = asked(&magpie, "goal");
    assert_eq!(woken.len(), 3);
    let digest = messages(&woken[0]);
    assert!(
        content(&digest[0]).contains("Why you are woken: decide what is next"),
        "{}",
        content(&digest[0])
    );

    // No message anywhere holds the core's own words.
    let worded: i64 = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.messages
                     WHERE content LIKE ANY (ARRAY['%Done:%', '%Goal done%', '%## Artifacts%'])",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(worded, 0);
    // The person's chat holds nothing for the goal's task; the goal's talk holds the session's report, pointed at by
    // its own line, and the report belongs to the goal.
    let app = history(&core, "/agents/alpha/talk").await;
    assert!(
        app.iter()
            .all(|message| message["ref"]["id"] != task.0.to_string()),
        "{app:?}"
    );
    let talked = history(&core, &format!("/work/items/{}/talk", goal.0)).await;
    let reports: Vec<String> = talked
        .iter()
        .filter(|message| message["ref"]["kind"] == "report")
        .map(content)
        .collect();
    assert_eq!(reports, [line]);
    let listed = get(&core, &format!("/reports?item={}", goal.0)).await;
    let listed = listed["reports"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["title"], "Five chair vendors");
    let read = get(&core, &format!("/work/items/{}", goal.0)).await;
    assert_eq!(
        (&read["state"], &read["line"]),
        (&json!("done"), &json!(stands))
    );
    // The goal's session was asked for the one scripted wake only; the end's turn of alpha's conversation may follow.
    assert_eq!(asked(&magpie, "goal").len(), 3);
}

#[tokio::test]
async fn a_follow_up_keeps_the_brief_the_session_revised() {
    let (database, store) = store("goal_follow_brief").await;
    let token = machine(&store).await;
    let (_, _, task) = one_task(&store).await;
    let revised = "Read shares/vendors-2024.csv and upload notes.md.";
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                call(
                    "verify",
                    json!({
                        "task": 1,
                        "verdict": "retry",
                        "note": "The first list was the wrong year.",
                        "brief": revised
                    }),
                ),
            ),
            ("goal", text("The task runs on the 2024 list.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);

    // The first run is blocked, so the core leaves it and the session sends it back with a new brief.
    let first = runner.take().await;
    runner.exit(&first, BLOCKED).await;
    until("the task was not retried", async || {
        runs(&store, task).await.len() == 2
    })
    .await;
    let retried = runs(&store, task).await;
    assert_eq!(retried[1].started_by, "agent");
    assert!(retried[1].brief.contains(revised), "{}", retried[1].brief);

    // The core rejects that run. The follow-up keeps the revised brief and this rejection, not the task's first brief.
    let second = runner.take().await;
    assert_eq!(second.run, retried[1].id);
    runner.exit(&second, NOTES).await;
    until("the rejected run was not followed up", async || {
        runs(&store, task).await.len() == 3
    })
    .await;
    let followed = runs(&store, task).await;
    assert_eq!(
        (followed[2].state.as_str(), followed[2].started_by.as_str()),
        ("queued", "rule")
    );
    assert_eq!(
        followed[2].brief,
        format!("{revised}\n\nThe last run was rejected: {NOT_UPLOADED}\n\nIts result:\n{NOTES}")
    );
    assert_eq!(asked(&magpie, "goal").len(), 2);
}

#[tokio::test]
async fn after_the_follow_up_limit_the_session_asks_and_the_answer_lets_it_go_on() {
    let (database, store) = store("goal_w4").await;
    let token = machine(&store).await;
    let (goal, conversation, task) = one_task(&store).await;
    let what = "Which vendor list should the run use?";
    let answer = "Use last year's list in the shared folder.";
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                call(
                    "todo_open",
                    json!({"what": what, "why": "Two runs named a file they never uploaded.",
                           "recommend": "Point it at last year's list", "task": 1}),
                ),
            ),
            ("goal", text("I asked the person.")),
            (
                "goal",
                call(
                    "verify",
                    json!({"task": 1, "verdict": "retry", "note": "The person named the list to use."}),
                ),
            ),
            ("goal", text("The task runs again.")),
            (
                "goal",
                call("goal_set", done("Five chair vendors are listed.")),
            ),
            ("goal", text("The goal is done.")),
            ("app", text("The chair vendors are listed.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    let queued = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;

    // Run 1 names a file it never uploaded: the core rejects it and follows it up by itself, asking no model.
    let first = runner.take().await;
    runner.exit(&first, NOTES).await;
    until("the rejected run was not followed up", async || {
        runs(&store, task).await.len() == 2
    })
    .await;
    let followed = runs(&store, task).await;
    assert_eq!(
        (followed[0].state.as_str(), followed[0].cause.as_str()),
        ("rejected", NOT_UPLOADED)
    );
    assert_eq!(followed[1].started_by, "rule");
    assert!(magpie.requests().is_empty());

    // Run 2 fails the same way. That is past the follow-up limit, so no rule queues a third run: the session is woken
    // and asks the person.
    let second = runner.take().await;
    assert_eq!(second.run, followed[1].id);
    runner.exit(&second, NOTES).await;
    let asking = reads(&store, goal, Reading::Waiting, &[what]).await;
    assert!(asking.since > queued.since);
    let both = runs(&store, task).await;
    assert_eq!(both.len(), 2);
    assert_eq!(
        (both[1].state.as_str(), both[1].cause.as_str()),
        ("rejected", NOT_UPLOADED)
    );
    let woken = asked(&magpie, "goal");
    assert!(
        content(&messages(&woken[0])[0]).contains("Why you are woken: decide what is next"),
        "{}",
        content(&messages(&woken[0])[0])
    );
    let todo: Uuid = one(
        &store,
        "SELECT todo_id FROM work.todos WHERE goal_id = $1 AND state = 'open'",
        goal.0,
    )
    .await;
    let app = history(&core, "/agents/alpha/talk").await;
    assert!(
        app.iter().any(
            |message| message["ref"] == json!({"kind": "item", "id": todo.to_string()})
                && message["role"] == "assistant"
        ),
        "{app:?}"
    );
    until("the asking turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;

    // The person answers; the session is woken again and retries the task with a brief that holds the answer.
    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{todo}/answer", api(&core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": answer}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    until("the task was not retried", async || {
        runs(&store, task).await.len() == 3
    })
    .await;
    let retried = runs(&store, task).await;
    assert_eq!(
        (retried[2].state.as_str(), retried[2].started_by.as_str()),
        ("queued", "agent")
    );
    assert!(retried[2].brief.contains(answer), "{}", retried[2].brief);
    let again = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert!(again.since > asking.since);

    let third = runner.take().await;
    assert_eq!(third.run, retried[2].id);
    assert!(third.brief.contains(answer));
    runner.upload(&third, "notes.md", b"five vendors").await;
    runner.exit(&third, NOTES).await;
    let ended = reads(&store, goal, Reading::Done, &[]).await;
    assert!(ended.since > again.since);
    assert_eq!(runs(&store, task).await[2].state, "proven");
    until("the last turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    assert_eq!(asked(&magpie, "goal").len(), 6);
    // The end is told in one turn of the keeper's own conversation, admitted once the goal's last turn has ended
    // (crate::goal_end), so it is waited for: the core writes no other request of its own.
    until("the goal's end was not told", async || {
        !asked(&magpie, "app").is_empty()
    })
    .await;
    let told = asked(&magpie, "app");
    assert_eq!(told.len(), 1);
    assert!(
        told[0]
            .body
            .to_string()
            .contains("Why you are woken: this goal ended."),
        "{}",
        told[0].body
    );
}

#[tokio::test]
async fn a_red_required_check_is_followed_up_once_as_any_rejection_of_the_core() {
    let (database, store) = store("goal_w4_check").await;
    let token = machine(&store).await;
    let code = TaskKind::Code {
        repo: "example/chairs".to_owned(),
        base: None,
    };
    let (goal, _, tasks) = goal(&store, "Ship the chair list", vec![task("Ship it", code)]).await;
    let magpie = Magpie::keyed(session, Vec::new());
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    let first = runner.take().await;
    let report = json!({"cause": "exit", "exit_code": 0, "result": null, "head": "0123abcd"});
    assert_eq!(runner.end(&first, report).await, StatusCode::NO_CONTENT);
    let checking = reads(&store, goal, Reading::Waiting, &["checks: Ship it"]).await;

    // The forge's red check is written straight to the store, so the core sees it at its next tick.
    let rejected = store
        .shared(async |transaction| {
            work::run_check(
                transaction,
                first.run,
                Check::Rejected("required check red: ci"),
            )
            .await
        })
        .await
        .unwrap();
    assert!(rejected);
    until("the red check was not followed up", async || {
        runs(&store, tasks[0]).await.len() == 2
    })
    .await;
    let both = runs(&store, tasks[0]).await;
    assert_eq!(both[0].verified_by.as_deref(), Some("core"));
    assert_eq!(
        (both[1].state.as_str(), both[1].started_by.as_str()),
        ("queued", "rule")
    );
    assert!(
        both[1]
            .brief
            .contains("The last run was rejected: required check red: ci"),
        "{}",
        both[1].brief
    );
    let followed = reads(&store, goal, Reading::Waiting, &["queued: Ship it"]).await;
    assert!(followed.since > checking.since);
    assert!(magpie.requests().is_empty());
}

#[tokio::test]
async fn a_follow_up_waits_for_the_answer_to_its_tasks_to_do() {
    let (database, store) = store("goal_follow_up_todo").await;
    let token = machine(&store).await;
    let (goal, _, task) = one_task(&store).await;
    let what = "Which vendor list should the run use?";
    let answer = "Use last year's list in the shared folder.";
    let magpie = Magpie::keyed(session, vec![("goal", text("The list is last year's."))]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    let first = runner.take().await;
    let todo = store
        .shared(async |transaction| {
            let new = NewTodo {
                goal: Some(goal),
                task: Some(task),
                what,
                why: "The run needs a list to read.",
                recommend: "Point it at last year's list",
                material: "",
                once_key: None,
                options: &[],
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &AgentId::new("alpha"), new).await
        })
        .await
        .unwrap()
        .unwrap();

    runner.exit(&first, NOTES).await;
    until("the run was not rejected", async || {
        runs(&store, task).await[0].state == "rejected"
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let rejected = runs(&store, task).await;
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].cause, NOT_UPLOADED);
    let waiting = stand(&store, goal).await;
    assert_eq!(
        (waiting.reading, waiting.detail),
        (Reading::Waiting, vec![what.to_owned()])
    );

    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{}/answer", api(&core), todo.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": answer}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    until("the rejected run was not followed up", async || {
        runs(&store, task).await.len() == 2
    })
    .await;
    let both = runs(&store, task).await;
    assert_eq!(
        (both[1].state.as_str(), both[1].started_by.as_str()),
        ("queued", "rule")
    );
    assert!(both[1].brief.contains(answer), "{}", both[1].brief);
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    let digest = messages(&asked(&magpie, "goal")[0]);
    let first = content(&digest[0]);
    assert!(first.contains(&format!("-> {answer} (person)")), "{first}");
    assert!(first.contains("this goal was answered"), "{first}");
}

#[tokio::test]
async fn a_usage_limit_leaves_the_goal_waiting_until_the_reset() {
    let (database, store) = store("goal_limit").await;
    let token = machine(&store).await;
    let titles = ["Chairs", "Desks", "Lamps", "Shelves"];
    let tasks = titles
        .iter()
        .map(|title| task(title, TaskKind::Other { doer: None }))
        .collect();
    let (goal, _, _) = goal(&store, "Equip the office", tasks).await;
    let magpie = Magpie::keyed(session, Vec::new());
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    // Three runs live at once in one goal, so the fourth task waits.
    let started = reads(
        &store,
        goal,
        Reading::Waiting,
        &[
            "queued: Chairs",
            "queued: Desks",
            "queued: Lamps",
            "to start: Shelves",
        ],
    )
    .await;
    assert_eq!(goal_runs(&store, goal).await.len(), 3);

    let limited = runner.take().await;
    let reset = SystemTime::now() + Duration::from_secs(3600);
    let until_epoch = reset.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let report = json!({"cause": "exit", "exit_code": 1, "result": null, "head": null, "limit_until": until_epoch});
    assert_eq!(runner.end(&limited, report).await, StatusCode::NO_CONTENT);
    // The driver looks at the store within its gap after the commit; give it a pass.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let runs = goal_runs(&store, goal).await;
    assert_eq!(runs.len(), 3, "{runs:?}");
    let run = runs.iter().find(|run| run.id == limited.run).unwrap();
    assert_eq!(
        (
            run.state.as_str(),
            run.attempt,
            run.cause.as_str(),
            run.claim
        ),
        ("queued", 1, "usage limit", None)
    );
    let off = run
        .not_before
        .duration_since(reset)
        .unwrap_or_else(|early| early.duration());
    assert!(off < Duration::from_secs(5), "{:?}", run.not_before);
    assert!(runs.iter().all(|run| run.started_by == "plan"));
    let next = runner.poll().await;
    assert!(next.is_none_or(|next| next.run != limited.run));
    let waiting = stand(&store, goal).await;
    assert_eq!(waiting.reading, Reading::Waiting);
    assert!(waiting.since > started.since);
    assert!(magpie.requests().is_empty());
}

#[tokio::test]
async fn a_retry_waits_for_room_under_the_live_limit() {
    let (database, store) = store("goal_retry_live").await;
    let token = machine(&store).await;
    // Only the first task runs on the runner's tool, so the runner takes run 1 of task 1.
    let tasks = ["Chairs", "Desks", "Lamps", "Shelves"]
        .iter()
        .enumerate()
        .map(|(at, title)| NewTask {
            tool: Some(if at == 0 { "claude" } else { "codex" }.to_owned()),
            ..task(title, TaskKind::Other { doer: None })
        })
        .collect();
    let (goal, conversation, tasks) = goal(&store, "Equip the office", tasks).await;
    let retry = json!({"task": 1, "verdict": "retry", "note": "The vendors' site is up again."});
    let reject =
        json!({"task": 1, "verdict": "reject", "note": "The site was down; I plan it anew."});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", call("verify", retry)),
            ("goal", text("Task 1 waits for room.")),
            ("goal", call("verify", reject)),
            ("goal", text("Task 1 is rejected.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    reads(
        &store,
        goal,
        Reading::Waiting,
        &[
            "queued: Chairs",
            "queued: Desks",
            "queued: Lamps",
            "to start: Shelves",
        ],
    )
    .await;

    // Run 1 says it is blocked, so it waits for a verdict; the driver fills its slot with the fourth task and wakes the
    // session in one commit.
    let first = runner.take().await;
    assert_eq!(first.run, runs(&store, tasks[0]).await[0].id);
    runner.exit(&first, BLOCKED).await;
    until("the goal session was not woken", async || {
        !asked(&magpie, "goal").is_empty()
    })
    .await;
    let digest = content(&messages(&asked(&magpie, "goal")[0])[0]).to_owned();
    assert!(
        digest.contains("Why you are woken: verify: Chairs"),
        "{digest}"
    );
    assert_eq!(live(&store, goal).await, 3);

    // The session retries task 1 while three runs are on their way: the retry is refused and queues nothing.
    until("the refusal was not read", async || {
        asked(&magpie, "goal").len() >= 2
    })
    .await;
    let refusal = messages(&asked(&magpie, "goal")[1])
        .into_iter()
        .find(|message| message["role"] == "tool")
        .unwrap();
    assert!(
        content(&refusal).contains(
            "the goal has 3 runs on their way, the most at once: retry task 1 when one of them has ended; if its run \
             waits for your verdict, reject it now"
        ),
        "{refusal}"
    );
    assert_eq!(live(&store, goal).await, 3);

    // Its next wake rejects the run: the goal waits on its three runs, and no fourth is queued.
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() == 4
    })
    .await;
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    reads(
        &store,
        goal,
        Reading::Waiting,
        &["queued: Desks", "queued: Lamps", "queued: Shelves"],
    )
    .await;
    let first_runs = runs(&store, tasks[0]).await;
    assert_eq!(first_runs.len(), 1);
    assert_eq!(
        (
            first_runs[0].state.as_str(),
            first_runs[0].verified_by.as_deref()
        ),
        ("rejected", Some("alpha"))
    );
    assert_eq!(live(&store, goal).await, 3);
}

#[tokio::test]
async fn a_goal_is_done_only_when_every_run_has_a_verdict() {
    let (database, store) = store("goal_verdicts").await;
    let token = machine(&store).await;
    let (goal, conversation, task) = one_task(&store).await;
    let (gate, held) = mpsc::channel();
    let accept =
        json!({"task": 1, "verdict": "accept", "note": "notes.md lists five vendors after all."});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", call("goal_set", done("Five vendors are listed."))),
            ("goal", text("The run still waits for my verdict.")),
            // Each attempt of the core's call fails: the turn fails.
            ("goal", failed()),
            ("goal", failed()),
            ("goal", failed()),
            (
                "goal",
                Reply::GatedCalls(vec![calling("verify", accept)], held),
            ),
            ("goal", call("goal_set", done("Five vendors are listed."))),
            ("goal", text("The goal is done.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let runner = Runner::new(&core, &token);
    let queued = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    let run = runner.take().await;
    runner.exit(&run, BLOCKED).await;
    let verifying = reads(&store, goal, Reading::Running, &["verify: Collect vendors"]).await;
    assert!(verifying.since > queued.since);

    // Wake 1: done is refused while the run has no verdict, and the refusal names it.
    until("the refusal was not read", async || {
        asked(&magpie, "goal").len() >= 2
    })
    .await;
    let refusal = messages(&asked(&magpie, "goal")[1])
        .into_iter()
        .find(|message| message["role"] == "tool")
        .unwrap();
    assert!(
        content(&refusal)
            .contains("run 1 of task 1 (Collect vendors) is unverified and has no verdict"),
        "{refusal}"
    );
    assert_eq!(goal_state(&store, goal).await, "open");

    // Wake 2: the model fails, so the turn fails, and a failed turn checked nothing.
    let failures = async || {
        one::<i64>(
            &store,
            "SELECT count(*) FROM memory.turns WHERE conversation_id = $1 AND state = 'failed'",
            conversation,
        )
        .await
    };
    until("the second wake did not fail", async || {
        failures().await == 1
    })
    .await;
    assert_eq!(runs(&store, task).await[0].state, "unverified");
    assert_eq!(goal_state(&store, goal).await, "open");

    // Wake 3 is the third in a row, so the goal reads stuck while it runs; its session is not reported stuck before its
    // turn has ended.
    until("the third wake did not ask", async || {
        asked(&magpie, "goal").len() == 6
    })
    .await;
    assert_eq!(stand(&store, goal).await.reading, Reading::Stuck);
    // Its own wake is a commit the driver passes on within its gap.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let asked_person: String = one(
        &store,
        "SELECT coalesce(string_agg(what, '; '), '') FROM work.todos WHERE goal_id = $1",
        goal.0,
    )
    .await;
    assert_eq!(asked_person, "");
    gate.send(()).unwrap();
    let ended = reads(&store, goal, Reading::Done, &[]).await;
    assert!(ended.since > verifying.since);
    let verified = runs(&store, task).await;
    assert_eq!(
        (
            verified[0].state.as_str(),
            verified[0].verified_by.as_deref()
        ),
        ("accepted", Some("alpha"))
    );
    until("the last turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    assert_eq!(asked(&magpie, "goal").len(), 8);
    // Neither the accept nor done wrote a card: the goal's item shows both.
    assert_eq!(
        (
            pointing(&store, task.0).await,
            pointing(&store, goal.0).await
        ),
        (0, 0)
    );
}

#[tokio::test]
async fn the_persons_answer_wakes_a_goal_stopped_at_a_limit() {
    let (database, store) = store("goal_limit_answer").await;
    let (goal, _, _) = one_task(&store).await;
    let why = "it used its 40 runs";
    let todo = store
        .shared(async |transaction| {
            work::goal_stop(transaction, goal, why).await?;
            let new = NewTodo {
                goal: Some(goal),
                task: None,
                what: "Find chair vendors stopped",
                why,
                recommend: "Say whether it should go on",
                material: "",
                once_key: Some("limit"),
                options: &[],
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &AgentId::new("alpha"), new).await
        })
        .await
        .unwrap()
        .unwrap();
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", call("goal_set", json!({"state": "open"}))),
            ("goal", text("It goes on.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Stopped, &[why]).await;

    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{}/answer", api(&core), todo.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "Go on."}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);

    // The session reads the answer in its digest, opens the goal again, and the core starts its task.
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    let digest = messages(&asked(&magpie, "goal")[0]);
    let first = content(&digest[0]);
    assert!(first.contains("-> Go on. (person)"), "{first}");
    assert!(
        first.contains("Why you are woken: a to-do of this goal, which is stopped, was answered"),
        "{first}"
    );
}

#[tokio::test]
async fn an_answer_recorded_in_the_chat_wakes_a_stopped_goal_once() {
    let (database, store) = store("goal_chat_answer").await;
    let (goal, conversation, _) = one_task(&store).await;
    let why = "it used its 40 runs";
    let (a, b) = store
        .shared(async |transaction| {
            work::goal_stop(transaction, goal, why).await?;
            let mut opened = Vec::new();
            for (what, key) in [("Pick a budget", "budget"), ("Pick a city", "city")] {
                let new = NewTodo {
                    goal: Some(goal),
                    task: None,
                    what,
                    why,
                    recommend: "Say which",
                    material: "",
                    once_key: Some(key),
                    options: &[],
                    due: None,
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Agent,
                };
                opened.push(work::todo_open(transaction, &AgentId::new("alpha"), new).await?);
            }
            Ok((opened[0].unwrap(), opened[1].unwrap()))
        })
        .await
        .unwrap();
    let close = |todo: Uuid, answer: &str, source: &str| {
        call(
            "todo_close",
            json!({"todo": todo.to_string(), "answer": answer, "source": source}),
        )
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", text("The goal is stopped.")),
            ("app", close(a.0, "500 euros", "this_turn")),
            ("app", text("I noted the budget.")),
            ("goal", close(b.0, "Berlin", "evidence")),
            ("goal", text("The city is set; the goal stays stopped.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Stopped, &[why]).await;
    // A stopped goal is told in the keeper's chat (lina#1758). The message waits until that turn has ended.
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;
    talk(&core, "The budget is 500 euros.").await;

    // The conversation session ended A as the agent's, and that answer wakes the stopped goal's session.
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[0]);
    let first = content(&digest[0]);
    assert!(
        first.contains(
            "- Pick a budget -> 500 euros (the person: The budget is 500 euros.) (person)"
        ),
        "{first}"
    );
    assert!(
        first.contains("Why you are woken: a to-do of this goal, which is stopped, was answered"),
        "{first}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    // The session closed B inside its own turn, which wakes nothing more.
    let ended_by: String = one(
        &store,
        "SELECT ended_by FROM work.todos WHERE todo_id = $1",
        b.0,
    )
    .await;
    assert_eq!(ended_by, "agent");
    // A's decision is the person's and cites their words, which its turn held; B's turn held none.
    let cited: String = one(
        &store,
        "SELECT d.origin || ': ' || m.content FROM work.decisions d JOIN memory.messages m USING (message_id)
         WHERE d.todo_id = $1 AND m.speaker = 'owner'",
        a.0,
    )
    .await;
    assert!(
        cited.starts_with("person: ") && cited.ends_with("The budget is 500 euros."),
        "{cited}"
    );
    let own: String = one(
        &store,
        "SELECT concat_ws(' ', origin, message_id) FROM work.decisions WHERE todo_id = $1",
        b.0,
    )
    .await;
    assert_eq!(own, "agent");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 2);
    assert_eq!(goal_state(&store, goal).await, "stopped");
}

#[tokio::test]
async fn a_choice_the_session_records_through_plan_is_the_agents_and_needs_a_tier() {
    let (database, store) = store("goal_decided").await;
    let (goal, _, _) = goal(&store, "Find chair vendors", Vec::new()).await;
    let decide = |entry: Value| call("plan", json!({"decided": [entry]}));
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", decide(json!({"said": "Prices are in dollars"}))),
            (
                "goal",
                decide(json!({"said": "Prices are in euros", "tier": 2})),
            ),
            ("goal", text("Noted.")),
            (
                "goal",
                call("goal_set", json!({"state": "stopped", "why": "enough"})),
            ),
            ("goal", text("Stopped.")),
        ],
    );
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Stopped, &["enough"]).await;

    let requests = asked(&magpie, "goal");
    let refused = messages(&requests[1]);
    let refusal = content(refused.last().unwrap());
    assert!(refusal.contains("decided/0/tier: is required"), "{refusal}");
    let rows: String = one(
        &store,
        "SELECT string_agg(concat_ws(' ', origin, tier, sentence), '; ' ORDER BY decision_id)
         FROM work.decisions WHERE goal_id = $1",
        goal.0,
    )
    .await;
    assert_eq!(rows, "agent 2 Prices are in euros");
    // The next wake's digest holds the choice once, as the agent's own.
    let digest = messages(&requests[3]);
    let first = content(&digest[0]);
    assert!(
        first.contains("Decided:\n- Prices are in euros (agent, tier 2)\n"),
        "{first}"
    );
    assert_eq!(first.matches("Prices are in euros").count(), 1, "{first}");
}

#[tokio::test]
async fn the_persons_words_reach_an_existing_goal() {
    let (database, store) = store("goal_tell").await;
    let (goal, conversation, _) = one_task(&store).await;
    let words = "Also give me each vendor's delivery time.";
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I passed that on to the goal.")),
            ("goal", text("Delivery times go into the next brief.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let queued = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, words).await;

    // The person's own message points at the goal; nothing else was written for it.
    let said = persons(&store).await;
    assert_eq!(said.len(), 1);
    assert_eq!(
        said[0].1["ref"],
        json!({"kind": "item", "id": goal.0.to_string()})
    );
    assert_eq!(pointing(&store, goal.0).await, 1);

    // The goal's session gets one turn whose digest carries the words, which are then told.
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[0]);
    let first = content(&digest[0]);
    assert!(
        first.contains(&format!(
            "The person said about this goal:\n- message {}: {words}",
            said_id(&store, words).await
        )),
        "{first}"
    );
    assert!(
        first.contains("Why you are woken: the person said something about this goal"),
        "{first}"
    );
    let [(carried, _)] = <[_; 1]>::try_from(turns(&store, conversation).await).unwrap();
    assert_eq!(persons(&store).await[0].1["told"], carried);
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    // Its end is a commit the driver passes on; told words admit nothing more.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 1);
    assert_eq!(magpie.requests().len(), 3);
    let still = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert_eq!(still.since, queued.since);
}

#[tokio::test]
async fn a_failed_wake_keeps_the_persons_words_for_the_next() {
    let (database, store) = store("goal_tell_failed").await;
    let (goal, conversation, _) = one_task(&store).await;
    let words = "Also give me each vendor's delivery time.";
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I passed that on to the goal.")),
            ("goal", failed()),
            ("goal", failed()),
            ("goal", failed()),
            ("goal", text("Delivery times go into the next brief.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, words).await;

    // The first wake's three attempts fail, so its turn fails, and the next wake carries the words again.
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() == 4
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[3]);
    let first = content(&digest[0]);
    assert!(
        first.contains(&format!(
            "The person said about this goal:\n- message {}: {words}",
            said_id(&store, words).await
        )),
        "{first}"
    );
    assert!(
        first.contains("Why you are woken: the person said something about this goal"),
        "{first}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 4);
    let turns = turns(&store, conversation).await;
    let states: Vec<&str> = turns.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states, ["failed", "complete"]);
    assert_eq!(persons(&store).await[0].1["told"], turns[1].0);
}

#[tokio::test]
async fn words_wake_a_failing_goal_three_times_then_wait_for_the_next() {
    let (database, store) = store("goal_tell_tries").await;
    let (goal, conversation, _) = one_task(&store).await;
    let (delivery, berlin) = (
        "Also give me each vendor's delivery time.",
        "Only vendors that deliver to Berlin.",
    );
    let tell = || call("goal_tell", json!({"goal": goal.0.to_string()}));
    let mut replies = vec![("app", tell()), ("app", text("I passed that on."))];
    replies.extend((0..9).map(|_| ("goal", failed())));
    replies.extend([
        ("app", tell()),
        ("app", text("I passed that on too.")),
        ("goal", text("Both go into the next brief.")),
    ]);
    let magpie = Magpie::keyed(session, replies);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, delivery).await;

    // Three wakes in a row fail, three attempts each, six seconds of waits apart.
    for requests in [3, 6, 9] {
        until("the goal session was not woken", async || {
            asked(&magpie, "goal").len() >= requests
        })
        .await;
    }
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    // Past the driver's gap and one more failed turn, the driver woke the session no more for those words.
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(asked(&magpie, "goal").len(), 9);
    let states: Vec<String> = turns(&store, conversation)
        .await
        .into_iter()
        .map(|(_, state)| state)
        .collect();
    assert_eq!(states, ["failed", "failed", "failed"]);

    // The person's next word wakes the session, and its digest carries both.
    talk(&core, berlin).await;
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() == 10
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[9]);
    let first = content(&digest[0]);
    assert!(
        first.contains(&format!(
            "The person said about this goal:\n- message {}: {delivery}\n- message {}: {berlin}",
            said_id(&store, delivery).await,
            said_id(&store, berlin).await
        )),
        "{first}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    let turns = turns(&store, conversation).await;
    let states: Vec<&str> = turns.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states, ["failed", "failed", "failed", "complete"]);
    let told: Vec<Value> = persons(&store)
        .await
        .into_iter()
        .map(|(_, native)| native["told"].clone())
        .collect();
    assert_eq!(told, [json!(turns[3].0), json!(turns[3].0)]);
}

#[tokio::test]
async fn a_stopped_goal_turn_leaves_the_persons_words_to_the_next() {
    let (database, store) = store("goal_tell_stop").await;
    let (goal, conversation, _) = one_task(&store).await;
    let (delivery, berlin) = (
        "Also give me each vendor's delivery time.",
        "Only vendors that deliver to Berlin.",
    );
    let tell = || call("goal_tell", json!({"goal": goal.0.to_string()}));
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", tell()),
            ("app", text("I passed that on.")),
            ("goal", Reply::Hold(vec!["Reading the ".to_owned()])),
            ("app", tell()),
            ("app", text("I passed that on too.")),
            ("goal", text("Both go into the next brief.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, delivery).await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    stop(&core).await;
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;

    // The person stopped the turn that carried the words, so the driver does not wake the session again for them.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 1);
    let [(stopped, state)] = <[_; 1]>::try_from(turns(&store, conversation).await).unwrap();
    assert_eq!(state, "interrupted");
    assert_eq!(persons(&store).await[0].1["told"], stopped);

    // The next wake, for the person's next word, carries both.
    talk(&core, berlin).await;
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[1]);
    let first = content(&digest[0]);
    assert!(
        first.contains(&format!(
            "The person said about this goal:\n- message {}: {delivery}\n- message {}: {berlin}",
            said_id(&store, delivery).await,
            said_id(&store, berlin).await
        )),
        "{first}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    let turns = turns(&store, conversation).await;
    let states: Vec<&str> = turns.iter().map(|(_, state)| state.as_str()).collect();
    assert_eq!(states, ["interrupted", "complete"]);
    let told: Vec<Value> = persons(&store)
        .await
        .into_iter()
        .map(|(_, native)| native["told"].clone())
        .collect();
    assert_eq!(told, [json!(turns[1].0), json!(turns[1].0)]);
}

#[tokio::test]
async fn a_conversation_step_carries_one_note_on_its_goals() {
    let (database, store) = store("goal_note_app").await;
    let (goal, _, _) = one_task(&store).await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", text("It waits for a machine to take its first run.")),
            ("app", text("You are welcome.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let queued = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    talk(&core, "How is the chair goal going?").await;
    talk(&core, "Thanks.").await;

    let [first, second] = <[Request; 2]>::try_from(asked(&magpie, "app")).unwrap();
    let first = messages(&first);
    let second = messages(&second);
    // In the message that opens the turn, before the person's, one note with the goal's live line.
    assert_eq!(first.len(), 1, "{first:?}");
    let (note, said) = opening::noted(&first[0]);
    assert!(said.starts_with("[LINA app]"), "{said}");
    assert!(
        note.ends_with(&format!(
            "Your goals changed since your last step:\n- Find chair vendors (goal {}): waiting - queued: Collect vendors",
            goal.0
        )),
        "{note}"
    );
    // Nothing changed since, so the second step has no note, and its request holds every earlier message unchanged in
    // place.
    assert_eq!(second.len(), 3, "{second:?}");
    assert_eq!(second[..1], first[..]);
    // On the engine each message the person sends opens with the calendar lines, then a blank line, then the app line.
    let next = content(&second[2]);
    assert!(next.starts_with("Today is "), "{next}");
    let (_, said) = next.split_once("\n\n").unwrap();
    assert!(said.starts_with("[LINA app] "), "{next}");
    let notes: usize = second
        .iter()
        .map(|message| content(message).matches("[LINA note]").count())
        .sum();
    assert_eq!(notes, 1);
    // The talk shows the person and the agent, never the note.
    let talked = history(&core, "/agents/alpha/talk").await;
    assert_eq!(talked.len(), 4, "{talked:?}");
    assert!(
        talked
            .iter()
            .all(|message| !content(message).contains("[LINA note]"))
    );
    let still = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert_eq!(still.since, queued.since);
}

#[tokio::test]
async fn a_running_goal_turn_reads_the_persons_words_at_its_next_step() {
    let (database, store) = store("goal_note_goal").await;
    let (goal, conversation, _) = goal(&store, "Find chair vendors", Vec::new()).await;
    let words = "Only vendors that deliver to Berlin.";
    let (gate, held) = mpsc::channel();
    let plan = json!({"add": [{"title": "Collect vendors", "purpose": "Collect the vendors the person asked for", "done_when": "RESULT.md names notes.md",
                               "kind": "other", "brief": "Collect vendors."}]});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", Reply::GatedCalls(vec![calling("plan", plan)], held)),
            ("goal", text("The plan is set.")),
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I told the goal.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let woken = reads(&store, goal, Reading::Running, &["plan"]).await;

    // While the session's step runs, the person's words are pointed at the goal from the conversation.
    talk(&core, words).await;
    let said = persons(&store).await;
    assert_eq!(
        said[0].1["ref"],
        json!({"kind": "item", "id": goal.0.to_string()})
    );
    assert!(said[0].1.get("told").is_none());
    gate.send(()).unwrap();

    // The step after the plan carries them as one note, after the tool's result.
    until("the goal session did not take its next step", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let step = messages(&asked(&magpie, "goal")[1]);
    let result = step
        .iter()
        .position(|message| message["role"] == "tool")
        .unwrap();
    assert_eq!(step.len(), result + 2, "{step:?}");
    let note = content(&step[result + 1]);
    assert!(note.starts_with("[LINA note]"), "{note}");
    assert!(
        note.ends_with(&format!(
            "The person said about this goal:\n- message {}: {words}",
            said_id(&store, words).await
        )),
        "{note}"
    );
    let [(carried, _)] = <[_; 1]>::try_from(turns(&store, conversation).await).unwrap();
    assert_eq!(persons(&store).await[0].1["told"], carried);
    let planned = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert!(planned.since > woken.since);
    // The words were told within the turn, so no wake follows for them.
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 2);
}

#[tokio::test]
async fn a_goal_opened_at_the_ceiling_is_not_woken_until_a_judgement_is_answered() {
    let (database, store) = store("goal_ceiling").await;
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let patch = json!({"todos": {"ceiling": 1}});
    let written = store
        .shared(async |transaction| {
            let newest = work::settings_revision(transaction, None).await?.unwrap();
            work::settings_write(
                transaction,
                &newest.etag(),
                SettingsEdit::Patch(&patch),
                &by,
                false,
            )
            .await
        })
        .await
        .unwrap();
    assert!(matches!(written, SettingsWrite::Written { .. }));
    let judgement = store
        .shared(async |transaction| {
            let new = NewTodo {
                goal: None,
                task: None,
                what: "Which wood?",
                why: "The finish waits on it.",
                recommend: "",
                material: "",
                once_key: None,
                options: &[],
                due: None,
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &AgentId::new("alpha"), new).await
        })
        .await
        .unwrap()
        .unwrap();
    let (carrier, _, _) = one_task(&store).await;
    let (gate, held) = mpsc::channel();
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "Paint the door", "purpose": "A painted door", "direction": "Paint the hall door."}),
                ),
            ),
            ("app", text("The goal is open.")),
            (
                "goal",
                Reply::Gated(vec!["The plan can wait.".to_owned()], held),
            ),
        ],
    );
    // The sender stays. Dropping it ends the reply, and the driver would wake the session again.
    let _gate = gate;
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the carrier goal was not driven", async || {
        live(&store, carrier).await >= 1
    })
    .await;

    talk(&core, "Paint the hall door.").await;
    let paint: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT goal_id FROM work.goals WHERE title = 'Paint the door'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let paint = GoalId(paint);
    let item = get(&core, &format!("/work/items/{}", paint.0)).await;
    assert_eq!(item["state"], "not_started");
    assert_eq!(
        item["detail"],
        json!(["judgement to-dos are at the ceiling"])
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(asked(&magpie, "goal").is_empty());
    let conversation: Uuid = one(
        &store,
        "SELECT conversation_id FROM work.goals WHERE goal_id = $1",
        paint.0,
    )
    .await;
    let turns: i64 = one(
        &store,
        "SELECT count(*) FROM memory.turns WHERE conversation_id = $1",
        conversation,
    )
    .await;
    assert_eq!(turns, 0);

    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{}/answer", api(&core), judgement.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "Oak."}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    until("the held goal was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    reads(&store, paint, Reading::Running, &["plan"]).await;
    let woken = asked(&magpie, "goal");
    let messages = messages(&woken[0]);
    let digest = content(&messages[0]);
    assert!(digest.contains("Paint the door"), "{digest}");
    assert!(digest.contains("Why you are woken: plan"), "{digest}");
}

async fn owner_client(database: &Database) -> Client {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // Keep startup routine ticks from racing the goal driver for events::LOCK.
    owner
        .execute(
            "UPDATE work.routines SET next_due = now() + interval '1 hour' WHERE state = 'on'",
            &[],
        )
        .await
        .unwrap();
    owner
}

fn stand_in_engine(home: &Path) -> PathBuf {
    let script = home.join("stand-in-engine");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{d}/env' '{d}/pids' hello '{d}/record'\n",
            env!("CARGO_BIN_EXE_engine-stand-in"),
            d = home.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

async fn start_driver_core(
    name: &str,
    database: &Database,
    magpie: &Magpie,
) -> (tokio::task::JoinHandle<()>, Store) {
    let store = Store::connect(&database.app_dsn(), 8).await.unwrap();
    let notify_store = store.clone();
    let model = lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key").unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let engine = std::env::var_os("LINA_ENGINE")
        .map(PathBuf::from)
        .unwrap_or_else(|| stand_in_engine(&home));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core = lina_core::serve::Core {
        cors: None,
        engine,
        forge: None,
        goal_driver: true,
        hold: Duration::from_secs(1800),
        home,
        large_files: None,
        lease: Duration::from_secs(90),
        model,
        owner: lina_core::serve::Owner {
            agents: Vec::new(),
            devices: Vec::new(),
            login: String::new(),
            tailscale: "tailscale".into(),
        },
        owner_store: lina_core::store::OwnerStore::connect(
            database.owner_dsn().parse().unwrap(),
            2,
        )
        .await
        .unwrap(),
        secrets: None,
        spool: None,
        store,
        ticket_life: Duration::from_secs(30),
        tool_limit: Duration::from_secs(60),
        token: TOKEN.into(),
    };
    let handle = tokio::spawn(async move {
        lina_core::serve::serve(listener, core).await.unwrap();
    });
    // Let startup passes (tick 0 of routines, refine, and empty goals) settle before locking.
    tokio::time::sleep(Duration::from_millis(500)).await;
    (handle, notify_store)
}

async fn wait_for_events_lock_contention(owner: &Client) {
    until("driver did not block on events::LOCK", async || {
        owner
            .query_one(
                "SELECT EXISTS (
                    SELECT FROM pg_locks l
                    JOIN pg_database d ON d.oid = l.database
                    WHERE d.datname = current_database()
                      AND l.locktype = 'advisory'
                      AND NOT l.granted
                )",
                &[],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
    })
    .await;
}

#[tokio::test]
async fn a_goal_that_becomes_done_before_drive_locks_it_is_not_woken() {
    let (database, store) = store("goal_stale_done").await;
    let owner = owner_client(&database).await;
    let magpie = Magpie::keyed(session, Vec::new());
    let (server, core_store) = start_driver_core("goal_stale_done", &database, &magpie).await;

    let (goal_a, conversation_a, _) = goal(&store, "Target goal", Vec::new()).await;
    // An answered to-do would wake an open goal on the next pass.
    store
        .shared(async |transaction| {
            let new = NewTodo {
                goal: Some(goal_a),
                task: None,
                what: "Confirm finish",
                why: "need owner ok",
                recommend: "",
                material: "",
                once_key: None,
                options: &[],
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            let todo = work::todo_open(transaction, &AgentId::new("alpha"), new)
                .await?
                .unwrap();
            work::todo_answer(transaction, todo, Answer::Text("Yes.")).await?;
            Ok(())
        })
        .await
        .unwrap();
    // Sentinel goal ordered after goal_a; its ready task proves the pass drove past goal_a.
    let (sentinel, _, _) = goal(
        &store,
        "Sentinel goal",
        vec![task("Collect vendors", TaskKind::Other { doer: None })],
    )
    .await;

    owner
        .execute(
            "SELECT pg_advisory_lock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();
    core_store.notify();
    wait_for_events_lock_contention(&owner).await;

    // Transition goal_a to done while drive::drive is waiting on events::LOCK with stale state.
    owner
        .execute(
            "UPDATE work.goals
             SET state = 'done', state_why = 'person', state_at = now(), changed_at = now()
             WHERE goal_id = $1",
            &[&goal_a.0],
        )
        .await
        .unwrap();
    owner
        .execute(
            "SELECT pg_advisory_unlock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();

    until("sentinel goal did not queue its run", async || {
        !goal_runs(&store, sentinel).await.is_empty()
    })
    .await;

    assert!(turns(&store, conversation_a).await.is_empty());
    assert_eq!(goal_state(&store, goal_a).await, "done");
    server.abort();
}

#[tokio::test]
async fn a_resumed_goal_uses_fresh_wakes_inside_drive_lock() {
    let (database, store) = store("goal_stale_wakes").await;
    let owner = owner_client(&database).await;
    let magpie = Magpie::keyed(session, Vec::new());
    let (server, core_store) = start_driver_core("goal_stale_wakes", &database, &magpie).await;

    let (goal_a, _, task_a) = one_task(&store).await;
    // A queued run keeps Reading::Waiting so the driver neither wakes nor queues a run when wakes = 0.
    store
        .shared(async |transaction| {
            work::run_queue(
                transaction,
                task_a,
                NewRun {
                    brief: "waiting",
                    started_by: StartedBy::Plan,
                    tool: None,
                },
            )
            .await
        })
        .await
        .unwrap();

    owner
        .execute(
            "UPDATE work.goals SET wakes = 60 WHERE goal_id = $1",
            &[&goal_a.0],
        )
        .await
        .unwrap();

    let (sentinel, _, _) = goal(
        &store,
        "Sentinel goal",
        vec![task("Collect vendors", TaskKind::Other { doer: None })],
    )
    .await;

    owner
        .execute(
            "SELECT pg_advisory_lock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();
    core_store.notify();
    wait_for_events_lock_contention(&owner).await;

    // Simulate concurrent goal_resume resetting wakes = 0 while drive::drive waits on events::LOCK.
    owner
        .execute(
            "UPDATE work.goals
             SET state = 'open', state_why = '', wakes = 0, wake_tries = 0, state_at = now(), changed_at = now()
             WHERE goal_id = $1",
            &[&goal_a.0],
        )
        .await
        .unwrap();
    owner
        .execute(
            "SELECT pg_advisory_unlock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();

    until("sentinel goal did not queue its run", async || {
        !goal_runs(&store, sentinel).await.is_empty()
    })
    .await;

    assert_eq!(goal_state(&store, goal_a).await, "open");
    server.abort();
}

#[tokio::test]
async fn goal_end_skips_goal_no_longer_done_or_stopped() {
    let (database, store) = store("goal_end_stale_state").await;
    let owner = owner_client(&database).await;
    let magpie = Magpie::keyed(session, vec![("app", text("Noted."))]);
    let (server, core_store) = start_driver_core("goal_end_stale_state", &database, &magpie).await;

    let (goal_a, _, _) = goal(&store, "Resumed goal", Vec::new()).await;
    let (sentinel, _, _) = goal(&store, "Ended sentinel", Vec::new()).await;

    // Mark both done with no open/stopped goals so drive::pass skips drive::drive and goes straight to goal_end::admit.
    owner
        .execute(
            "UPDATE work.goals SET state = 'done', state_why = '', state_at = now() WHERE goal_id = $1",
            &[&goal_a.0],
        )
        .await
        .unwrap();
    owner
        .execute(
            "UPDATE work.goals SET state = 'done', state_why = '', state_at = now() + interval '1 second' WHERE goal_id = $1",
            &[&sentinel.0],
        )
        .await
        .unwrap();

    owner
        .execute(
            "SELECT pg_advisory_lock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();
    core_store.notify();
    wait_for_events_lock_contention(&owner).await;

    // Goal A becomes open again before goal_end::tell acquires events::LOCK.
    owner
        .execute(
            "UPDATE work.goals
             SET state = 'open', state_why = '', wakes = 0, wake_tries = 0, state_at = now(), changed_at = now()
             WHERE goal_id = $1",
            &[&goal_a.0],
        )
        .await
        .unwrap();
    owner
        .execute(
            "SELECT pg_advisory_unlock(hashtextextended('memory.events', 0))",
            &[],
        )
        .await
        .unwrap();

    until("sentinel goal end was not admitted", async || {
        store
            .scoped(&AgentId::new("alpha"), async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT EXISTS (SELECT FROM memory.messages WHERE native #>> '{ended,goal}' = $1)",
                        &[&sentinel.0.to_string()],
                    )
                    .await?
                    .get::<_, bool>(0))
            })
            .await
            .unwrap()
    })
    .await;

    let ended: Vec<String> = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT native #>> '{ended,goal}'
                     FROM memory.messages
                     WHERE native ? 'ended'
                     ORDER BY message_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap();
    assert_eq!(ended, vec![sentinel.0.to_string()]);
    server.abort();
}
