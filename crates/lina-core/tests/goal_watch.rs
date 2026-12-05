//! The agent that watches all goals (lina#1416): the person's `watch_agent` (lina#1697) is told every agent's goals in
//! its conversation's note, each with its keeper, and the stuck ones at its end, while it reads nothing of another
//! agent's conversations. No other agent, the `lina_agent` included, is told another agent's goal.

use lina_mock_magpie as magpie;
mod server;
mod support;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTodo, OpenedBy, SettingsEdit, SettingsWrite};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, TOKEN};
use uuid::Uuid;

/// A word only a message of beta's own conversations carries.
const PRIVATE: &str = "zanzibar-lantern-7731";

/// The messages of a request after its system prompt.
fn messages(request: &Request) -> Vec<Value> {
    request.body["messages"].as_array().unwrap()[1..].to_vec()
}

fn content(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
}

/// One step of the person's talk with `agent`.
async fn talk(core: &Core, agent: &str, message: &str) {
    let response = reqwest::Client::new()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

/// beta's open goal, whose conversation holds a message with the private word, woken three times in a row with nothing
/// changed, so it reads stuck.
async fn stuck_goal(store: &Store) -> GoalId {
    let agent = AgentId::new("beta");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            let conversation: Uuid = transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'beta', 'goal', 'You drive one goal of beta.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            transaction
                .execute(
                    "INSERT INTO memory.messages (uid, source, agent_id, conversation_id, role, speaker, scope,
                                                  content, content_sha256, ts)
                     VALUES ('beta:private', 'agent', 'beta', $1, 'user', 'owner', 'agent', $2, 'x', now())",
                    &[&conversation.to_string(), &format!("The code word is {PRIVATE}.")],
                )
                .await?;
            Ok(conversation)
        })
        .await
        .unwrap();
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Renew the lease",
                "do it well",
                None,
                None,
            )
            .await?;
            for _ in 0..3 {
                assert!(work::goal_wake(transaction, goal).await?);
            }
            Ok(goal)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn the_watcher_is_told_every_stuck_goal_and_reads_no_conversation_of_another_agent() {
    let database = support::database("goal_watch");
    for agent in ["alpha", "beta"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    database.lina_core(&["agent", "set", "beta", "--display-name", "Beta Keeper"]);
    database.lina_core(&["person", "set", "--watch-agent", "alpha"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let goal = stuck_goal(&store).await;
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["Renew the lease is stuck.".to_owned()],
        None,
    )]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "What is stuck now?").await;

    let [first] = <[Request; 1]>::try_from(magpie.requests()).unwrap();
    let steps = messages(&first);
    let note = content(steps.last().unwrap());
    assert!(note.starts_with("[LINA note]"), "{note}");
    let line = format!("Renew the lease (goal {}, kept by Beta Keeper)", goal.0);
    assert!(
        note.contains(&format!(
            "Goals of every agent changed since your last step:\n- {line}: stuck"
        )),
        "{note}"
    );
    assert!(note.ends_with(&format!("Stuck now: {line}.")), "{note}");
    // Beta's own conversations stay its own.
    assert!(
        !first.body.to_string().contains(PRIVATE),
        "the request carries beta's message"
    );
}

#[tokio::test]
async fn the_watch_agent_is_told_the_stuck_goal_and_the_lina_agent_is_not() {
    let database = support::database("goal_watch_agent");
    for agent in ["alpha", "beta", "gamma"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    database.lina_core(&[
        "person",
        "set",
        "--lina-agent",
        "alpha",
        "--watch-agent",
        "gamma",
    ]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let goal = stuck_goal(&store).await;
    let reply = || Reply::Stream(vec!["Noted.".to_owned()], None);
    let magpie = Magpie::start(vec![reply(), reply()]);
    let core = Core::start(&database, &magpie);

    talk(&core, "gamma", "What is stuck now?").await;
    talk(&core, "alpha", "What is stuck now?").await;

    let [watcher, lina] = <[Request; 2]>::try_from(magpie.requests()).unwrap();
    let steps = messages(&watcher);
    let note = content(steps.last().unwrap());
    assert!(
        note.ends_with(&format!(
            "Stuck now: Renew the lease (goal {}, kept by beta).",
            goal.0
        )),
        "{note}"
    );
    assert!(
        !lina.body.to_string().contains("Renew the lease"),
        "the lina_agent is told another agent's goal"
    );
}

#[tokio::test]
async fn with_no_watch_agent_the_lina_agent_is_told_no_goal_of_another_agent() {
    let database = support::database("goal_watch_unset");
    for agent in ["alpha", "beta"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    database.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    stuck_goal(&store).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Noted.".to_owned()], None)]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "What is stuck now?").await;

    let [lina] = <[Request; 1]>::try_from(magpie.requests()).unwrap();
    assert!(
        !lina.body.to_string().contains("Renew the lease"),
        "the lina_agent is told another agent's goal"
    );
}

/// The ceiling is one. Call before the person row exists: its etag covers that row.
async fn set_ceiling(store: &Store) {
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
}

/// One open judgement, and beta's goal with no task and no wake.
async fn held_at_ceiling(store: &Store) -> GoalId {
    let options = [];
    store
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &AgentId::new("beta"),
                NewTodo {
                    goal: None,
                    task: None,
                    what: "Which wood?",
                    why: "The finish waits on it.",
                    recommend: "",
                    material: "",
                    once_key: None,
                    options: &options,
                    due: None,
                    judgement: true,
                    held: true,
                    opened_by: OpenedBy::Agent,
                },
            )
            .await
        })
        .await
        .unwrap()
        .unwrap();
    let agent = AgentId::new("beta");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'beta', 'goal', 'You drive one goal of beta.')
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
                "Oil the hinge",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn the_watcher_counts_a_goal_held_at_the_ceiling() {
    let database = support::database("goal_watch_held");
    for agent in ["alpha", "beta"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    set_ceiling(&store).await;
    database.lina_core(&["person", "set", "--watch-agent", "alpha"]);
    let goal = held_at_ceiling(&store).await;
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Noted.".to_owned()], None)]);
    let core = Core::start(&database, &magpie);

    talk(&core, "alpha", "What is open now?").await;

    let [first] = <[Request; 1]>::try_from(magpie.requests()).unwrap();
    let steps = messages(&first);
    let note = content(steps.last().unwrap());
    let line = format!(
        "Oil the hinge (goal {}, kept by beta): not_started - judgement to-dos are at the ceiling",
        goal.0
    );
    assert!(note.contains(&line), "{note}");
    assert!(
        note.contains("Now: 1 not_started. Stuck now: none."),
        "{note}"
    );
}
