//! What a stop or a kill of the core ends and keeps on the core's own loop, where a turn on the engine does not do the
//! same yet. Each test names the issue that brings its behaviour to the engine; tests/talk/stop.rs holds, on the
//! engine, what a turn there does today.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use crate::support::Database;
use serde_json::{Value, json};

use super::{
    alpha, data, events, frames, gone, history, log, pid, post, probing, read, results, runs, send,
    states, stop, stored, turns,
};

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

/// lina#253: a reload shows the reply of a running turn.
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

/// A call of the probe tool that logs to `log` and holds.
fn probe(id: &str, log: &Path, writes: bool) -> (String, String, Value) {
    (
        id.to_owned(),
        "probe".to_owned(),
        json!({"log": log, "writes": writes, "hold": true}),
    )
}

/// lina#348: the `outcome_unknown` row of a cut call, by which a call sent again is answered from the store. On the
/// engine the commands end and the next request carries each cut call (engine_talk's
/// stop::a_stop_ends_the_running_commands_and_the_next_request_says_they_were_cut), and a cut call of a host tool is
/// `unknown` (call_records::a_call_cut_off_by_a_stop_or_a_dead_core_is_unknown_and_has_one_result).
#[tokio::test]
async fn a_stop_ends_running_tools_and_keeps_only_a_call_with_an_effect() {
    cut_off_calls("talk_stop_tools", false).await;
}

/// lina#348: the `outcome_unknown` row a crash leaves, by which a call sent again is answered from the store. On the
/// engine the commands end and the next request carries each cut call (engine_talk's
/// stop::a_kill_ends_the_running_commands_and_the_next_request_says_their_outcome_is_unknown), and a cut call of a
/// host tool is `unknown` (call_records::a_call_cut_off_by_a_stop_or_a_dead_core_is_unknown_and_has_one_result).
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
            probe("call_effect", &effect, true),
            probe("call_read", &reads, false),
        ]),
        Reply::Calls(vec![probe("call_effect", &effect, true)]),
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
    let arguments = probe("call_effect", &effect, true).2.to_string();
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

/// lina#286: the stop ends the turn within STOPPED_WITHIN.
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
