//! The engine's `bash` in a turn (lina#1094, lina#1421, lina#117): a command the danger rules ask about is a card and
//! runs only in the turn after the person's yes, a stop and the core's end end the command with all it started, and the
//! command never sees the credentials of the core.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, KEY, TOKEN};
use crate::support::{self, Database};
use serde_json::{Value, json};

use super::write_file::CARD;
use super::{
    alpha, api, client, events, frames, gone, in_scratch, owner, post, read, read_within, results,
    scratch, send, stop, stored, text_of,
};

/// The model's reply that calls bash once with this command.
fn calls(id: &str, command: &str) -> Reply {
    Reply::Calls(vec![(
        id.into(),
        "bash".into(),
        json!({"command": command}),
    )])
}

fn answers() -> Reply {
    Reply::Stream(vec!["Done.".into()], None)
}

/// The text of the result of the call `id` in the last request to the model.
fn result(magpie: &Magpie, id: &str) -> String {
    let sent = magpie.requests();
    let messages = sent.last().unwrap().body["messages"]
        .as_array()
        .unwrap()
        .clone();
    messages
        .iter()
        .rfind(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .map(text_of)
        .unwrap_or_else(|| panic!("no result for {id}"))
}

/// What a command printed, without the note of its run time the engine adds after a command that took a while.
fn printed(result: &str) -> &str {
    result
        .rsplit_once("\n\n[took ")
        .filter(|(_, note)| note.ends_with("s]") && !note.contains('\n'))
        .map_or(result, |(printed, _)| printed)
}

/// The person's open to-dos: each card of a call that waits for their yes.
pub(super) async fn cards(core: &Core) -> Vec<Value> {
    let items: Value = client()
        .get(format!("{}/work/items?on_person=true", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    items["items"].as_array().unwrap().clone()
}

/// Answers the card with `option`, which queues a turn that carries the answer.
pub(super) async fn answer(core: &Core, card: &Value, option: &str) {
    let answered = client()
        .post(format!(
            "{}/work/items/{}/answer",
            api(core),
            card["id"].as_str().unwrap()
        ))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"option": option}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
}

/// The states of the turns in order, once `count` of them have ended: a turn the answer queued counts once it ran.
pub(super) async fn ended(database: &Database, count: usize) -> Vec<String> {
    let deadline = Instant::now() + super::WAIT;
    loop {
        let (turns, _) = stored(database).await;
        if turns.len() >= count
            && turns
                .iter()
                .all(|state| ["complete", "failed", "interrupted"].contains(&state.as_str()))
        {
            return turns;
        }
        assert!(Instant::now() < deadline, "turns: {turns:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The pid a command wrote to the file `name` of its scratch folder, once its line is whole.
async fn pid(home: &Path, name: &str) -> String {
    let deadline = Instant::now() + super::WAIT;
    loop {
        if let Some(pid) = in_scratch(home, name)
            .and_then(|file| fs::read_to_string(file).ok())
            .and_then(|text| text.strip_suffix('\n').map(str::to_owned))
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {name}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The model calls bash to make a folder, log a line and open the folder to every user, which the danger rules ask
/// about: the turn ends with one card and nothing ran. The person answers it with `decision`, and in the turn the answer
/// starts the model calls the same command again. Whether the folder is there, the log, and the requests the model was
/// sent.
async fn decided(name: &str, decision: &str) -> (bool, String, Vec<Request>) {
    let database = support::database(name);
    alpha(&database);
    let command = r#"mkdir -p "$TMPDIR/doomed" && echo ran >> "$TMPDIR/log" && chmod 777 "$TMPDIR/doomed" && echo opened"#;
    let magpie = Magpie::start(vec![
        calls("call_rm", command),
        answers(),
        calls("call_rm", command),
        answers(),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Clean up.").await;

    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert!(!events.contains("approval.request"), "{events}");
    assert!(!in_scratch(&core.home, "log").is_some_and(|log| log.exists()));
    let cards = cards(&core).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(cards[0]["title"], "world/other-writable permissions");
    answer(&core, &cards[0], decision).await;
    assert_eq!(ended(&database, 2).await, ["complete", "complete"]);
    (
        in_scratch(&core.home, "doomed").is_some_and(|doomed| doomed.is_dir()),
        in_scratch(&core.home, "log")
            .and_then(|log| fs::read_to_string(log).ok())
            .unwrap_or_default(),
        magpie.requests(),
    )
}

#[tokio::test]
async fn a_dangerous_command_runs_only_once_the_person_approves_it() {
    let (made, log, sent) = decided("terminal_approve", "approve").await;

    assert!(made);
    assert_eq!(log, "ran\n");
    assert_eq!(sent.len(), 4);
    assert_eq!(results(&sent[1].body).pop().unwrap().1, CARD);
    assert_eq!(
        printed(&results(&sent[3].body).pop().unwrap().1),
        "opened\n"
    );
}

#[tokio::test]
async fn a_rejected_dangerous_command_never_runs_and_the_model_reads_why() {
    let (made, log, sent) = decided("terminal_reject", "reject").await;

    assert!(!made);
    assert_eq!(log, "");
    assert_eq!(sent.len(), 4);
    let heard = sent[2].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| message["role"] == "user")
        .map(text_of)
        .unwrap();
    assert!(
        heard.contains("My answer to \"world/other-writable permissions\": reject"),
        "{heard}"
    );
    // A refusal grants nothing: the same command asks again.
    assert_eq!(results(&sent[3].body).pop().unwrap().1, CARD);
}

/// Forks a child that stays in the command's group and one that starts its own session; each writes its pid to a
/// file of the folder named first, and all of them sleep.
const SPAWN: &str = r#"import os, sys, time
for name, session in (("child", False), ("setsid", True)):
    if os.fork() == 0:
        if session:
            os.setsid()
        with open(os.path.join(sys.argv[1], name), "w") as pid:
            pid.write("%d\n" % os.getpid())
        time.sleep(300)
        os._exit(0)
time.sleep(300)
"#;

#[tokio::test]
async fn a_stop_ends_the_command_its_group_and_a_child_that_left_it() {
    let name = "terminal_stop";
    let database = support::database(name);
    alpha(&database);
    let spawn = scratch(name).join("spawn.py");
    fs::write(&spawn, SPAWN).unwrap();
    let command = format!(
        r#"echo $$ > "$TMPDIR/shell"; python3 '{}' "$TMPDIR""#,
        spawn.display()
    );
    let magpie = Magpie::start(vec![calls("call_spawn", &command)]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Start them.").await;
    let mut pids = Vec::new();
    for file in ["shell", "child", "setsid"] {
        pids.push(pid(&core.home, file).await);
    }

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    let mut body = String::new();
    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
    assert_eq!(stored(&database).await.0, ["interrupted"]);
    for pid in &pids {
        gone(pid).await;
    }
}

#[tokio::test]
async fn a_command_never_sees_the_credentials_of_the_core() {
    let name = "terminal_credentials";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![calls("call_env", "env"), answers()]);
    let core = Core::start(&database, &magpie);

    let body = send(&core, "alpha", "Show the environment.")
        .await
        .text()
        .await
        .unwrap();

    frames(&body);
    let output = result(&magpie, "call_env");
    assert!(
        output.contains("PATH="),
        "the command printed no environment"
    );
    let rows: Vec<String> = owner(&database)
        .await
        .query("SELECT row_to_json(m)::text FROM memory.messages m", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let logged = core.stderr().join("\n");
    let dsn = database.app_dsn();
    for (place, text) in [
        ("the result", output.as_str()),
        ("the stream", body.as_str()),
        ("the store", &rows.join("\n")),
        ("the core's stderr", logged.as_str()),
    ] {
        for secret in [KEY, TOKEN, dsn.as_str(), "password=app"] {
            // A fixed message, so a failure does not print the secret it found.
            assert!(!text.contains(secret), "{place} shows a credential");
        }
    }
}

#[tokio::test]
async fn a_child_a_finished_command_left_in_the_background_ends_with_the_call() {
    let name = "terminal_background";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls("call_bg", "sleep 300 > /dev/null 2>&1 & echo $!"),
        answers(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Leave one behind.").await;

    let output = result(&magpie, "call_bg");
    let pid = printed(&output).strip_suffix('\n').unwrap();
    assert!(pid.parse::<u32>().is_ok(), "{output}");
    gone(pid).await;
}

/// Kills the process it holds when dropped, so a failed test leaves it not running.
struct Stop(Option<Child>);

impl Drop for Stop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// The engine runs a turn in a process of its own, which ends with the core that started it, and the command with it.
/// No row holds the command's process group: the engine ends its commands (docs/core/engine.md).
#[tokio::test]
async fn a_crash_ends_the_command_and_the_child_it_left_running() {
    let name = "terminal_crash";
    let database = support::database(name);
    alpha(&database);
    let command = r#"echo $$ > "$TMPDIR/shell"; sleep 300 > /dev/null 2>&1 & echo $! > "$TMPDIR/child"; sleep 300"#;
    let magpie = Magpie::start(vec![calls("call_run", command), answers()]);
    let core = Core::start(&database, &magpie);
    let stream = send(&core, "alpha", "Start it.").await;
    let shell = pid(&core.home, "shell").await;
    let child = pid(&core.home, "child").await;
    let other = Stop(Some(Command::new("sleep").arg("300").spawn().unwrap()));
    let other_pid = other.0.as_ref().unwrap().id();

    // Drop kills the core with SIGKILL, which does not run its shutdown.
    drop(core);
    drop(stream);
    let _core = Core::start(&database, &magpie);

    gone(&shell).await;
    gone(&child).await;
    assert!(running(other_pid), "a process the core did not start ended");
    drop(other);
    let (turns, _) = stored(&database).await;
    assert_eq!(turns, ["interrupted"]);
}

/// A read that waits on a turn that does not end fails the test within its limit, and its failure names the last
/// frame, here the running command (lina#1449).
#[tokio::test]
async fn a_read_stalled_on_a_running_command_fails_within_its_limit_and_names_it() {
    let name = "talk_terminal_unanswered";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![calls("call_sleep", "sleep 300"), answers()]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Wait.").await;
    let mut body = String::new();
    read(&mut stream, &mut body, Some("event: tool.started\n")).await;
    let limit = Duration::from_secs(5);
    let started = Instant::now();

    let failure = tokio::spawn(async move {
        read_within(&mut stream, &mut body, None, limit).await;
    })
    .await
    .unwrap_err()
    .into_panic();

    assert!(started.elapsed() < limit * 2, "{:?}", started.elapsed());
    let message = failure.downcast_ref::<String>().unwrap();
    assert!(
        message.contains("the end of the stream")
            && message.contains("event: tool.started")
            && message.contains("sleep 300"),
        "{message}"
    );
}
