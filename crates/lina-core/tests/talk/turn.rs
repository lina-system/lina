//! One turn of the talk route: a posted message is streamed and kept, and a failed call of magpie is retried.

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, KEY};
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use super::{
    Frame, alpha, base, counted, data, events, heard, history, opening, owner, post, said, text_of,
    turns, usage,
};

#[tokio::test]
async fn a_posted_message_runs_one_turn_and_is_kept() {
    let database = support::database("talk_one_turn");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["Hello, ".into(), "owner.".into()],
        Some(usage(4, 3)),
    )]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "  Hi, Alpha.  ").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let talk = &frames[0].data;
    let content = frames[1].data["user_message"]["content"].as_str().unwrap();
    assert!(content.starts_with("[LINA app] "), "{content:?}");
    assert!(content.ends_with(" UTC\n\nHi, Alpha."), "{content:?}");
    let reply = &frames[2].data["message"]["id"];
    let deltas: String = data(&frames, "assistant.delta")
        .iter()
        .map(|delta| {
            assert_eq!(delta["message_id"], *reply);
            delta["delta"].as_str().unwrap()
        })
        .collect();
    assert_eq!(deltas, "Hello, owner.");
    let completed = data(&frames, "assistant.completed");
    assert_eq!(
        (&completed[0]["message_id"], &completed[0]["content"]),
        (reply, &json!("Hello, owner."))
    );
    let run = data(&frames, "run.completed");
    assert_eq!(run[0]["message_id"], *reply);
    assert_eq!(run[0]["usage"], counted(4, 3));

    let sent = magpie.requests();
    assert_eq!(
        (sent[0].method.as_str(), sent[0].path.as_str()),
        ("POST", "/v1/chat/completions")
    );
    assert_eq!(sent[0].headers["authorization"], format!("Bearer {KEY}"));
    let notes = heard(&sent[0].body["messages"][1], &json!(content));
    assert!(notes.starts_with("Today is "), "{notes:?}");

    let history = history(&core, "alpha").await;
    assert_eq!(history["agent"], "alpha");
    assert_eq!(history["session_id"], talk["session_id"]);
    assert_eq!(
        said(&history),
        [
            (talk["message_id"].clone(), json!("user"), json!(content)),
            (reply.clone(), json!("assistant"), json!("Hello, owner.")),
        ]
    );

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let (turns, messages) = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let turns: Vec<String> = transaction
                .query("SELECT state FROM memory.turns", &[])
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect();
            let messages: Vec<(String, String, String)> = transaction
                .query(
                    "SELECT uid, role, content FROM memory.messages ORDER BY message_id",
                    &[],
                )
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect();
            Ok((turns, messages))
        })
        .await
        .unwrap();
    assert_eq!(turns, ["complete"]);
    let ids = (
        talk["message_id"].as_str().unwrap(),
        reply.as_str().unwrap(),
    );
    assert_eq!(
        messages,
        [
            (ids.0.to_owned(), "user".to_owned(), content.to_owned()),
            (
                ids.1.to_owned(),
                "assistant".to_owned(),
                "Hello, owner.".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn each_request_is_the_one_before_it_and_its_answer() {
    let database = support::database("talk_replay");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["First answer.".into()], None),
        Reply::Status(
            400,
            json!({"error": {"message": "upstream down"}}).to_string(),
        ),
        Reply::Stream(vec!["Third answer.\n[next]\nAnd more.".into()], None),
        Reply::Stream(vec!["Fourth answer.".into()], None),
    ]);
    // Per turn: the owner's stored message, and the messages the turn completed with.
    let mut turns: Vec<(Value, Vec<Value>)> = Vec::new();
    let mut record = |frames: &[Frame]| {
        let completed = data(frames, "assistant.completed")
            .iter()
            .map(|message| json!({"role": "assistant", "content": message["content"]}))
            .collect();
        turns.push((frames[1].data["user_message"].clone(), completed));
    };

    let core = Core::start(&database, &magpie);
    record(&post(&core, "alpha", "one").await);
    let failed = post(&core, "alpha", "two").await;
    assert_eq!(
        events(&failed),
        ["talk.started", "run.started", "error", "done"]
    );
    let error = data(&failed, "error")[0];
    assert_eq!(error["cause"], "refused", "{error}");
    assert!(error.get("message").is_none(), "{error}");
    record(&failed);
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--persona",
        "Alpha now speaks in verse.",
    ]);
    drop(core);
    let core = Core::start(&database, &magpie);
    record(&post(&core, "alpha", "three").await);
    record(&post(&core, "alpha", "four").await);

    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 4);
    assert_eq!(sent[0].len(), 2);
    heard(&sent[0][1], &turns[0].0["content"]);
    for (index, pair) in sent.windows(2).enumerate() {
        let (carried, opening) = pair[1].split_at(pair[1].len() - 1);
        // The model reads its own answer whole, as it wrote it: the bubbles are the person's view of it.
        let bubbles: Vec<&str> = turns[index]
            .1
            .iter()
            .map(|message| message["content"].as_str().unwrap())
            .collect();
        let mut expected = pair[0].clone();
        if !bubbles.is_empty() {
            expected.push(json!({"role": "assistant", "content": bubbles.join("\n[next]\n")}));
        }
        assert_eq!(carried, expected, "request {}", index + 2);
        heard(&opening[0], &turns[index + 1].0["content"]);
    }
    assert_eq!(turns[2].1.len(), 2);
    assert!(sent.iter().all(|messages| messages[0] == sent[0][0]));
    assert_eq!(sent[0][0]["role"], "system");
}

#[tokio::test]
async fn a_reply_cut_at_a_marker_line_is_two_messages() {
    let database = support::database("talk_several");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(
        vec!["One.\n[ne".into(), "xt]\nTwo.".into()],
        None,
    )]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Tell me twice.").await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let ids: Vec<&Value> = data(&frames, "message.started")
        .iter()
        .map(|started| &started["message"]["id"])
        .collect();
    assert_ne!(ids[0], ids[1]);
    for (id, text) in ids.iter().zip(["One.", "Two."]) {
        let deltas: String = data(&frames, "assistant.delta")
            .iter()
            .filter(|delta| delta["message_id"] == **id)
            .map(|delta| delta["delta"].as_str().unwrap())
            .collect();
        assert_eq!(deltas, text);
    }
    let completed: Vec<(&Value, &Value)> = data(&frames, "assistant.completed")
        .iter()
        .map(|completed| (&completed["message_id"], &completed["content"]))
        .collect();
    assert_eq!(
        completed,
        [(ids[0], &json!("One.")), (ids[1], &json!("Two."))]
    );
    let run = data(&frames, "run.completed");
    assert_eq!(run[0]["message_id"], *ids[1]);
    // The gateway reported no usage, so the turn has none: a count of nothing would be read as a prompt of 0 tokens.
    assert_eq!(run[0]["usage"], Value::Null);
    let stored: Option<Value> = owner(&database)
        .await
        .query_one("SELECT usage FROM memory.turns", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, None);

    let history = history(&core, "alpha").await;
    let said = said(&history);
    assert_eq!(said[0].0, frames[0].data["message_id"]);
    assert_eq!(
        said[1..],
        [
            (ids[0].clone(), json!("assistant"), json!("One.")),
            (ids[1].clone(), json!("assistant"), json!("Two.")),
        ]
    );
}

#[tokio::test]
async fn a_second_agent_is_a_row() {
    let database = support::database("talk_second_agent");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Alpha here.".into()], None),
        Reply::Stream(vec!["Beta here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "Hello, Alpha.").await;

    database.lina_core(&[
        "agent",
        "set",
        "beta",
        "--model",
        "test-model",
        "--display-name",
        "Beta",
        "--specialty",
        "Reviews the plans.",
        "--persona",
        "Beta speaks plainly.",
    ]);
    let frames = post(&core, "beta", "Hello, Beta.").await;

    assert_eq!(frames[0].data["agent"], "beta");
    assert_eq!(
        data(&frames, "assistant.completed")[0]["content"],
        "Beta here."
    );
    let sent = &magpie.requests()[1].body["messages"];
    assert_eq!(sent.as_array().unwrap().len(), 2);
    let system = sent[0]["content"].as_str().unwrap();
    assert!(system.contains("You are Beta, a LINA agent.\nYour domain: Reviews the plans."));
    assert!(system.ends_with("\n\nBeta speaks plainly."));
    for part in ["Alpha", "Keeps the calendar.", "Alpha answers warmly."] {
        assert!(!system.contains(part), "{system:?} holds {part:?}");
    }
    let alpha = history(&core, "alpha").await;
    assert_ne!(alpha["session_id"], frames[0].data["session_id"]);
    let contents: Vec<Value> = said(&alpha).into_iter().map(|said| said.2).collect();
    assert_eq!(contents.len(), 2);
    assert_eq!(contents[1], "Alpha here.");
}

/// A new conversation's prompt is LINA's base texts, then who the agent is, then its persona, and it carries the rule
/// that a line of only [next] starts the next message (lina#1511). The calendar is a note of the turn's message.
#[tokio::test]
async fn a_new_conversation_starts_with_the_base_texts() {
    let database = support::database("talk_base_texts");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hi.".into()], None)]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Hello.").await;

    let requests = magpie.requests();
    let system = requests[0].body["messages"][0]["content"].as_str().unwrap();
    let rest = system
        .strip_prefix(&base())
        .unwrap_or_else(|| panic!("{:?} does not start with the base texts", opening(system)));
    assert_eq!(
        rest,
        "\n\nYou are Alpha, a LINA agent.\nYour domain: Keeps the calendar.\n\nAlpha answers warmly."
    );
    let said = text_of(&requests[0].body["messages"][1]);
    assert!(said.contains("\nThe next 14 days: "), "{said:?}");
    assert!(system.contains("[next]"), "{:?}", opening(system));
}

/// Two requests of one conversation send the same system message, so the prompt cache holds, and each turn's message
/// carries the calendar and the agent's setup as its notes (lina#1653).
#[tokio::test]
async fn two_requests_send_the_same_system_message_and_each_turn_notes_the_calendar_and_the_setup()
{
    let database = support::database("talk_same_day");
    alpha(&database);
    database.lina_core(&["person", "set", "--name", "Mira"]);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Hi.".into()], None),
        Reply::Stream(vec!["Again.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Hello.").await;
    post(&core, "alpha", "Hello again.").await;

    let requests = magpie.requests();
    let first = requests[0].body["messages"][0]["content"].as_str().unwrap();
    let second = requests[1].body["messages"][0]["content"].as_str().unwrap();
    assert_eq!(first, second);
    assert!(!first.contains("Today is "), "{:?}", opening(first));
    for (request, message) in [(&requests[0], 1), (&requests[1], 3)] {
        let said = text_of(&request.body["messages"][message]);
        let (calendar, _) = said.split_once("\n\n").unwrap();
        noted(calendar, request.body["reasoning_effort"].as_str().unwrap());
    }
}

/// The calendar and the setup line of a turn's notes.
fn noted(calendar: &str, effort: &str) {
    assert!(calendar.starts_with("Today is "), "{calendar:?}");
    assert!(calendar.contains(".\nThe next 14 days: "), "{calendar:?}");
    assert!(
        calendar.ends_with(&format!(
            "\nModel: test-model. Reasoning effort: {effort}. The person: Mira."
        )),
        "{calendar:?}"
    );
}

/// Magpie got `count` requests, each with the key and the agent's effort.
fn sent(magpie: &Magpie, count: usize, effort: &str) {
    let requests = magpie.requests();
    assert_eq!(requests.len(), count);
    for request in &requests {
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
        assert_eq!(request.body["reasoning_effort"], effort);
    }
}

/// Every model request of a turn names its conversation to the gateway, a retried call among them, and the next
/// turn of the conversation names the same one (lina#276).
#[tokio::test]
async fn each_request_names_the_conversation_to_the_gateway() {
    let database = support::database("talk_session_header");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Busy(0),
        Reply::Stream(vec!["Here.".into()], None),
        Reply::Stream(vec!["Still here.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let first = post(&core, "alpha", "Hello.").await;
    let second = post(&core, "alpha", "And now?").await;

    assert_eq!(turns(&database).await, ["complete", "complete"]);
    let conversation = &first[0].data["session_id"];
    assert_eq!(second[0].data["session_id"], *conversation);
    let requests = magpie.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        assert_eq!(request.headers["session-id"], *conversation);
        assert_eq!(request.headers.get("x-session-id"), None);
    }
}

/// A turn whose first call fails with `first` completes on the second.
async fn completes_after(name: &str, first: Reply) {
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![first, Reply::Stream(vec!["Here.".into()], None)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    let events = events(&frames);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    assert_eq!(turns(&database).await, ["complete"]);
    sent(&magpie, 2, "medium");
}

#[tokio::test]
async fn a_busy_magpie_is_called_again() {
    completes_after(
        "talk_retry_busy",
        Reply::Status(
            503,
            json!({"error": {"message": "magpie is busy"}}).to_string(),
        ),
    )
    .await;
}

#[tokio::test]
async fn a_stream_cut_before_any_text_is_called_again() {
    completes_after("talk_retry_cut", Reply::Cut).await;
}

#[tokio::test]
async fn three_refusals_fail_the_turn() {
    let database = support::database("talk_retry_spent");
    database.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--reasoning-effort",
        "high",
    ]);
    let magpie = Magpie::start(vec![Reply::Busy(0), Reply::Busy(0), Reply::Busy(0)]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Hello.").await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(turns(&database).await, ["failed"]);
    sent(&magpie, 3, "high");
}
