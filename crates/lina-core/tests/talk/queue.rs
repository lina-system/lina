//! The queue of turns: a message sent 'after this' while a turn runs waits, and a killed core's turn is interrupted.

use std::sync::mpsc;
use std::time::Instant;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use super::{
    Frame, WAIT, alpha, client, data, events, frames, history, more, post, read, said, send, talk,
};

#[tokio::test]
async fn a_message_sent_after_this_while_a_turn_runs_waits_and_runs_next() {
    let database = support::database("talk_queue");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(vec!["First ".into(), "answer.".into()], gate),
        Reply::Stream(vec!["Second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;

    let mut second = talk(
        &core,
        "alpha",
        json!({"message": "Second.", "after_this": true}),
    )
    .await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    assert_eq!(magpie.requests().len(), 1);

    release.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    let turn = [
        "talk.started",
        "run.started",
        "message.started",
        "assistant.delta",
        "assistant.completed",
        "run.completed",
        "done",
    ];
    assert_eq!(events(&first), turn);
    assert_eq!(events(&second), turn);
    assert_eq!(first[0].data.get("delivery"), None);
    assert_eq!(second[0].data["delivery"], "queued");

    let owner = |frames: &[Frame]| frames[1].data["user_message"]["content"].clone();
    let answer = |frames: &[Frame]| data(frames, "assistant.completed")[0].clone();
    let history = history(&core, "alpha").await;
    assert_eq!(
        said(&history),
        [
            (
                first[0].data["message_id"].clone(),
                json!("user"),
                owner(&first)
            ),
            (
                answer(&first)["message_id"].clone(),
                json!("assistant"),
                json!("First answer.")
            ),
            (
                second[0].data["message_id"].clone(),
                json!("user"),
                owner(&second)
            ),
            (
                answer(&second)["message_id"].clone(),
                json!("assistant"),
                json!("Second answer.")
            ),
        ]
    );
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let messages = sent[1].body["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(
        messages[1..],
        [
            json!({"role": "user", "content": owner(&first)}),
            json!({"role": "assistant", "content": "First answer."}),
            json!({"role": "user", "content": owner(&second)}),
        ]
    );
}

#[tokio::test]
async fn a_turn_killed_with_its_core_is_interrupted_at_the_next_start() {
    let database = support::database("talk_recovery");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut held = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "First."}))
        .send()
        .await
        .unwrap();
    let mut body = String::new();
    let deadline = Instant::now() + WAIT;
    while !body.contains("event: assistant.delta") {
        assert!(
            more(&mut held, &mut body, deadline, "an assistant.delta").await,
            "the stream ended with no assistant.delta: {body}"
        );
    }
    // Drop kills the core with SIGKILL.
    drop(core);

    let core = Core::start(&database, &magpie);
    let frames = post(&core, "alpha", "Second.").await;

    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (turns, messages) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let turns: Vec<String> = transaction
                .query("SELECT state FROM memory.turns ORDER BY seq", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            let messages: Vec<(String, String)> = transaction
                .query(
                    "SELECT role, content FROM memory.messages JOIN memory.turns USING (turn_id)
                    ORDER BY seq, message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap();
    assert_eq!(turns, ["interrupted", "complete"]);
    let roles: Vec<&str> = messages.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "user", "assistant"]);
    let owner: Vec<Value> = messages[..2]
        .iter()
        .map(|(_, content)| json!({"role": "user", "content": content}))
        .collect();
    let sent = magpie.requests()[1].body["messages"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(sent[1..], owner);
}
