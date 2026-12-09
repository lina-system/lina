//! A goal turn searches and opens what its agent may read (lina#1518), and names skills from the index of its
//! workers' role. A line the person said in the agent's conversation is found and read. Another agent's private line
//! is not. A skill the index names reaches the run's brief, and a name that is not in the index makes no run.

use lina_mock_magpie as magpie;
mod opening;
mod server;
mod support;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{GoalId, RunId};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use tokio_postgres::NoTls;

const ALPHA: &str = "ALPHAFACTTOKEN";
const BETA: &str = "BETAFACTTOKEN";
const SKILL: &str = "vendors-index";

/// The goal session's requests offer `plan`; every other request is a conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect()
}

fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn post(core: &Core, agent: &str, message: &str) {
    let response = reqwest::Client::new()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

/// The uid of the person's message that holds `text`.
async fn said(database: &Database, text: &str) -> String {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .query_one(
            "SELECT uid::text FROM memory.messages
             WHERE role = 'user' AND strpos(content, $1) > 0",
            &[&text],
        )
        .await
        .unwrap()
        .get(0)
}

fn results(body: &Value) -> Vec<(String, Value)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                serde_json::from_str(message["content"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

fn home_with_skill() -> PathBuf {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("goal-read-{}", std::process::id()));
    let _ = fs::remove_dir_all(&home);
    let folder = home.join("skills").join(SKILL);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("SKILL.md"),
        format!("---\nname: {SKILL}\ndescription: Name the vendors.\n---\nName them.\n"),
    )
    .unwrap();
    let renamed = home.join("skills").join("folder-name");
    fs::create_dir_all(&renamed).unwrap();
    fs::write(
        renamed.join("SKILL.md"),
        "---\nname: fancy-name\ndescription: A fancy name.\n---\nRename.\n",
    )
    .unwrap();
    let profile = home
        .join("profiles")
        .join("alpha")
        .join("skills")
        .join("profile-only");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join("SKILL.md"),
        "---\nname: profile-only\ndescription: A profile skill.\n---\nProfile.\n",
    )
    .unwrap();
    home
}

#[tokio::test]
async fn a_goal_turn_reads_what_its_agent_may_and_names_skills_from_the_index() {
    let database = support::database("goal_read");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);

    let noted = Magpie::start(vec![text("noted"), text("noted")]);
    let core = Core::start(&database, &noted);
    post(&core, "beta", &format!("The private word is {BETA}.")).await;
    post(
        &core,
        "alpha",
        &format!("The line to find later is {ALPHA}."),
    )
    .await;
    let alpha = said(&database, ALPHA).await;
    let beta = said(&database, BETA).await;
    drop(core);

    let home = home_with_skill();
    let plan_known = json!({
        "add": [{
            "title": "Collect vendors",
            "purpose": "Find the vendors",
            "done_when": "RESULT.md names vendors.md",
            "kind": "other",
            "brief": "Collect five vendors.",
            "skills": [SKILL]
        }]
    });
    let plan_unknown = json!({
        "add": [{
            "title": "Invent a method",
            "purpose": "Find a method",
            "done_when": "RESULT.md names method.md",
            "kind": "other",
            "brief": "Invent one.",
            "skills": ["fancy-name"]
        }]
    });
    let plan_subagent = json!({
        "add": [{
            "title": "Look up one",
            "purpose": "Look up one vendor",
            "done_when": "RESULT.md names one.md",
            "kind": "other",
            "brief": "Look up one vendor.",
            "skills": [SKILL],
            "tool": "subagent"
        }]
    });
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                Reply::Calls(vec![call(
                    "call_open_goal",
                    "goal_open",
                    json!({"title": "Find the line", "purpose": "What was said", "direction": "Read what was said."}),
                )]),
            ),
            ("app", text("The goal is open.")),
            (
                "goal",
                Reply::Calls(vec![
                    call("call_find", "search", json!({"query": ALPHA})),
                    call("call_hide", "search", json!({"query": BETA})),
                    call("call_read", "open", json!({"ref": format!("msg:{alpha}")})),
                    call("call_shut", "open", json!({"ref": format!("msg:{beta}")})),
                ]),
            ),
            (
                "goal",
                Reply::Calls(vec![call("call_plan", "plan", plan_known)]),
            ),
            (
                "goal",
                Reply::Calls(vec![call("call_bad", "plan", plan_unknown)]),
            ),
            (
                "goal",
                Reply::Calls(vec![call("call_sub", "plan", plan_subagent)]),
            ),
            ("goal", text("The known skill is planned.")),
        ],
    );
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        GOAL_DRIVER_ON,
    );
    post(&core, "alpha", "Find the line and plan from it.").await;
    until("the goal turn did not finish", async || {
        asked(&magpie, "goal").len() >= 5
    })
    .await;

    let goal = asked(&magpie, "goal");
    let names: Vec<&str> = goal[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    for offered in ["search", "open"] {
        assert!(names.contains(&offered), "{names:?}");
    }
    for absent in ["skills_list", "skill_view", "read_file", "terminal"] {
        assert!(!names.contains(&absent), "{names:?}");
    }
    let prompt = goal[0].body["messages"][0]["content"].as_str().unwrap();
    assert!(prompt.contains("[LINA skills]"), "{prompt}");

    let found = results(&goal[1].body);
    let by_id = |id: &str| {
        found
            .iter()
            .find(|(call, _)| call == id)
            .unwrap_or_else(|| panic!("{found:?}"))
            .1
            .clone()
    };
    let hits = by_id("call_find");
    assert_eq!(hits["hits"][0]["ref"], format!("msg:{alpha}"));
    assert!(hits["hits"][0]["excerpt"].as_str().unwrap().contains(ALPHA));
    assert_eq!(
        by_id("call_hide"),
        // The mock was given no embedder.
        json!({"hits": [], "vector_leg": "missing: magpie returned HTTP 404: no embeddings"})
    );
    assert!(by_id("call_read")["text"].as_str().unwrap().contains(ALPHA));
    let shut = by_id("call_shut");
    assert!(
        shut["error"].as_str().unwrap().contains("not readable"),
        "{shut}"
    );
    assert!(shut.get("text").is_none(), "{shut}");
    // On the engine a note of the turn's opening message stands in for skills_list.
    let heard = opening::text(&goal[0].body["messages"][1]);
    let listed = heard
        .split_once("[LINA skills]")
        .and_then(|(_, rest)| rest.split_once("\n\n[LINA goal] "))
        .unwrap_or_else(|| panic!("no skills note in {heard}"))
        .0;
    let lines: Vec<&str> = listed.lines().collect();
    assert!(
        lines.contains(&format!("- {SKILL}: Name the vendors.").as_str()),
        "{listed}"
    );
    assert!(lines.contains(&"- folder-name: A fancy name."), "{listed}");
    assert!(!listed.contains("fancy-name"), "{listed}");
    assert!(!listed.contains("profile-only"), "{listed}");

    let planned = by_id_in(&goal[2].body, "call_plan");
    assert_eq!(planned["tasks"][0]["title"], "Collect vendors");
    let refused = by_id_in(&goal[3].body, "call_bad");
    assert!(
        refused["error"].as_str().unwrap().contains("fancy-name")
            && refused["error"]
                .as_str()
                .unwrap()
                .contains("not in the index"),
        "{refused}"
    );
    let subagent = by_id_in(&goal[4].body, "call_sub");
    assert!(
        subagent["error"]
            .as_str()
            .unwrap()
            .contains("does not load skills"),
        "{subagent}"
    );

    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let goal_id = GoalId(
        store
            .scoped(&AgentId::new("alpha"), async |transaction| {
                Ok(transaction
                    .query_one("SELECT goal_id FROM work.goals WHERE agent = 'alpha'", &[])
                    .await?
                    .get(0))
            })
            .await
            .unwrap(),
    );
    until("the run was not queued", async || {
        !runs(&store, goal_id).await.is_empty()
    })
    .await;
    let runs = runs(&store, goal_id).await;
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(
        runs[0].1.contains(&format!("Skills: {SKILL}")),
        "{}",
        runs[0].1
    );
    let tasks: Vec<(String, Vec<String>)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT title, skills FROM work.tasks WHERE goal_id = $1 ORDER BY n",
                    &[&goal_id.0],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(
        tasks,
        [("Collect vendors".to_owned(), vec![SKILL.to_owned()])]
    );
}

#[tokio::test]
async fn a_goal_turn_is_refused_needs_the_plan_does_not_take() {
    let database = support::database("goal_needs");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let task = |tool: &str, needs: Value| {
        json!({
            "add": [{
                "title": "Render the clip",
                "purpose": "A clip to show",
                "done_when": "RESULT.md names clip.md",
                "kind": "other",
                "brief": "Render one.",
                "tool": tool,
                "needs": needs
            }]
        })
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                Reply::Calls(vec![call(
                    "call_open_goal",
                    "goal_open",
                    json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it."}),
                )]),
            ),
            ("app", text("The goal is open.")),
            (
                "goal",
                Reply::Calls(vec![call(
                    "call_unknown",
                    "plan",
                    task("claude", json!({"cpus": 8})),
                )]),
            ),
            (
                "goal",
                Reply::Calls(vec![call(
                    "call_sub",
                    "plan",
                    task("subagent", json!({"os": "linux"})),
                )]),
            ),
            ("goal", text("Nothing is planned.")),
        ],
    );
    let core = Core::launch(&database, &magpie, &[], GOAL_DRIVER_ON);
    post(&core, "alpha", "Render a clip.").await;
    until("the goal turn did not finish", async || {
        asked(&magpie, "goal").len() >= 3
    })
    .await;

    let goal = asked(&magpie, "goal");
    // On the engine a need the plan's schema does not allow never reaches the core: the engine refuses the call, and
    // its result is the engine's validation error as plain text, naming the argument (docs/core/engine.md).
    let unknown = result_in(&goal[1].body, "call_unknown");
    let (refusal, _) = unknown.split_once("\n\nReceived arguments:").unwrap();
    assert_eq!(
        refusal, "Validation failed for tool \"plan\":\n  - add/0/needs/cpus: must not be present",
        "{unknown}"
    );
    let subagent: Value = serde_json::from_str(&result_in(&goal[2].body, "call_sub")).unwrap();
    assert!(
        subagent["error"]
            .as_str()
            .unwrap()
            .contains("takes no needs"),
        "{subagent}"
    );
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let tasks: i64 = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.tasks", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(tasks, 0);
}

/// The text of the result of call `id` in a request's messages.
fn result_in(body: &Value, id: &str) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .and_then(|message| message["content"].as_str())
        .unwrap_or_else(|| panic!("{body}"))
        .to_owned()
}

fn by_id_in(body: &Value, id: &str) -> Value {
    results(body)
        .into_iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("{}", body))
        .1
}

async fn runs(store: &Store, goal: GoalId) -> Vec<(RunId, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT r.run_id, r.brief FROM work.runs r
                     JOIN work.tasks t USING (task_id) WHERE t.goal_id = $1 ORDER BY r.attempt",
                    &[&goal.0],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (RunId(row.get(0)), row.get(1)))
                .collect())
        })
        .await
        .unwrap()
}
