//! The stop path, and what a stop or a kill of the core ends and keeps.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::iter;
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use crate::support::Database;
use serde_json::{Value, json};

use super::{
    Frame, alpha, data, events, frames, gone, held, history, hold, log, owner, pid, post, read,
    results, send, states, stop, stored, turns, workdir,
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
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;
    let mut second = send(&core, "alpha", "Second.").await;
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

    let third = post(&core, "alpha", "Third.").await;

    assert_eq!(
        data(&third, "assistant.completed")[0]["content"],
        "A whole answer."
    );
    let carried: Vec<Value> = messages
        .iter()
        .map(|message| json!({"role": message.0, "content": message.1}))
        .chain(iter::once(third[1].data["user_message"].clone()))
        .collect();
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[1].body["messages"].as_array().unwrap()[1..], carried);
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
async fn a_reload_shows_a_running_turn_and_then_its_stop_and_partial_reply() {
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

    let seen = history(&core, "alpha").await;
    let (owner, reply) = last_turn(&seen);
    assert_eq!(owner, json!([content, "running"]));
    assert_eq!(reply, Value::Null);
    let draft = seen["reply"]
        .as_array()
        .expect("a running turn hands out its reply");
    assert_eq!(draft.len(), 1);
    assert_eq!(draft[0]["content"], "stop01 stop02 stop03");
    let draft_id = draft[0]["id"].clone();

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    let id = &data(&frames, "message.started")[0]["message"]["id"];
    assert_eq!(*id, draft_id);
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

/// A core that offers the probe tool beside the file tools.
pub(super) fn probing(database: &Database, magpie: &Magpie) -> Core {
    Core::start_with(database, magpie, &[("LINA_CORE_PROBE", "1")])
}

/// A call of the probe tool that logs to `log`.
fn probe(id: &str, log: &Path, writes: bool, hold: bool) -> (String, String, Value) {
    (
        id.to_owned(),
        "probe".to_owned(),
        json!({"log": log, "writes": writes, "hold": hold}),
    )
}

/// How often the probe ran with this log.
pub(super) fn runs(log: &Path) -> usize {
    fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter(|line| *line == "run")
        .count()
}

/// A turn whose probe call has its result stored ends while its final answer streams, by a kill of the core or by a
/// stop: the call and its result stay, the next request carries them, and the probe ran once.
async fn a_stored_result_stays(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let log = log(name);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![probe("call_probe", &log, true, false)]),
        Reply::Hold(vec!["Half of ".into(), "an answer".into()]),
        Reply::Stream(vec!["A whole answer.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let mut body = String::new();
    // The final answer streams once the round's results are stored.
    read(&mut first, &mut body, Some("event: assistant.delta")).await;
    let core = if kill {
        // Drop kills the core with SIGKILL.
        drop(core);
        probing(&database, &magpie)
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
    // A stop keeps what the cut answer said; a kill leaves the core no time to.
    let partial =
        (!kill).then(|| json!({"role": "assistant", "content": streamed(&frames(&body))}));

    let second = post(&core, "alpha", "Second.").await;

    let events = events(&second);
    assert_eq!(
        events[events.len() - 3..],
        ["assistant.completed", "run.completed", "done"]
    );
    assert_eq!(stored(&database).await.0, ["interrupted", "complete"]);
    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 3);
    // The request whose answer was cut: the owner's message, the call and its result.
    let roles: Vec<&str> = sent[1][1..]
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["user", "assistant", "tool"]);
    assert_eq!(sent[1][2]["tool_calls"][0]["id"], "call_probe");
    assert_eq!(
        sent[1][3],
        json!({"role": "tool", "tool_call_id": "call_probe", "content": r#"{"ran":true}"#})
    );
    let mut carried = sent[1].clone();
    carried.extend(partial);
    carried.push(second[1].data["user_message"].clone());
    assert_eq!(sent[2], carried);
    assert_eq!(runs(&log), 1);
    assert_eq!(
        states(&database).await,
        [("call_probe".into(), "done".into())]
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
async fn a_stop_ends_running_tools_and_keeps_only_a_call_with_an_effect() {
    cut_off_calls("talk_stop_tools", false).await;
}

#[tokio::test]
async fn a_kill_during_running_tools_keeps_only_a_call_with_an_effect() {
    cut_off_calls("talk_kill_tools", true).await;
}

/// A turn ends while a call with an effect and a call that only reads run, by a stop or by a kill of the core and the
/// next start: the call with an effect gets the outcome_unknown row, the next request carries it, and the probe that
/// the model sends again is answered from the store; neither probe runs twice.
async fn cut_off_calls(name: &str, kill: bool) {
    let database = support::database(name);
    alpha(&database);
    let (effect, reads) = (log(&format!("{name}_effect")), log(&format!("{name}_read")));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            probe("call_effect", &effect, true, true),
            probe("call_read", &reads, false, true),
        ]),
        Reply::Calls(vec![probe("call_effect", &effect, true, true)]),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = probing(&database, &magpie);
    let mut first = send(&core, "alpha", "First.").await;
    let pids = [pid(&effect).await, pid(&reads).await];

    let core = if kill {
        // Drop kills the core with SIGKILL, which leaves the probes' processes behind.
        drop(core);
        for pid in &pids {
            Command::new("kill").arg(pid).status().unwrap();
        }
        probing(&database, &magpie)
    } else {
        assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
        let mut body = String::new();
        read(&mut first, &mut body, None).await;
        assert_eq!(
            events(&frames(&body)),
            [
                "talk.started",
                "run.started",
                "tool.started",
                "tool.started",
                "run.cancelled",
                "done"
            ]
        );
        core
    };
    for pid in &pids {
        gone(pid).await;
    }
    assert_eq!(
        states(&database).await,
        [
            ("call_effect".into(), "unknown".into()),
            ("call_read".into(), "unknown".into())
        ]
    );
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
    let rows: Vec<(&str, Option<i32>, Option<&str>)> = messages
        .iter()
        .map(|(role, _, calls, call)| (role.as_str(), *calls, call.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("user", None, None),
            ("assistant", Some(2), None),
            ("tool", None, Some("call_effect"))
        ]
    );
    let unknown = &messages[2].1;
    let result: Value = serde_json::from_str(unknown).unwrap();
    assert_eq!(result["code"], "outcome_unknown");

    let second = post(&core, "alpha", "Second.").await;

    // The call sent again is answered from the store; it never starts.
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
    assert_eq!(sent.len(), 3);
    let arguments = probe("call_effect", &effect, true, true).2.to_string();
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_effect", "type": "function",
                "function": {"name": "probe", "arguments": arguments}}]}),
            json!({"role": "tool", "tool_call_id": "call_effect", "content": unknown}),
            second[1].data["user_message"].clone(),
        ]
    );
    let answered = ("call_effect".to_owned(), unknown.clone());
    assert_eq!(results(&sent[2].body), [answered.clone(), answered]);
    assert_eq!((runs(&effect), runs(&reads)), (1, 1));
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

    stopped_within(&core, &database).await;

    let mut body = String::new();
    read(&mut unread, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
}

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
    let read =
        |id: &str, path: &str| (id.to_owned(), "read_file".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_a", "a.txt"), read("call_b", "b.txt")]),
        Reply::Stream(vec!["Next answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the second tool row waits on an advisory lock this test holds, the first already inserted in the
    // same transaction.
    let owner = owner(&database).await;
    hold(&owner, "NEW.tool_call_id = 'call_b'").await;
    let _stream = send(&core, "alpha", "First.").await;
    held(&owner).await;

    stopped_within(&core, &database).await;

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
    let (_, messages) = stored(&database).await;
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            second[1].data["user_message"].clone(),
        ]
    );
}

#[tokio::test]
async fn a_stop_ends_the_turn_while_its_answer_waits_to_be_stored() {
    let database = support::database("talk_stop_answering");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["A first answer.".into()], None),
        Reply::Stream(vec!["A second answer.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    // The insert of the final answer waits on an advisory lock this test holds, the turn already marked complete in the
    // same transaction.
    let owner = owner(&database).await;
    hold(
        &owner,
        "NEW.role = 'assistant' AND (SELECT state FROM memory.turns WHERE turn_id = NEW.turn_id) = 'complete'",
    )
    .await;
    let mut first = send(&core, "alpha", "First.").await;
    held(&owner).await;

    stopped_within(&core, &database).await;

    // The lock is still held, and the stream ends all the same.
    let mut body = String::new();
    tokio::time::timeout(STOPPED_WITHIN, read(&mut first, &mut body, None))
        .await
        .expect("the stream did not end within STOPPED_WITHIN");
    let first = frames(&body);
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
    assert_eq!(
        data(&first, "run.cancelled")[0]["message_id"],
        data(&first, "message.started")[0]["message"]["id"]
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
    let roles: Vec<&str> = messages.iter().map(|message| message.0.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
    assert_eq!(messages[1].1, "A first answer.");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[1].body["messages"].as_array().unwrap()[1..],
        [
            json!({"role": "user", "content": messages[0].1}),
            json!({"role": "assistant", "content": "A first answer."}),
            second[1].data["user_message"].clone(),
        ]
    );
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
