//! A file a proven run of a goal handed in is read with `open` by the goal's session and by the agent that keeps the
//! goal, from its app conversation, and by no other agent; the goal's digest names the ref to open (lina#1857).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::artifacts;
use lina_core::store::{AgentId, Store};
use lina_core::verify;
use lina_core::work::{self, End, NewRun, NewTask, RunId, StartedBy, TaskKind};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const NOTES: &str = "the shed notes";

const RUN_RESULT: &str = "result: done\nstands: It is written.\nnext: Read the files.\nartifacts: notes.md\n\nSee the files.";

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

fn opens(id: &str, reference: &str) -> Reply {
    let arguments = json!({"ref": reference});
    Reply::Calls(vec![(id.to_owned(), "open".to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

/// What `open` answered in the request that follows its call.
fn answer(request: &Request) -> Value {
    let result = request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")
        .unwrap();
    serde_json::from_str(result["content"].as_str().unwrap()).unwrap()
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

/// alpha's open goal with a proven run that uploaded notes.md, staged in `home`.
async fn proven(database: &Database, home: &Path) -> RunId {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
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
    let (run, claim) = store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &owner,
                conversation,
                "Paint the shed",
                "do it well",
                None,
                None,
            )
            .await?;
            work::machine_invite(transaction, "box", &owner, "box", Duration::from_secs(600))
                .await?;
            let machine = work::machine_join(transaction, "box", "synthetic-token-box")
                .await?
                .unwrap();
            let new = NewTask {
                title: "Write it".to_owned(),
                purpose: "Write it".to_owned(),
                done_when: "it is written".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "write".to_owned(),
                skills: Vec::new(),
                tool: None,
                after: Vec::new(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            let task = work::plan_change(transaction, goal, &[new], &[]).await?[0];
            let new = NewRun {
                brief: "write",
                started_by: StartedBy::Plan,
                tool: None,
            };
            let run = work::run_queue(transaction, task, new).await?.unwrap();
            let claimed = work::run_claim(
                transaction,
                machine,
                &["claude".to_owned()],
                &[],
                Duration::from_secs(600),
            )
            .await?
            .unwrap();
            Ok((run, claimed.claim))
        })
        .await
        .unwrap();
    let kept = artifacts::keep(&store, home, run, claim, "notes.md", NOTES.into());
    assert!(kept.await.unwrap());
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(RUN_RESULT),
        head: None,
    };
    let ended = store
        .shared(async |transaction| work::run_end(transaction, run, claim, end).await)
        .await;
    assert!(ended.unwrap());
    verify::one(&store, run).await.unwrap();
    run
}

#[tokio::test]
async fn only_the_goals_own_agent_opens_a_file_its_proven_run_handed_in() {
    let database = support::database("goal_files");
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("goal-files");
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    let run = proven(&database, &home).await;
    let reference = format!("file:{}/notes.md", run.0);
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", opens("open_goal", &reference)),
            ("goal", text("I read the notes.")),
            ("app", opens("open_alpha", &reference)),
            ("app", text("Alpha read the notes.")),
            ("app", opens("open_beta", &reference)),
            ("app", text("Beta could not read them.")),
        ],
    );
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        GOAL_DRIVER_ON,
    );
    until("the goal session did not read the file", async || {
        asked(&magpie, "goal").len() >= 2
    })
    .await;
    let goal = asked(&magpie, "goal");
    let digest = goal[0].body["messages"].to_string();
    assert!(digest.contains(&format!("open {reference}")), "{digest}");
    let opened = answer(&goal[1]);
    assert_eq!(opened["text"], NOTES, "{opened}");

    post(&core, "alpha", "Read the notes.").await;
    let alpha = asked(&magpie, "app");
    assert_eq!(answer(&alpha[1])["text"], NOTES);

    post(&core, "beta", "Read the notes.").await;
    let beta = asked(&magpie, "app");
    let refused = answer(&beta[3]);
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("is not readable"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_digest_names_the_machine_each_run_worked_on() {
    let database = support::database("goal_files_machine");
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("goal-files-machine");
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    proven(&database, &home).await;
    let magpie = Magpie::keyed(session, vec![("goal", text("Noted."))]);
    let _core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        GOAL_DRIVER_ON,
    );
    until("the goal session was not woken", async || {
        !asked(&magpie, "goal").is_empty()
    })
    .await;
    let digest = asked(&magpie, "goal")[0].body["messages"].to_string();
    assert!(digest.contains("run 1: proven on box by "), "{digest}");
}
