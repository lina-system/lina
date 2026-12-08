//! The stop path, and what a stop or a kill of the core ends and keeps, on a turn on the engine. What the core's own
//! loop does beyond this is held there, in tests/talk/not_on_engine_stop.rs, each test with its issue.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{
    Frame, WAIT, alpha, data, events, frames, gone, heard, history, log, pid, post, read, requests,
    results, runs, send, stop, stored, talk, text_of, turns,
};

#[tokio::test]
async fn a_stop_ends_the_running_turn_and_every_turn_that_waits() {
    let database = support::database("talk_stop_stream");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("an answer")).await;
    // A message sent "after this" waits for the running turn; one sent plainly would steer it.
    let waiting = json!({"message": "Second.", "after_this": true});
    let mut second = talk(&core, "alpha", waiting).await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    assert_eq!(
        events(&first),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "run.cancelled",
            "done"
        ]
    );
    assert_eq!(events(&second), ["talk.started", "run.cancelled", "done"]);
    assert_eq!(second[0].data["delivery"], "queued");
    assert_eq!(
        data(&first, "run.cancelled")[0]["message_id"],
        data(&first, "message.started")[0]["message"]["id"]
    );
    assert_eq!(
        data(&second, "run.cancelled")[0]["message_id"],
        second[0].data["message_id"]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted", "interrupted"]);
    let roles: Vec<&str> = messages.iter().map(|message| message.0.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "user"]);
    assert_eq!(messages[1].1, streamed(&first));
    assert_eq!(messages[1].1, "Half of an answer");

    let third = post(&core, "alpha", "Third.").await;

    assert_eq!(
        data(&third, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    // What the stop cut reaches the next turn as the history shows it: the answer the person read, and the message
    // of the turn that waited (lina#282).
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "user", "user"]);
    heard(&sent[1][1], &json!(messages[0].1));
    assert_eq!(text_of(&sent[1][2]), "Half of an answer");
    assert_eq!(text_of(&sent[1][3]), messages[2].1);
    heard(
        sent[1].last().unwrap(),
        &third[1].data["user_message"]["content"],
    );
}

/// What the deltas of a stream said, in order.
fn streamed(frames: &[Frame]) -> String {
    data(frames, "assistant.delta")
        .iter()
        .map(|delta| delta["delta"].as_str().unwrap())
        .collect()
}

/// The owner's message and its turn's state, then the message the agent said after it, as the history gives them.
fn last_turn(history: &Value) -> (Value, Value) {
    let messages = history["messages"].as_array().unwrap();
    let owner = messages
        .iter()
        .rposition(|message| message["role"] == "user")
        .unwrap();
    (
        json!([messages[owner]["content"], messages[owner]["state"]]),
        messages.get(owner + 1).map_or(Value::Null, |reply| {
            json!([reply["id"], reply["role"], reply["content"]])
        }),
    )
}

#[tokio::test]
async fn a_reload_after_a_stop_shows_the_turn_interrupted_and_its_partial_reply() {
    let database = support::database("talk_stop_history");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Hold(vec![
        "stop01 ".into(),
        "stop02 ".into(),
        "stop03".into(),
    ])]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Count.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("stop03")).await;
    let content = stored(&database).await.1[0].1.clone();
    let (owner, reply) = last_turn(&history(&core, "alpha").await);
    assert_eq!(owner, json!([content, "running"]));
    assert_eq!(reply, Value::Null);

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    let id = &data(&frames, "message.started")[0]["message"]["id"];
    assert_eq!(data(&frames, "run.cancelled")[0]["message_id"], *id);
    for _ in 0..2 {
        let seen = history(&core, "alpha").await;
        let (owner, reply) = last_turn(&seen);
        assert_eq!(owner, json!([content, "interrupted"]));
        assert_eq!(reply, json!([id, "assistant", "stop01 stop02 stop03"]));
        assert!(seen["reply"].is_null());
    }
}

/// A stop without the token, or with a wrong one, is refused.
async fn refused(core: &Core) {
    for token in [None, Some("wrong-token")] {
        let response = stop(core, "alpha", token).await;
        assert_eq!(response.status(), 401);
        assert_eq!(
            response.json::<Value>().await.unwrap(),
            json!({"error": {"code": "unauthorized", "message": "the session token is missing or wrong"}})
        );
    }
}

#[tokio::test]
async fn the_stop_path_takes_the_token_and_changes_nothing_when_no_turn_runs() {
    let database = support::database("talk_stop_idle");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![Reply::Gated(vec!["An answer.".into()], gate)]);
    let core = Core::start(&database, &magpie);
    refused(&core).await;
    let mut running = send(&core, "alpha", "Hello.").await;
    let mut body = String::new();
    read(&mut running, &mut body, Some("event: assistant.delta")).await;
    refused(&core).await;
    release.send(()).unwrap();
    read(&mut running, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    let before = history(&core, "alpha").await;

    // beta never talked; it is not even an agent.
    for agent in ["alpha", "beta"] {
        assert_eq!(stop(&core, agent, Some(TOKEN)).await.status(), 204);
    }

    assert_eq!(turns(&database).await, ["complete"]);
    assert_eq!(history(&core, "alpha").await, before);
}

/// A `bash` call that says in `log` that it ran, and ends.
fn ran(id: &str, log: &Path) -> (String, String, Value) {
    let command = format!("echo run >> '{}'; echo ok", log.display());
    (
        id.to_owned(),
        "bash".to_owned(),
        json!({"command": command}),
    )
}

/// A `bash` call that says in `log` that it ran and under which pid, and then does not end.
fn holds(id: &str, log: &Path) -> (String, String, Value) {
    let command = format!(
        "echo run >> '{0}'; echo \"pid $$\" >> '{0}'; exec sleep 300",
        log.display()
    );
    (
        id.to_owned(),
        "bash".to_owned(),
        json!({"command": command}),
    )
}

/// A turn whose command has its result stored ends while its final answer streams, by a kill of the core or by a
/// stop: the call and its result stay, the next request carries them, and the command ran once.
async fn a_stored_result_stays(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![ran("call_run", &log)]),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The final answer streams once the round's results are stored.
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let core = if kill {
        // Drop kills the core with SIGKILL.
        drop(core);
        Core::start(&database, &magpie)
    } else {
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        read(&mut first, &mut body, None).await;
        let first = frames(&body);
        assert_eq!(
            events(&first),
            [
                "talk.started",
                "run.started",
                "tool.started",
                "tool.completed",
                "message.started",
                "assistant.delta",
                "run.cancelled",
                "done"
            ]
        );
        assert_eq!(
            data(&first, "run.cancelled")[0]["message_id"],
            data(&first, "message.started")[0]["message"]["id"]
        );
        assert_eq!(turns(&database).await, ["interrupted"]);
        core
    };

    let second = post(&core, "alpha", "Second.").await;

    let events = events(&second);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    assert_eq!(stored(&database).await.0, ["interrupted", "complete"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 3);
    // The request whose answer was cut: the owner's message, the call and its result.
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool"]);
    assert_eq!(sent[1][2]["tool_calls"][0]["id"], "call_run");
    assert_eq!(sent[1][3]["tool_call_id"], "call_run");
    // The engine adds how long a command took when that is over a second.
    let printed = sent[1][3]["content"].as_str().unwrap();
    assert_eq!(printed.lines().next(), Some("ok"), "{printed}");
    assert!(printed == "ok\n" || printed.contains("[took "), "{printed}");
    assert_eq!(sent[2][..sent[1].len()], sent[1]);
    heard(
        sent[2].last().unwrap(),
        &second[1].data["user_message"]["content"],
    );
    if kill {
        // A kill leaves the core no time to keep what the cut answer said.
        assert_eq!(sent[2].len(), sent[1].len() + 1);
    } else {
        // The answer the stop cut, as the person read it (lina#282).
        assert_eq!(sent[2].len(), sent[1].len() + 2);
        assert_eq!(sent[2][sent[1].len()]["role"], "assistant");
        assert_eq!(text_of(&sent[2][sent[1].len()]), "Half of an answer");
    }
    assert_eq!(runs(&log), 1);
}

#[tokio::test]
async fn a_tool_result_stored_before_a_kill_stays_and_the_tool_ran_once() {
    a_stored_result_stays("talk_kill_after_result", true).await;
}

#[tokio::test]
async fn a_stop_after_a_stored_tool_result_keeps_the_call_and_its_result() {
    a_stored_result_stays("talk_stop_after_result", false).await;
}

#[tokio::test]
async fn a_stop_ends_the_running_commands_and_the_next_request_says_they_were_cut() {
    cut_off_calls("talk_stop_tools", false).await;
}

#[tokio::test]
async fn a_kill_ends_the_running_commands_and_the_next_request_says_their_outcome_is_unknown() {
    cut_off_calls("talk_kill_tools", true).await;
}

/// A turn ends while two commands run, by a stop or by a kill of the core and the next start: both processes end, the
/// turn is interrupted, and the next request carries each call with a result that says it was cut off; neither ran
/// twice.
async fn cut_off_calls(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let (one, other) = (log(&format!("{name}_one")), log(&format!("{name}_other")));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![holds("call_one", &one), holds("call_other", &other)]),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The engine starts a command without waiting for the core to store the answer that calls it. The frame of the
    // second call says both calls are stored, so a kill after it finds them.
    read(&mut first, &mut body, Some(r#""call_id":"call_other""#)).await;
    let pids = [pid(&one).await, pid(&other).await];

    let core = if kill {
        // Drop kills the core with SIGKILL.
        drop(core);
        Core::start(&database, &magpie)
    } else {
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        read(&mut first, &mut body, None).await;
        assert_eq!(
            events(&frames(&body)),
            [
                "talk.started",
                "run.started",
                "tool.started",
                "tool.started",
                "tool.failed",
                "tool.failed",
                "run.cancelled",
                "done"
            ]
        );
        core
    };
    for pid in &pids {
        gone(pid).await;
    }
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    let rows: Vec<(&str, Option<i32>, Option<&str>)> = messages
        .iter()
        .map(|(role, _, calls, call)| (role.as_str(), *calls, call.as_deref()))
        .collect();
    // A stop has the engine close each call; a kill leaves it no time to, and the next start closes them.
    let closed: &[(&str, Option<i32>, Option<&str>)] = if kill {
        &[]
    } else {
        &[
            ("tool", None, Some("call_one")),
            ("tool", None, Some("call_other")),
        ]
    };
    assert_eq!(
        rows[..2],
        [("user", None, None), ("assistant", Some(2), None)]
    );
    assert_eq!(rows[2..], *closed);

    let second = post(&core, "alpha", "Second.").await;

    assert_eq!(
        events(&second),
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
    assert_eq!(stored(&database).await.0, ["interrupted", "complete"]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let cut = results(&sent[1].body);
    let ids: Vec<&str> = cut.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call_one", "call_other"]);
    let told = if kill {
        "outcome is unknown"
    } else {
        "[cancelled]"
    };
    for (_, result) in &cut {
        assert!(result.contains(told), "{result}");
    }
    heard(
        sent[1].body["messages"].as_array().unwrap().last().unwrap(),
        &second[1].data["user_message"]["content"],
    );
    assert_eq!((runs(&one), runs(&other)), (1, 1));
}

/// The text of a reply many times larger than the socket buffers between the core and a reader that reads none of it.
const UNREAD: usize = 16 << 20;

#[tokio::test]
async fn a_stop_ends_the_turn_while_its_reader_reads_nothing() {
    let database = support::database("talk_stop_stalled_reader");
    alpha(&database);
    let chunk = "x".repeat(32 << 10);
    let chunks = UNREAD / chunk.len();
    let magpie = Magpie::start(vec![Reply::Hold(vec![chunk; chunks])]);
    let core = Core::start(&database, &magpie);
    let mut unread = send(&core, "alpha", "Say a lot.").await;
    // magpie sent the whole reply, so the core has streamed far more of it than the sockets to the reader hold.
    let deadline = Instant::now() + Duration::from_secs(30);
    while magpie.written() == 0 {
        assert!(
            Instant::now() < deadline,
            "magpie never sent the whole reply"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // No bound tighter than the harness's own: on the engine the time a stop takes grows with the answer sent so
    // far (lina#286).
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    tokio::time::timeout(WAIT, async {
        while turns(&database).await != ["interrupted"] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the stop did not end the turn");

    let mut body = String::new();
    read(&mut unread, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
}

/// A stop sent while `@url` is still being fetched ends the turn before the model is called. The page answers
/// only after the stop, so the stop is in flight during the fetch and the stored message still holds the page.
#[tokio::test]
async fn a_stop_sent_while_a_url_is_fetched_ends_the_turn_before_the_model() {
    let database = support::database("talk_stop_during_fetch");
    alpha(&database);
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(socket.try_clone().unwrap());
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 2 {
            line.clear();
        }
        accepted_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        let body = "fetched-during-stop-1435";
        write!(
            socket,
            "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Should not run.".into()], None)]);
    let core = Core::start(&database, &magpie);
    let agents = core.agents.clone();
    let message = format!("Summarize @url:http://{address}/page.txt.");
    let posted = tokio::spawn(async move {
        let response = super::client()
            .post(format!("{agents}/alpha/talk"))
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"message": message}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        super::whole(response).await
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    while accepted_rx.try_recv().is_err() {
        assert!(Instant::now() < deadline, "the fetch never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    release_tx.send(()).unwrap();

    let stream = frames(&posted.await.unwrap());
    assert_eq!(events(&stream), ["talk.started", "run.cancelled", "done"]);
    assert_eq!(
        data(&stream, "run.cancelled")[0]["message_id"],
        stream[0].data["message_id"]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    assert_eq!(messages[0].0, "user");
    assert!(
        messages[0].1.contains("fetched-during-stop-1435"),
        "{:?}",
        messages[0].1
    );
    assert!(magpie.requests().is_empty());
}

/// A message sent to steer a turn that the stop then cut, before the engine took it in, reaches the next turn as the
/// history shows it (lina#282, lina#251).
#[tokio::test]
async fn a_steer_the_stop_cut_reaches_the_next_turn() {
    let database = support::database("talk_stop_steer");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("an answer")).await;
    let mut second = talk(&core, "alpha", json!({"message": "Wait, one more thing."})).await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let third = post(&core, "alpha", "Third.").await;

    let (_, messages) = stored(&database).await;
    let steering = &messages
        .iter()
        .find(|message| message.0 == "user" && message.1.ends_with("Wait, one more thing."))
        .expect("the steer is stored")
        .1;
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1]
            .iter()
            .any(|message| message["role"] == "user" && text_of(message) == *steering),
        "{:?}",
        sent[1]
    );
    heard(
        sent[1].last().unwrap(),
        &third[1].data["user_message"]["content"],
    );
}
