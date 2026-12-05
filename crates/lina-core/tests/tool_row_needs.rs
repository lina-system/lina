//! A tool row says what it needs (lina#1605): the plan joins the row into the needs of a task that names the tool, and a
//! tool whose row has needs takes only the runs that name it. The row is `gpu-stand-in`, which only test builds have.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{
    self, GoalId, MachineId, NewRun, NewTask, RunId, StartedBy, TaskKind, TaskNeeds,
};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const GPU_TOOL: &str = "gpu-stand-in";

const LEASE: Duration = Duration::from_secs(600);

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn call(name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(format!("call_{name}"), name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

/// A store with alpha.
async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// A joined machine whose last poll named `tools`: steady, with a 4000 MiB GPU 0 and a 16000 MiB GPU 1.
async fn machine(store: &Store, name: &str, tools: &[String]) -> MachineId {
    let facts = work::Facts {
        os: work::Os::Linux,
        arch: "x86_64".to_owned(),
        cpus: 32,
        memory: 128_000,
        gpus: vec![
            work::Gpu {
                index: 0,
                memory: 4000,
            },
            work::Gpu {
                index: 1,
                memory: 16_000,
            },
        ],
        permissions: work::Permissions::default(),
        unconfined: Vec::new(),
        user_setup: Vec::new(),
        slots: 1,
        gpu_slots: 1,
        steady: true,
        fast_link: true,
    };
    shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, name, &keeper, name, LEASE).await?;
        let token = format!("synthetic-token-{name}");
        let machine = work::machine_join(transaction, name, &token)
            .await?
            .expect("the join code holds");
        work::machine_seen(transaction, machine, tools, &facts).await?;
        Ok(machine)
    })
    .await
}

/// The queued run of a new task in a goal of its own, the task and the run both naming `tool`.
async fn queued(store: &Store, tool: Option<&str>) -> RunId {
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    shared(store, async |transaction| {
        let goal: GoalId = work::goal_open(
            transaction,
            &owner,
            conversation,
            "render",
            "render it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "render".to_owned(),
            purpose: "render".to_owned(),
            done_when: "it is rendered".to_owned(),
            kind: TaskKind::Other { doer: None },
            brief: "render it".to_owned(),
            skills: Vec::new(),
            tool: tool.map(str::to_owned),
            after: Vec::new(),
            needs: TaskNeeds::planned(Default::default(), tool).unwrap(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief: "render it",
            started_by: StartedBy::Plan,
            tool,
        };
        Ok(work::run_queue(transaction, task, new).await?.unwrap())
    })
    .await
}

async fn claim(
    store: &Store,
    machine: MachineId,
    tools: &[String],
    free_gpus: &[u32],
) -> Option<work::Claimed> {
    shared(store, async |transaction| {
        work::run_claim(transaction, machine, tools, free_gpus, LEASE).await
    })
    .await
}

#[tokio::test]
async fn a_planned_task_carries_the_needs_of_its_tool_s_row() {
    let (database, store) = store("tool_row_planned").await;
    machine(&store, "render-box", &[GPU_TOOL.to_owned()]).await;
    // A skill with no needs: its task is joined a second time, with the skill, and keeps the row's needs.
    let home = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("tool-row-needs-{}", std::process::id()));
    let skill = home.join("skills/clip-notes");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: clip-notes\ndescription: Note the clip.\n---\nNote it.\n",
    )
    .unwrap();
    let task = |title: &str, skills: &[&str], needs: Value| {
        json!({
            "title": title,
            "purpose": "A clip to show",
            "done_when": "RESULT.md names clip.md",
            "kind": "other",
            "brief": "Render one.",
            "tool": GPU_TOOL,
            "skills": skills,
            "needs": needs
        })
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it."}),
                ),
            ),
            ("app", text("The goal is open.")),
            (
                "goal",
                call(
                    "plan",
                    json!({"add": [
                        task("Plain", &[], Value::Null),
                        task("Large", &["clip-notes"], json!({"memory": 1000}))
                    ]}),
                ),
            ),
            ("goal", text("Planned.")),
        ],
    );
    let vars = [("LINA_HOME", home.to_str().unwrap())];
    let core = Core::launch(&database, &magpie, &vars, GOAL_DRIVER_ON);
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Render a clip."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    response.text().await.unwrap();
    // The goal's second request carries the result of its plan call, so the plan is stored by then.
    let deadline = Instant::now() + Duration::from_secs(40);
    let planned = loop {
        let mut goal = magpie
            .requests()
            .into_iter()
            .filter(|r| session(r) == "goal");
        if let Some(request) = goal.nth(1) {
            break request;
        }
        assert!(Instant::now() < deadline, "the goal turn did not plan");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let needs: Vec<Value> = shared(&store, async |transaction| {
        let rows = transaction
            .query("SELECT needs FROM work.tasks ORDER BY n", &[])
            .await?;
        Ok(rows.iter().map(|row| row.get(0)).collect())
    })
    .await;
    assert_eq!(needs.len(), 2, "{}", planned.body["messages"]);
    assert_eq!(needs[0]["own"], json!({}));
    assert_eq!(
        needs[0]["joined"],
        json!({"gpu_memory": 8000, "steady": true})
    );
    assert!(needs[1]["skills"].is_string(), "{}", needs[1]);
    assert_eq!(needs[1]["own"], json!({"memory": 1000}));
    assert_eq!(
        needs[1]["joined"],
        json!({"memory": 1000, "gpu_memory": 8000, "steady": true})
    );
}

#[tokio::test]
async fn a_run_that_names_no_tool_goes_to_the_first_tool_whose_row_has_no_needs() {
    let (_database, store) = store("tool_row_unnamed").await;
    let gpu_only = [GPU_TOOL.to_owned()];
    let mixed = [GPU_TOOL.to_owned(), "claude".to_owned()];
    let renderer = machine(&store, "render-box", &gpu_only).await;
    let both = machine(&store, "both-box", &mixed).await;
    let run = queued(&store, None).await;

    assert_eq!(claim(&store, renderer, &gpu_only, &[0, 1]).await, None);
    let claimed = claim(&store, both, &mixed, &[0, 1])
        .await
        .expect("a machine with a plain tool");
    assert_eq!(claimed.run, run);
    assert_eq!(claimed.tool.as_deref(), Some("claude"));
    assert_eq!(claimed.gpu, None);
}

#[tokio::test]
async fn a_run_that_names_a_gpu_tool_holds_a_free_gpu_that_fits_its_row() {
    let (_database, store) = store("tool_row_named").await;
    let tools = [GPU_TOOL.to_owned()];
    let renderer = machine(&store, "render-box", &tools).await;
    let run = queued(&store, Some(GPU_TOOL)).await;

    assert_eq!(
        claim(&store, renderer, &tools, &[0]).await,
        None,
        "only the GPU under the row's 8000 MiB is free"
    );
    let claimed = claim(&store, renderer, &tools, &[0, 1])
        .await
        .expect("a free GPU that fits");
    assert_eq!(claimed.run, run);
    assert_eq!(claimed.tool.as_deref(), Some(GPU_TOOL));
    assert_eq!(claimed.gpu, Some(1));
}
