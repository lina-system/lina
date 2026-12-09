//! The stop path, and what a stop or a kill of the core ends and keeps, on a turn on the engine.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use crate::support::Database;
use serde_json::{Value, json};

use super::engine_images::{images, url};
use super::{
    Frame, WAIT, alpha, client, data, events, frames, gone, heard, held, history, hold, owner, pid,
    post, read, requests, results, runs, send, states, stop, stored, talk, text_of, turns, workdir,
    written,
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

/// A `bash` call that says in `log`, a file in its scratch folder, that it ran, and ends.
fn ran(id: &str, log: &str) -> (String, String, Value) {
    let command = format!(r#"echo run >> "$TMPDIR/{log}"; echo ok"#);
    (
        id.to_owned(),
        "bash".to_owned(),
        json!({"command": command}),
    )
}

/// A `bash` call that says in `log`, a file in its scratch folder, that it ran and under which pid, and then does not
/// end.
fn holds(id: &str, log: &str) -> (String, String, Value) {
    let command =
        format!(r#"echo run >> "$TMPDIR/{log}"; echo "pid $$" >> "$TMPDIR/{log}"; exec sleep 300"#);
    (
        id.to_owned(),
        "bash".to_owned(),
        json!({"command": command}),
    )
}

/// A turn whose host tool call and command have their results stored ends while its final answer streams, by a kill
/// of the core or by a stop: the calls and their results stay, the next request carries them, the command ran once,
/// and the host tool's call keeps its `done` row.
async fn a_stored_result_stays(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_list".into(), "work_list".into(), json!({}))]),
        Reply::Calls(vec![ran("call_run", "log")]),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The final answer streams once the round's results are stored.
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let log = written(&core.home, "log").await;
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
    assert_eq!(sent.len(), 4);
    // The request whose answer was cut: the owner's message, then each call and its result.
    let roles: Vec<&str> = sent[2][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool", "assistant", "tool"]);
    assert_eq!(sent[2][2]["tool_calls"][0]["id"], "call_list");
    assert_eq!(sent[2][3]["tool_call_id"], "call_list");
    assert_eq!(sent[2][4]["tool_calls"][0]["id"], "call_run");
    assert_eq!(sent[2][5]["tool_call_id"], "call_run");
    // The engine adds how long a command took when that is over a second.
    let printed = sent[2][5]["content"].as_str().unwrap();
    assert_eq!(printed.lines().next(), Some("ok"), "{printed}");
    assert!(printed == "ok\n" || printed.contains("[took "), "{printed}");
    assert_eq!(sent[3][..sent[2].len()], sent[2]);
    heard(
        sent[3].last().unwrap(),
        &second[1].data["user_message"]["content"],
    );
    if kill {
        // A kill leaves the core no time to keep what the cut answer said.
        assert_eq!(sent[3].len(), sent[2].len() + 1);
    } else {
        // The answer the stop cut, as the person read it (lina#282).
        assert_eq!(sent[3].len(), sent[2].len() + 2);
        assert_eq!(sent[3][sent[2].len()]["role"], "assistant");
        assert_eq!(text_of(&sent[3][sent[2].len()]), "Half of an answer");
    }
    assert_eq!(runs(&log), 1);
    // Only a host tool's call has a row; the engine's own command has none (docs/core/engine.md).
    assert_eq!(
        states(&database).await,
        [("call_list".into(), "done".into())]
    );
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
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![holds("call_one", "one"), holds("call_other", "other")]),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The engine starts a command without waiting for the core to store the answer that calls it. The frame of the
    // second call says both calls are stored, so a kill after it finds them.
    read(&mut first, &mut body, Some(r#""call_id":"call_other""#)).await;
    let (one, other) = (
        written(&core.home, "one").await,
        written(&core.home, "other").await,
    );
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
    // The cut-off calls ran in the engine: the session's lines are their only record, with no row to mark unknown.
    assert_eq!(states(&database).await, []);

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
    let mut second = talk(
        &core,
        "alpha",
        json!({"message": "Wait, one more thing.", "images": [url()]}),
    )
    .await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let third = post(&core, "alpha", "Third.").await;

    let (_, messages) = stored(&database).await;
    // A message with an image is stored with a line in its place, which the request carries as the image itself.
    let steering = messages
        .iter()
        .find(|message| message.0 == "user" && message.1.contains("Wait, one more thing."))
        .expect("the steer is stored")
        .1
        .strip_suffix("\n[image]")
        .expect("the steer is stored with its image");
    let words = |message: &Value| -> String {
        message["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect()
    };
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1]
            .iter()
            .any(|message| message["role"] == "user" && words(message) == steering),
        "{:?}",
        sent[1]
    );
    assert_eq!(images(&sent[1]), [url()], "the steer's image goes with it");
    heard(
        sent[1].last().unwrap(),
        &third[1].data["user_message"]["content"],
    );
}

/// A stop that ends a new conversation's first turn before its engine kept a line leaves the person's message in the
/// next turn's request (lina#282).
#[tokio::test]
async fn a_stop_before_a_new_conversation_has_a_line_leaves_its_message_in_the_next_request() {
    let database = support::database("talk_stop_unlined");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["A whole answer.".into()], None)]);
    let core = Core::start(&database, &magpie);
    // The turn's setup stores a note of this skill, and that insert waits on an advisory lock this test holds.
    let skill = core.home.join("skills").join("notes");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\nname: notes\ndescription: The notes skill.\n---\n# notes\n",
    )
    .unwrap();
    let owner = owner(&database).await;
    hold(&owner, "NEW.native ? 'skills'").await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&owner).await;

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    let mut body = String::new();
    read(&mut first, &mut body, None).await;
    owner
        .batch_execute("DROP TRIGGER hold ON memory.messages; SELECT pg_advisory_unlock(1089);")
        .await
        .unwrap();
    let second = post(&core, "alpha", "Second.").await;

    assert_eq!(
        data(&second, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 1);
    let said: Vec<String> = sent[0][1..]
        .iter()
        .filter(|message| message["role"] == "user")
        .map(text_of)
        .collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].ends_with("First."), "{said:?}");
    assert!(said[1].ends_with("Second."), "{said:?}");
}

/// A stop ends its turn within this, however long the stall it meets lasts.
const STOPPED_WITHIN: Duration = Duration::from_secs(5);

/// Posts a stop, and waits for the store to show the turn interrupted; both within STOPPED_WITHIN.
async fn stopped_within(core: &Core, database: &Database) {
    tokio::time::timeout(STOPPED_WITHIN, async {
        assert_eq!(stop(core, "alpha", Some(TOKEN)).await.status(), 204);
        while turns(database).await != ["interrupted"] {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the stop did not end the turn within STOPPED_WITHIN");
}

/// lina#281.
#[tokio::test]
async fn a_stop_ends_the_turn_while_its_results_wait_to_be_stored() {
    let database = support::database("talk_stop_storing");
    alpha(&database);
    let workdir = workdir(&database, "talk_stop_storing");
    for name in ["a", "b"] {
        fs::write(
            workdir.join(format!("{name}.txt")),
            format!("file {name}\n"),
        )
        .unwrap();
    }
    let read_call = |id: &str, file: &str| {
        let path = workdir.join(file);
        (
            id.to_owned(),
            "read".to_owned(),
            json!({"path": path.to_str().unwrap()}),
        )
    };
    // The engine asks the model again as soon as the results are out: that call waits until the stop.
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read_call("call_a", "a.txt"),
            read_call("call_b", "b.txt"),
        ]),
        Reply::Hold(vec!["Waiting.".into()]),
        Reply::Stream(vec!["Next answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the second tool row waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_call_id = 'call_b'").await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&owner).await;
    // A stop before that call would leave the held reply to the next turn.
    tokio::time::timeout(WAIT, async {
        while magpie.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the engine did not ask the model again");

    stopped_within(&core, &database).await;

    let mut body = String::new();
    tokio::time::timeout(STOPPED_WITHIN, read(&mut first, &mut body, None))
        .await
        .expect("the stream did not end within STOPPED_WITHIN");
    let first = frames(&body);
    let events_of_first = events(&first);
    assert_eq!(
        events_of_first[events_of_first.len() - 2..],
        ["run.cancelled", "done"]
    );
    // The stop cancelled the insert that waited on the lock, with its connection; the trigger goes.
    owner
        .batch_execute("DROP TRIGGER hold ON memory.messages; SELECT pg_advisory_unlock(1089);")
        .await
        .unwrap();
    let second = post(&core, "alpha", "Second.").await;

    let events = events(&second);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    // The result whose insert the stop cancelled is not stored.
    let (_, messages) = stored(&database).await;
    assert!(
        messages.iter().all(|message| !message.1.contains("file b")),
        "{messages:?}"
    );
    // Nothing of the row that was never stored reaches the next request.
    let sent = magpie.requests();
    let last = &sent.last().unwrap().body;
    let answered = results(last);
    assert!(
        answered.iter().all(|(_, text)| !text.contains("file b")),
        "{answered:?}"
    );
    heard(
        last["messages"].as_array().unwrap().last().unwrap(),
        &second[1].data["user_message"]["content"],
    );
}

/// lina#281.
#[tokio::test]
async fn a_stop_ends_the_turn_while_its_answer_waits_to_be_stored() {
    let database = support::database("talk_stop_answering");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["A first answer.".into()], None),
        Reply::Stream(vec!["A second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the answer waits on an advisory lock this test holds.
    let owner = owner(&database).await;
    hold(&owner, "NEW.role = 'assistant'").await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&owner).await;

    stopped_within(&core, &database).await;

    // The lock is still held, and the stream ends all the same.
    let mut body = String::new();
    tokio::time::timeout(STOPPED_WITHIN, read(&mut first, &mut body, None))
        .await
        .expect("the stream did not end within STOPPED_WITHIN");
    let first = frames(&body);
    let first_events = events(&first);
    assert_eq!(
        first_events[first_events.len() - 2..],
        ["run.cancelled", "done"]
    );
    owner
        .batch_execute("DROP TRIGGER hold ON memory.messages; SELECT pg_advisory_unlock(1089);")
        .await
        .unwrap();
    let second = post(&core, "alpha", "Second.").await;

    assert_eq!(
        data(&second, "assistant.completed")[0]["content"],
        "A second answer."
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted", "complete"]);
    // The answer the store never took is not kept, and the next request does not carry it.
    let roles: Vec<&str> = messages.iter().map(|message| message.0.as_str()).collect();
    assert_eq!(roles, ["user", "user", "assistant"]);
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "user"]);
}

/// A client disconnecting right after sending a talk request never leaves a committed turn stuck in `queued`.
#[tokio::test]
async fn a_client_disconnect_during_admission_does_not_leave_a_queued_turn_stranded() {
    let database = support::database("talk_disconnect_admit");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["First.".into()], None),
        Reply::Stream(vec!["Second.".into()], None),
        Reply::Stream(vec!["Third.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let url = format!("{}/alpha/talk", core.agents);

    for delay in [Duration::from_millis(1), Duration::from_millis(10)] {
        let request = client()
            .post(&url)
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"message": "Run even if I leave.", "after_this": true}))
            .send();
        tokio::pin!(request);
        let _ = tokio::time::timeout(delay, &mut request).await;
    }

    tokio::time::timeout(WAIT, async {
        while turns(&database)
            .await
            .iter()
            .any(|state| state == "queued" || state == "running")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("no turn stays queued or running after client disconnect");

    let next = post(&core, "alpha", "Next.").await;
    assert_eq!(events(&next).last(), Some(&"done"));
    assert!(
        turns(&database)
            .await
            .iter()
            .all(|state| state == "complete")
    );
}
