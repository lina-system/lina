//! Compaction while a turn runs on the engine (lina#243): a turn whose tool rounds carry the session to three quarters
//! of the model's window, or whose request the gateway refuses as too long, is shortened by the core and goes on as
//! the one turn it is. The core ends the engine, replaces the session's lines and starts the engine again on them.

use std::mem;
use std::time::Instant;

use serde_json::{Value, json};
use tokio_postgres::Client;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, TOKEN};
use crate::support::{self, Database};

use super::engine_images::{images, url};
use super::{
    Frame, WAIT, alpha, data, events, frames, heard, held, history, hold, owner, post, read,
    read_within, said, send, stop, stored, talk, text_of, usage, whole,
};

/// A window whose compaction tail is 3,000 characters and whose trigger is 3,000 prompt tokens.
const WINDOW: i32 = 4_000;
const UNDER: u64 = 500;
const OVER: u64 = 3_500;
/// Only the oldest turn holds these words.
const OLDEST: &str = "plum dumpling";
const SUMMARY: &str = "The person asked the agent to remember a snack, and it agreed.";
const BLOCK: &str = "## Earlier in this conversation";
/// How the system prompt of the core's own summary request starts.
const SUMMARISING: &str = "You summarise one part of a conversation";
const TOO_LONG: &str =
    r#"{"error":{"code":"context_length_exceeded","message":"maximum context length exceeded"}}"#;
const THIRD: &str = "A third request.";

fn answer(text: &str, prompt_tokens: u64) -> Reply {
    Reply::Stream(vec![text.to_owned()], Some(usage(prompt_tokens, 3)))
}

/// The first turn's answer: OLDEST, then enough that the turn alone is larger than the tail.
fn oldest_answer() -> String {
    let words: Vec<String> = (1..700_u64)
        .map(|n| format!("w{:06x}", n * 2_654_435_761 % 0xff_ffff))
        .collect();
    format!("I will remember the {OLDEST}. {}", words.join(" "))
}

/// A tool round that reports a prompt over the trigger.
fn round_over_the_trigger() -> Reply {
    Reply::Asked(
        vec![(
            "call_search".to_owned(),
            "search".to_owned(),
            json!({"query": "zzqxvk"}),
        )],
        usage(OVER, 3),
    )
}

/// alpha with a window of [`WINDOW`] tokens, after two turns that the first two replies answer.
async fn two_turns(database: &Database, magpie: &Magpie) -> Core {
    alpha(database);
    owner(database)
        .await
        .execute(
            "UPDATE memory.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await
        .unwrap();
    let core = Core::start(database, magpie);
    for message in [
        format!("Please remember the {OLDEST}."),
        "A second request.".to_owned(),
    ] {
        completed(&post(&core, "alpha", &message).await);
    }
    core
}

fn completed(frames: &[Frame]) {
    let events = events(frames);
    assert_eq!(
        events[events.len() - 2..],
        ["run.completed", "done"],
        "{frames:?}"
    );
}

fn messages(request: &Request) -> &[Value] {
    request.body["messages"].as_array().unwrap()
}

/// The text of every message of a request after its system message, joined.
fn sent(request: &Request) -> String {
    messages(request)[1..]
        .iter()
        .filter(|message| !message["content"].is_null())
        .map(text_of)
        .collect::<Vec<_>>()
        .join("\n")
}

fn system(request: &Request) -> String {
    text_of(&messages(request)[0])
}

async fn stored_prompt(owner: &Client) -> String {
    owner
        .query_one("SELECT system_prompt FROM memory.conversations", &[])
        .await
        .unwrap()
        .get(0)
}

/// The request opens from the summary block and the second turn, without the oldest turn's words, and carries what
/// the person asked in the running turn once.
fn shortened(request: &Request, asked: &str) {
    let sent = sent(request);
    for carried in [BLOCK, SUMMARY, "A second request.", "Second answer."] {
        assert!(
            sent.contains(carried),
            "the request lacks {carried:?}:\n{sent}"
        );
    }
    assert!(
        !sent.contains(OLDEST),
        "the oldest turn is sent raw:\n{sent}"
    );
    assert_eq!(sent.matches(asked).count(), 1, "{sent}");
}

/// The session's stored lines are one chain: each entry's parent is the entry before it, so no line of the engine
/// the core ended came after the lines were replaced. Returns how many summary entries they hold.
async fn one_chain(owner: &Client) -> usize {
    let lines: Vec<Value> = owner
        .query("SELECT line FROM memory.session_lines ORDER BY seq", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| serde_json::from_str(row.get(0)).unwrap())
        .collect();
    let mut last = Value::Null;
    let mut ids = Vec::new();
    for entry in lines.iter().filter(|entry| entry.get("parentId").is_some()) {
        assert_eq!(entry["parentId"], last, "{entry} does not follow {last}");
        last = entry["id"].clone();
        assert!(!ids.contains(&last), "the id {last} comes twice");
        ids.push(last.clone());
    }
    lines
        .iter()
        .filter(|entry| entry["type"] == "compaction")
        .count()
}

/// Returns once the scripted model has received this many requests.
async fn requested(magpie: &Magpie, count: usize) {
    let deadline = Instant::now() + WAIT;
    while magpie.requests().len() < count {
        assert!(
            Instant::now() < deadline,
            "the model received {} of {count} requests",
            magpie.requests().len()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// The trigger at a turn's start reads the prompt of the newest earlier turn that stored usage. A reply that reported
/// no usage stores none (lina#369), so the turn after it still reads the last reported size and is shortened. Stored
/// as a prompt of 0 tokens, that reply would hide the size, and the conversation would go on at its full length.
#[tokio::test]
async fn a_reply_with_no_usage_does_not_hide_the_last_reported_prompt_from_the_trigger() {
    let database = support::database("talk_compact_no_usage");
    let magpie = Magpie::start(vec![
        // Over the trigger, but the one turn is inside the tail: the second turn finds nothing to shorten.
        answer("First answer.", OVER),
        // Larger than the tail, and the gateway reports no usage for it.
        Reply::Stream(vec![oldest_answer()], None),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        answer("Third answer.", UNDER),
    ]);
    alpha(&database);
    let owner = owner(&database).await;
    owner
        .execute(
            "UPDATE memory.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await
        .unwrap();
    let core = Core::start(&database, &magpie);
    completed(&post(&core, "alpha", "A first request.").await);
    completed(&post(&core, "alpha", &format!("Please remember the {OLDEST}.")).await);
    assert_eq!(magpie.requests().len(), 2, "the second turn was shortened");

    completed(&post(&core, "alpha", THIRD).await);

    let sent = magpie.requests();
    let [_, _, refine, after] = &sent[..] else {
        panic!("{} requests: the third turn was not shortened", sent.len());
    };
    assert!(
        system(refine).starts_with(SUMMARISING),
        "{}",
        system(refine)
    );
    let third = self::sent(after);
    assert!(third.contains(BLOCK) && third.contains(SUMMARY), "{third}");
}

/// The trigger is read between tool rounds, and the turn that crosses it stays one turn: one row, one stream, one
/// reply, and no request of the engine's own reaches the model.
#[tokio::test]
async fn a_turn_that_crosses_the_trigger_between_tool_rounds_is_shortened_and_goes_on() {
    let database = support::database("talk_compact_round");
    let magpie = Magpie::start(vec![
        answer(&oldest_answer(), UNDER),
        answer("Second answer.", UNDER),
        round_over_the_trigger(),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        answer("I looked.", UNDER),
    ]);
    let core = two_turns(&database, &magpie).await;
    let owner = owner(&database).await;

    let frames = post(&core, "alpha", THIRD).await;

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "tool.started",
            "tool.completed",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let asked = &frames[1].data["user_message"]["content"];
    let sent = magpie.requests();
    let [_, _, before, refine, after] = &sent[..] else {
        panic!("{} requests", sent.len());
    };
    assert!(
        system(refine).starts_with(SUMMARISING),
        "{}",
        system(refine)
    );
    assert!(!self::sent(before).contains(BLOCK), "{}", before.body);
    shortened(after, THIRD);
    // The prompt is the stored one, byte for byte: the engine added no summary request and no prompt of its own.
    let prompt = stored_prompt(&owner).await;
    assert_eq!(system(after), prompt);
    assert_eq!(system(before), system(&sent[1]));
    // The running turn is carried as the engine held it: what the person said with its notes, the call, the result.
    let [.., said_now, call, result] = messages(after) else {
        panic!("{}", after.body);
    };
    assert!(
        heard(said_now, asked).starts_with("Today is "),
        "the turn's notes are lost: {said_now}"
    );
    assert_eq!(call["tool_calls"][0]["id"], "call_search");
    assert_eq!(result["tool_call_id"], "call_search");

    let (turns, rows) = stored(&database).await;
    assert_eq!(turns, ["complete", "complete", "complete"]);
    assert_eq!(
        rows.iter()
            .filter(|(role, content, ..)| role == "assistant" && content == "I looked.")
            .count(),
        1,
        "{rows:?}"
    );
    let reply = data(&frames, "assistant.completed")[0];
    let history = history(&core, "alpha").await;
    assert_eq!(
        said(&history).last().unwrap(),
        &(
            reply["message_id"].clone(),
            json!("assistant"),
            json!("I looked.")
        )
    );
    assert_eq!(one_chain(&owner).await, 1);
}

/// A request refused as too long is sent once more after a compaction that changed the row.
#[tokio::test]
async fn a_too_long_refusal_is_shortened_and_the_request_sent_once_more() {
    let database = support::database("talk_compact_refused");
    let magpie = Magpie::start(vec![
        answer(&oldest_answer(), UNDER),
        answer("Second answer.", UNDER),
        Reply::Status(400, TOO_LONG.to_owned()),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        answer("Third answer.", UNDER),
    ]);
    let core = two_turns(&database, &magpie).await;
    let owner = owner(&database).await;

    let frames = post(&core, "alpha", THIRD).await;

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
    let sent = magpie.requests();
    let [_, _, refused, refine, again] = &sent[..] else {
        panic!("{} requests", sent.len());
    };
    assert!(
        system(refine).starts_with(SUMMARISING),
        "{}",
        system(refine)
    );
    assert!(!self::sent(refused).contains(BLOCK), "{}", refused.body);
    shortened(again, THIRD);
    assert_eq!(system(again), stored_prompt(&owner).await);
    let last = messages(again).last().unwrap();
    heard(last, &frames[1].data["user_message"]["content"]);
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
    assert_eq!(one_chain(&owner).await, 1);
}

/// A request refused again after it was shortened fails the turn with the gateway's message: nothing is left to
/// shorten, and it is not sent a third time.
#[tokio::test]
async fn a_request_refused_again_after_it_was_shortened_fails_the_turn() {
    let database = support::database("talk_compact_refused_twice");
    let magpie = Magpie::start(vec![
        answer(&oldest_answer(), UNDER),
        answer("Second answer.", UNDER),
        Reply::Status(400, TOO_LONG.to_owned()),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        Reply::Status(400, TOO_LONG.to_owned()),
    ]);
    let core = two_turns(&database, &magpie).await;

    let frames = post(&core, "alpha", THIRD).await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(data(&frames, "error")[0]["cause"], "refused");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 5, "the request went out a third time");
    shortened(&sent[4], THIRD);
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "failed"]
    );
}

/// With nothing older to summarise, a request refused as too long fails the turn: it is not sent again and the
/// conversation's row keeps no block, no cut and no mark.
#[tokio::test]
async fn a_too_long_refusal_with_nothing_to_shorten_fails_the_turn_and_changes_nothing() {
    let database = support::database("talk_compact_stuck");
    alpha(&database);
    let owner = owner(&database).await;
    owner
        .execute(
            "UPDATE memory.agents SET context_window = $1 WHERE agent_id = 'alpha'",
            &[&WINDOW],
        )
        .await
        .unwrap();
    let magpie = Magpie::start(vec![Reply::Status(400, TOO_LONG.to_owned())]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "A first request.").await;

    assert_eq!(
        events(&frames),
        ["talk.started", "run.started", "error", "done"]
    );
    assert_eq!(data(&frames, "error")[0]["cause"], "refused");
    let text: String = owner
        .query_one("SELECT error FROM memory.turns", &[])
        .await
        .unwrap()
        .get(0);
    assert!(text.contains("maximum context length exceeded"), "{text}");
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(stored(&database).await.0, ["failed"]);
    let row = owner
        .query_one(
            "SELECT summary, after_turn, stale FROM memory.conversations",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            row.get::<_, Option<String>>(0),
            row.get::<_, Option<i64>>(1),
            row.get::<_, bool>(2)
        ),
        (None, None, false)
    );
}

/// A message the person sends after the engine was started again steers the same turn.
#[tokio::test]
async fn a_steer_after_the_turn_was_shortened_joins_it() {
    let database = support::database("talk_compact_steer");
    let (release, gate) = std::sync::mpsc::channel();
    let magpie = Magpie::start(vec![
        answer(&oldest_answer(), UNDER),
        answer("Second answer.", UNDER),
        round_over_the_trigger(),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        Reply::Gated(vec!["Working on it.".to_owned()], gate),
        answer("Steered.", UNDER),
    ]);
    let core = two_turns(&database, &magpie).await;
    let mut first = send(&core, "alpha", THIRD).await;
    let mut body = String::new();
    requested(&magpie, 5).await;

    let steered = post(&core, "alpha", "Use the blue folder.").await;
    release.send(()).unwrap();
    read(&mut first, &mut body, None).await;
    let first = frames(&body);

    assert_eq!(events(&steered), ["talk.started", "done"], "{steered:?}");
    assert_eq!(steered[0].data["delivery"], "steered");
    completed(&first);
    assert_eq!(data(&first, "run.completed").len(), 1);
    let answers: Vec<&Value> = data(&first, "assistant.completed")
        .iter()
        .map(|message| &message["content"])
        .collect();
    assert_eq!(answers, ["Working on it.", "Steered."]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 6);
    shortened(&sent[5], THIRD);
    assert!(
        text_of(messages(&sent[5]).last().unwrap()).ends_with("Use the blue folder."),
        "{}",
        sent[5].body
    );
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
    assert_eq!(one_chain(&owner(&database).await).await, 1);
}

/// A stop that comes while the core reads the lines of a refused request ends the turn as interrupted within 5 s, while
/// the place still waits: the person asked for the stop. The test holds the conversation's row, which the place locks,
/// until the turn ended.
#[tokio::test]
async fn a_stop_while_a_refused_request_is_shortened_ends_the_turn_as_interrupted() {
    let database = support::database("talk_compact_refused_stop");
    alpha(&database);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let magpie = Magpie::answering(move |_| {
        let _ = gate.recv();
        Reply::Status(400, TOO_LONG.to_owned())
    });
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "A first request.").await;
    let mut body = String::new();
    requested(&magpie, 1).await;
    let owner = owner(&database).await;
    // A lock that the lines' own rows pass and the place's lock waits on.
    owner
        .batch_execute("BEGIN; SELECT 1 FROM memory.conversations FOR NO KEY UPDATE")
        .await
        .unwrap();
    release.send(()).unwrap();
    let watcher = super::owner(&database).await;
    let deadline = Instant::now() + WAIT;
    while !watcher
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_locks JOIN pg_stat_activity USING (pid)
                WHERE NOT granted AND datname = current_database())",
            &[],
        )
        .await
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(
            Instant::now() < deadline,
            "the place never waited on the row"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    assert!(
        stop(&core, "alpha", Some(TOKEN))
            .await
            .status()
            .is_success()
    );
    read_within(
        &mut first,
        &mut body,
        None,
        std::time::Duration::from_secs(5),
    )
    .await;
    owner.batch_execute("COMMIT").await.unwrap();

    let first = frames(&body);
    assert_eq!(
        events(&first),
        ["talk.started", "run.started", "run.cancelled", "done"]
    );
    assert_eq!(magpie.requests().len(), 1);
    assert_eq!(stored(&database).await.0, ["interrupted"]);
}

/// A steer the first engine never took in is said again to the one started in its place. The store holds back the
/// row of the round's result, so the core has not yet read that the engine stands still when the steer comes: the
/// engine, which stands before its next request by then, drops it.
#[tokio::test]
async fn a_steer_the_held_engine_dropped_reaches_the_next_one_once() {
    const STEER: &str = "Use the blue folder.";
    let database = support::database("talk_compact_steer_dropped");
    let mut chats = 0;
    let magpie = Magpie::answering(move |request| {
        if system(request).starts_with(SUMMARISING) {
            return Reply::Stream(vec![SUMMARY.to_owned()], None);
        }
        chats += 1;
        match chats {
            1 => answer(&oldest_answer(), UNDER),
            2 => answer("Second answer.", UNDER),
            3 => round_over_the_trigger(),
            _ if sent(request).ends_with(STEER) => answer("Steered.", UNDER),
            _ => answer("Working on it.", UNDER),
        }
    });
    let core = two_turns(&database, &magpie).await;
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'tool'").await;
    let mut first = send(&core, "alpha", THIRD).await;
    let mut body = String::new();
    held(&owner).await;
    // The engine wrote the result's line before it stopped in front of the next request, a few milliseconds on.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let steered = post(&core, "alpha", STEER).await;
    owner
        .batch_execute("SELECT pg_advisory_unlock(1089)")
        .await
        .unwrap();
    read(&mut first, &mut body, None).await;
    let first = frames(&body);

    assert_eq!(steered[0].data["delivery"], "steered");
    completed(&first);
    let answers: Vec<&Value> = data(&first, "assistant.completed")
        .iter()
        .map(|message| &message["content"])
        .collect();
    assert_eq!(answers.last(), Some(&&json!("Steered.")), "{answers:?}");
    let requests = magpie.requests();
    let last = requests.last().unwrap();
    shortened(last, THIRD);
    let said_steer = messages(last)
        .iter()
        .filter(|message| message["role"] == "user" && text_of(message).ends_with(STEER))
        .count();
    assert_eq!(said_steer, 1, "{}", last.body);
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
    assert_eq!(one_chain(&owner).await, 1);
}

/// A stop after the engine was started again ends the same turn as interrupted.
#[tokio::test]
async fn a_stop_after_the_turn_was_shortened_ends_it_as_interrupted() {
    let database = support::database("talk_compact_stop");
    let magpie = Magpie::start(vec![
        answer(&oldest_answer(), UNDER),
        answer("Second answer.", UNDER),
        round_over_the_trigger(),
        Reply::Stream(vec![SUMMARY.to_owned()], None),
        Reply::Hold(vec!["Working".to_owned()]),
    ]);
    let core = two_turns(&database, &magpie).await;
    let mut first = send(&core, "alpha", THIRD).await;
    let mut body = String::new();
    read(&mut first, &mut body, Some("event: assistant.delta")).await;

    assert!(
        stop(&core, "alpha", Some(TOKEN))
            .await
            .status()
            .is_success()
    );
    read(&mut first, &mut body, None).await;

    let first = frames(&body);
    let events = events(&first);
    assert_eq!(
        events[events.len() - 2..],
        ["run.cancelled", "done"],
        "{first:?}"
    );
    assert_eq!(magpie.requests().len(), 5);
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "interrupted"]
    );
}

/// A model that refused the turn's image is not sent it again by the engine that goes on with the turn (lina#248). No
/// call has completed by then, so the core has not yet marked the model, and the new engine's `open` says it takes
/// images.
#[tokio::test]
async fn a_turn_shortened_after_its_image_was_refused_goes_on_without_the_image() {
    let database = support::database("talk_compact_image_refused");
    let mut chats = 0;
    let mut searched = false;
    let magpie = Magpie::answering(move |request| {
        if system(request).starts_with(SUMMARISING) {
            return Reply::Stream(vec![SUMMARY.to_owned()], None);
        }
        chats += 1;
        match chats {
            1 => answer(&oldest_answer(), UNDER),
            2 => answer("Second answer.", UNDER),
            _ if !images(messages(request)).is_empty() => Reply::Status(
                400,
                json!({"error": {"message": "image input is not supported"}}).to_string(),
            ),
            _ if !mem::replace(&mut searched, true) => round_over_the_trigger(),
            _ => answer("I looked.", UNDER),
        }
    });
    let core = two_turns(&database, &magpie).await;

    let response = talk(&core, "alpha", json!({"message": THIRD, "images": [url()]})).await;
    let turn = frames(&whole(response).await);

    completed(&turn);
    let requests = magpie.requests();
    let chats: Vec<&Request> = requests
        .iter()
        .filter(|request| !system(request).starts_with(SUMMARISING))
        .collect();
    let [_, _, refused, round, after] = &chats[..] else {
        panic!("{} chat requests", chats.len());
    };
    assert_eq!(images(messages(refused)), [url()]);
    assert!(images(messages(round)).is_empty(), "{}", round.body);
    assert!(sent(after).contains(BLOCK), "{}", after.body);
    assert!(images(messages(after)).is_empty(), "{}", after.body);
    assert_eq!(
        stored(&database).await.0,
        ["complete", "complete", "complete"]
    );
}

/// A steer the held engine dropped is said to the next one with its image (lina#248).
#[tokio::test]
async fn a_steer_with_an_image_the_held_engine_dropped_reaches_the_next_one_with_it() {
    const STEER: &str = "Use the blue folder.";
    let database = support::database("talk_compact_steer_image");
    let mut chats = 0;
    let magpie = Magpie::answering(move |request| {
        if system(request).starts_with(SUMMARISING) {
            return Reply::Stream(vec![SUMMARY.to_owned()], None);
        }
        chats += 1;
        match chats {
            1 => answer(&oldest_answer(), UNDER),
            2 => answer("Second answer.", UNDER),
            3 => round_over_the_trigger(),
            _ if request.body["messages"].to_string().contains(STEER) => answer("Steered.", UNDER),
            _ => answer("Working on it.", UNDER),
        }
    });
    let core = two_turns(&database, &magpie).await;
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'tool'").await;
    let mut first = send(&core, "alpha", THIRD).await;
    let mut body = String::new();
    held(&owner).await;
    // The engine wrote the result's line before it stopped in front of the next request, a few milliseconds on.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let steer = talk(&core, "alpha", json!({"message": STEER, "images": [url()]})).await;
    let steered = frames(&whole(steer).await);
    owner
        .batch_execute("SELECT pg_advisory_unlock(1089)")
        .await
        .unwrap();
    read(&mut first, &mut body, None).await;

    assert_eq!(steered[0].data["delivery"], "steered");
    completed(&frames(&body));
    let requests = magpie.requests();
    let last = requests.last().unwrap();
    let said_steer = messages(last)
        .iter()
        .filter(|message| message["role"] == "user" && message.to_string().contains(STEER))
        .count();
    assert_eq!(said_steer, 1, "{}", last.body);
    assert_eq!(images(messages(last)), [url()], "{}", last.body);
    assert_eq!(one_chain(&owner).await, 1);
}
