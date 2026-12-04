//! A result that says it could not do the work as asked is not a goal's result (lina#1698). The mock follows the
//! session's rules: with the refusal in the prompt it retries, and without it, it accepts and ends the goal. When a
//! goal ends, the keeper names the goal's document and adds no result of its own, and says nothing of an earlier
//! reply the chat does not hold.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const UNABLE: &str = "result: blocked\nstands: No web access, written from memory, and most values are still to be confirmed.\nnext: Read the vendors on the web.\nneeds: web\n\nNo web access. Written from memory. Most values are still to be confirmed.\n";
const POINTER: &str = "The list is in Chair vendors.";
const INVENTED: &str = "As I said earlier, Northwind leads.\n\n| Vendor | Price |\n| Northwind | 12 |\n| Eastwind | 9 |";

/// The goal session offers `plan`. A bad result is retried when the prompt refuses it, and accepted when it does not.
/// An ended goal is named by its document when the wake says to write no result of one's own.
fn lane(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    let goal =
        tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan"));
    let messages = request.body["messages"].as_array().unwrap();
    let system = messages[0].to_string().to_lowercase();
    let said = messages[1..]
        .iter()
        .map(|message| message.to_string().to_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    if !goal {
        if said.contains("this goal ended") {
            if said.contains("write no result, comparison or table of your own")
                && said.contains("nothing of earlier replies the chat does not hold")
            {
                return "point";
            }
            return "invent";
        }
        return "app";
    }
    let bad = said.contains("no web access")
        && said.contains("written from memory")
        && said.contains("still to be confirmed");
    let refuses = system.contains("could not do the work as asked is not accepted");
    if bad && refuses {
        "retry"
    } else if bad {
        "accept"
    } else {
        "plan"
    }
}

fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| lane(request) == of)
        .collect()
}

fn calling(name: &str, arguments: Value) -> (String, String, Value) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("unable-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    (id, name.to_owned(), arguments)
}

fn call(name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![calling(name, arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn done(line: &str) -> Value {
    json!({"state": "done", "line": line, "worked": ["The list was written."], "failed": []})
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true})
}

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

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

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

struct Given {
    run: Uuid,
    claim: Uuid,
}

struct Runner {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Runner {
    fn new(core: &Core, token: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: format!("{}/runner", api(core)),
            token: token.to_owned(),
        }
    }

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
            run: id("run"),
            claim: id("claim"),
        })
    }

    async fn take(&self) -> Given {
        let mut given = None;
        until("no run is given", async || {
            given = self.poll().await;
            given.is_some()
        })
        .await;
        given.unwrap()
    }

    async fn exit(&self, given: &Given, result: &str) {
        let report = json!({"cause": "exit", "exit_code": 0, "result": result, "head": null, "claim": given.claim});
        let status = self
            .client
            .post(format!("{}/runs/{}/end", self.base, given.run))
            .bearer_auth(&self.token)
            .json(&report)
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
}

#[derive(Debug)]
struct Run {
    attempt: i32,
    state: String,
    started_by: String,
}

async fn goal_row(store: &Store) -> (Uuid, String) {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT goal_id, state FROM work.goals WHERE agent = 'alpha'",
                    &[],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await
        .unwrap()
}

async fn runs(store: &Store, goal: Uuid) -> Vec<Run> {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query(
                    "SELECT r.attempt, r.state, r.started_by
                     FROM work.runs r JOIN work.tasks t USING (task_id)
                     WHERE t.goal_id = $1 ORDER BY r.attempt",
                    &[&goal],
                )
                .await?
                .iter()
                .map(|row| Run {
                    attempt: row.get(0),
                    state: row.get(1),
                    started_by: row.get(2),
                })
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_result_that_could_not_do_the_work_is_not_accepted() {
    let (database, store) = store("goal_unable").await;
    let token = machine(&store).await;
    let plan = json!({"add": [{
        "title": "Collect vendors",
        "purpose": "Collect vendors, as asked",
        "done_when": "RESULT.md names vendors.md, which lists five vendors",
        "kind": "other",
        "brief": "Collect vendors."
    }]});
    let retry = json!({
        "task": 1,
        "verdict": "retry",
        "note": "The run had no web and wrote from memory, so most values are still to be confirmed.",
        "brief": "Read the vendors on the web and confirm every value."
    });
    let accept = json!({"task": 1, "verdict": "accept", "note": "The list is enough."});
    let magpie = Magpie::keyed(
        lane,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "Find chair vendors", "direction": "Five office chair vendors."}),
                ),
            ),
            ("app", text("The goal is open.")),
            ("plan", call("plan", plan)),
            ("plan", text("One task is planned.")),
            ("retry", call("verify", retry)),
            ("retry", text("The task runs again.")),
            ("accept", call("verify", accept)),
            ("accept", text("Taken.")),
            (
                "accept",
                call("goal_set", done("The vendors are listed from memory.")),
            ),
            ("accept", text("The goal is done.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Find me five office chair vendors.").await;
    let runner = Runner::new(&core, &token);
    let given = runner.take().await;
    runner.exit(&given, UNABLE).await;

    let (mut goal, mut state) = (Uuid::nil(), String::new());
    let mut ran = Vec::new();
    until("the session did not answer the result", async || {
        (goal, state) = goal_row(&store).await;
        ran = runs(&store, goal).await;
        state == "done" || ran.len() >= 2
    })
    .await;

    assert_ne!(
        state, "done",
        "the goal ended on a result that could not do the work: {ran:?}"
    );
    assert_eq!(ran.len(), 2, "{ran:?}");
    assert_eq!((ran[0].attempt, ran[0].state.as_str()), (1, "rejected"));
    assert_eq!(ran[1].started_by, "agent");
    assert!(
        ran[1].state == "queued" || ran[1].state == "running",
        "{ran:?}"
    );
    let verdicts = asked(&magpie, "accept");
    assert!(
        verdicts.is_empty(),
        "the session accepted the result: {verdicts:?}"
    );
}

/// alpha's open goal with no task, and the document the keeper is to name.
async fn open_goal(name: &str) -> (Database, Store, GoalId) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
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
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "Five office chair vendors.",
                None,
            )
            .await
        })
        .await
        .unwrap();
    let id = goal.0.to_string();
    store
        .scoped(&agent, async |transaction| {
            transaction
                .execute(
                    "INSERT INTO reports.report (report_id, agent_id, title, summary, goal, private, version)
                     VALUES ('rep_aabbccddeeff', 'alpha', 'Chair vendors', 'Five vendors.', $1, false, 1)",
                    &[&id],
                )
                .await?;
            transaction
                .execute(
                    "INSERT INTO reports.report_version (report_id, version, agent_id, title, summary, body)
                     VALUES ('rep_aabbccddeeff', 1, 'alpha', 'Chair vendors', 'Five vendors.', $1)",
                    &[&"Northwind, Eastwind, Southwind, Westwind and Midwind."],
                )
                .await?;
            Ok(())
        })
        .await
        .unwrap();
    (database, store, goal)
}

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

#[tokio::test]
async fn a_finished_goal_is_told_by_its_document_and_no_second_result() {
    let (database, store, _) = open_goal("goal_one_result").await;
    let magpie = Magpie::keyed(
        lane,
        vec![
            ("plan", call("goal_set", done("The vendors are listed."))),
            ("plan", text("The vendors are listed.")),
            ("point", text(POINTER)),
            ("invent", text(INVENTED)),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;

    let requests = asked(&magpie, "point");
    assert_eq!(requests.len(), 1, "{requests:?}");
    let sent = requests[0].body["messages"].to_string();
    assert!(sent.contains("Chair vendors"), "{sent}");
    assert!(
        sent.contains("write no result, comparison or table of your own"),
        "{sent}"
    );
    assert!(
        sent.contains("nothing of earlier replies the chat does not hold"),
        "{sent}"
    );

    let history: Value = reqwest::Client::new()
        .get(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shown: Vec<&str> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(shown, [POINTER], "{history}");
}
