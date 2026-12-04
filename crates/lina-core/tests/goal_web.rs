//! A goal digest says which proven tool reads the web on which joined machine. Absent means it does not.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId};
use magpie::{Magpie, Reply, Request};
use server::{Core, GOAL_DRIVER_ON};
use support::Database;
use uuid::Uuid;

/// The goal session's requests offer `plan`; no other session is asked here.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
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

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// A joined machine that lists `tools` as proven. `unconfined` names the ones it runs without a sandbox.
async fn machine(store: &Store, name: &str, tools: &[&str], unconfined: &[&str]) {
    let owned: Vec<String> = tools.iter().map(|tool| (*tool).to_owned()).collect();
    let open: Vec<String> = unconfined.iter().map(|tool| (*tool).to_owned()).collect();
    let token = format!("synthetic-token-{name}");
    store
        .shared(async move |transaction| {
            let machine = work::machine_invite(
                transaction,
                name,
                &AgentId::new("alpha"),
                name,
                Duration::from_secs(600),
            )
            .await?;
            work::machine_join(transaction, name, &token)
                .await?
                .unwrap();
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: Vec::new(),
                permissions: work::Permissions::default(),
                unconfined: open,
                user_setup: Vec::new(),
                slots: 1,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &owned, &facts).await?;
            Ok(())
        })
        .await
        .unwrap();
}

/// alpha's open goal with no tasks, which the driver wakes its session to plan.
async fn goal(store: &Store) -> GoalId {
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
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
}

fn digest_of(magpie: &Magpie) -> String {
    let request = magpie
        .requests()
        .into_iter()
        .find(|request| session(request) == "goal")
        .unwrap();
    request.body["messages"][1]["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_digest_says_which_proven_tool_reads_the_web_on_which_machine() {
    let (database, store) = store("goal_web").await;
    // claude reads the web in every mode. cursor reads it only unconfined. aside never does.
    machine(&store, "desk", &["claude"], &[]).await;
    machine(&store, "open", &["cursor"], &["cursor"]).await;
    machine(&store, "shut", &["cursor"], &[]).await;
    machine(&store, "side", &["aside"], &["aside"]).await;
    goal(&store).await;
    let magpie = Magpie::keyed(
        session,
        vec![("goal", text("I see which tools read the web."))],
    );
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the goal session was not woken", async || {
        magpie
            .requests()
            .iter()
            .any(|request| session(request) == "goal")
    })
    .await;

    let digest = digest_of(&magpie);
    let tools = digest
        .split_once("Proven tools:\n")
        .map(|(_, rest)| {
            rest.lines()
                .take_while(|line| line.starts_with("- "))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert_eq!(
        tools,
        [
            "- claude on desk, reads the web",
            "- cursor on open, reads the web",
            "- cursor on shut",
            "- aside on side",
        ],
        "{digest}"
    );
}
