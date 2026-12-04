//! The terminal tool (lina#1094, lina#1421): a command the guards ask about, a stop, the limit and the call's end that
//! end the command with all it started, its output cut to a head and a tail, the credentials it never sees, the shell a
//! conversation keeps, and the scratch folder it alone may write to.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, KEY, TOKEN};
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use super::{
    alpha, client, data, events, frames, gone, history, owner, post, read, read_within, results,
    send, states, stop, turns, workdir,
};

/// A fresh, empty folder of this test under the target's temporary directory.
fn scratch(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// A fresh LINA_HOME of this test with no MCP server, for a core whose scratch folders the test reads.
pub(super) fn home(name: &str) -> PathBuf {
    let home = scratch(&format!("{name}-home"));
    fs::write(home.join("mcp.json"), r#"{"mcpServers":{}}"#).unwrap();
    home
}

/// A core with its LINA_HOME at `home`.
pub(super) fn core_at(database: &support::Database, magpie: &Magpie, home: &Path) -> Core {
    Core::start_with(database, magpie, &[("LINA_HOME", home.to_str().unwrap())])
}

/// The file `name` in the scratch folder of the one conversation of the core at `home`, whether it exists or not.
pub(super) fn in_scratch(home: &Path, name: &str) -> Option<PathBuf> {
    let mut folders = fs::read_dir(home.join("scratch")).ok()?;
    Some(folders.next()?.unwrap().path().join(name))
}

/// The model's reply that calls terminal once with this command.
pub(super) fn calls(id: &str, command: &str) -> Reply {
    Reply::Calls(vec![(
        id.into(),
        "terminal".into(),
        json!({"command": command}),
    )])
}

pub(super) fn answers() -> Reply {
    Reply::Stream(vec!["Done.".into()], None)
}

/// The result of the call `id` in the last request to magpie, parsed.
pub(super) fn result(magpie: &Magpie, id: &str) -> Value {
    let sent = magpie.requests();
    let (_, content) = results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&content).unwrap()
}

/// The pid a command wrote to the file `name` of its scratch folder, once its line is whole.
async fn written(home: &Path, name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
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

/// The model calls terminal to log a line and remove a folder of its scratch folder, which the guards ask about, and
/// the person answers with `decision`. Whether the folder is still there, the log, and the result the model reads.
async fn decided(name: &str, decision: &str) -> (bool, String, Value) {
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let command = r#"mkdir -p "$TMPDIR/doomed" && echo ran >> "$TMPDIR/log" && rm -rf "$TMPDIR/doomed" && echo removed"#;
    let magpie = Magpie::start(vec![calls("call_rm", command), answers()]);
    let core = core_at(&database, &magpie, &home);
    let api = core.agents.strip_suffix("/agents").unwrap().to_owned();
    let mut stream = send(&core, "alpha", "Clean up.").await;
    let mut body = String::new();

    read(&mut stream, &mut body, Some("event: approval.request\n")).await;
    // Earlier frames already end in a blank line, so wait for the blank line that closes this frame.
    let at = body.rfind("event: approval.request\n").unwrap();
    let deadline = Instant::now() + super::WAIT;
    while !body[at..].contains("\n\n") {
        assert!(
            super::more(
                &mut stream,
                &mut body,
                deadline,
                "the approval.request frame"
            )
            .await,
            "the stream ended inside approval.request"
        );
    }
    let end = at + body[at..].find("\n\n").unwrap() + 2;
    let on_stream = data(&frames(&body[..end]), "approval.request")[0].clone();

    assert!(in_scratch(&home, "log").is_none_or(|log| !log.exists()));
    let listed: Value = client()
        .get(format!("{api}/approvals"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let approval = &listed["approvals"][0];
    assert_eq!(approval["target"], command);
    assert_eq!(approval["action_summary"], on_stream["action_summary"]);
    assert!(!approval["action_summary"].as_str().unwrap().is_empty());
    assert_eq!(on_stream["code"], "recursive_delete");
    assert_eq!(approval["code"], "recursive_delete");
    assert_eq!(on_stream["code"], approval["code"]);
    let id = approval["request_id"].as_str().unwrap();
    let answered = client()
        .post(format!("{api}/approvals/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"decision": decision, "content_version": approval["content_version"]}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);
    read(&mut stream, &mut body, None).await;
    let events = events(&frames(&body)).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    let past = history(&core, "alpha").await;
    let entry = past["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "approval")
        .unwrap();
    assert_eq!(entry["target"], approval["target"]);
    assert_eq!(entry["code"], approval["code"]);
    (
        in_scratch(&home, "doomed").is_some_and(|folder| folder.is_dir()),
        in_scratch(&home, "log")
            .and_then(|log| fs::read_to_string(log).ok())
            .unwrap_or_default(),
        result(&magpie, "call_rm"),
    )
}

#[tokio::test]
async fn a_dangerous_command_runs_only_once_the_person_approves_it() {
    let (kept, log, result) = decided("terminal_approve", "approve").await;

    assert!(!kept);
    assert_eq!(log, "ran\n");
    assert_eq!(result, json!({"output": "removed", "exit_code": 0}));
}

#[tokio::test]
async fn a_rejected_dangerous_command_never_runs_and_the_model_reads_why() {
    let (kept, log, result) = decided("terminal_reject", "reject").await;

    assert!(!kept);
    assert_eq!(log, "");
    let error = result["error"].as_str().unwrap();
    assert!(error.contains("rejected"), "{error}");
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
    let home = home(name);
    let magpie = Magpie::start(vec![calls("call_spawn", &command)]);
    let core = core_at(&database, &magpie, &home);
    let mut stream = send(&core, "alpha", "Start them.").await;
    let mut pids = Vec::new();
    for file in ["shell", "child", "setsid"] {
        pids.push(written(&home, file).await);
    }

    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);

    let mut body = String::new();
    read(&mut stream, &mut body, None).await;
    let frames = frames(&body);
    let events = events(&frames);
    assert_eq!(events[events.len() - 2..], ["run.cancelled", "done"]);
    assert_eq!(turns(&database).await, ["interrupted"]);
    for pid in &pids {
        gone(pid).await;
    }
}

async fn recorded(database: &support::Database, call: &str) -> Option<(i32, String)> {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let row = transaction
                .query_opt(
                    "SELECT process_group, group_started FROM memory.tool_calls
                     WHERE call_id = $1 AND process_group IS NOT NULL",
                    &[&call],
                )
                .await?;
            Ok(row.map(|row| (row.get(0), row.get(1))))
        })
        .await
        .unwrap()
}

async fn tool_row(database: &support::Database, call: &str) -> String {
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT content FROM memory.messages WHERE role = 'tool' AND tool_call_id = $1",
                    &[&call],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap()
}

fn running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

struct Stop(Option<Child>);

impl Drop for Stop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn a_crash_ends_the_command_and_the_child_it_left_running() {
    let name = "terminal_crash";
    let database = support::database(name);
    alpha(&database);
    let spawn = scratch(name).join("child.py");
    fs::write(
        &spawn,
        r#"import os, sys, time
if os.fork() == 0:
    with open(os.path.join(sys.argv[1], "child"), "w") as pid:
        pid.write("%d\n" % os.getpid())
    time.sleep(300)
    os._exit(0)
time.sleep(300)
"#,
    )
    .unwrap();
    let command = format!(
        r#"echo $$ > "$TMPDIR/shell"; python3 '{}' "$TMPDIR""#,
        spawn.display()
    );
    let home = home(name);
    let magpie = Magpie::start(vec![calls("call_spawn", &command)]);
    let core = core_at(&database, &magpie, &home);
    let stream = send(&core, "alpha", "Start them.").await;
    let shell = written(&home, "shell").await;
    let child = written(&home, "child").await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let (group, started) = loop {
        if let Some(recorded) = recorded(&database, "call_spawn").await {
            break recorded;
        }
        assert!(
            Instant::now() < deadline,
            "the call row has no process group"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(group.to_string(), shell);
    assert!(!started.is_empty());
    let other = Stop(Some(Command::new("sleep").arg("300").spawn().unwrap()));
    let other_pid = other.0.as_ref().unwrap().id();

    // Drop kills the core with SIGKILL, which does not run its shutdown. The child is still running:
    // on Linux only the shell is killed with the core.
    drop(core);
    drop(stream);
    assert!(
        running(child.parse().unwrap()),
        "the child ended with the core, before recovery"
    );
    let _core = core_at(&database, &magpie, &home);

    gone(&shell).await;
    gone(&child).await;
    assert!(
        running(other_pid),
        "recovery ended a process it did not start"
    );
    drop(other);
    assert_eq!(
        states(&database).await,
        [("call_spawn".into(), "unknown".into())]
    );
    let result: Value = serde_json::from_str(&tool_row(&database, "call_spawn").await).unwrap();
    assert_eq!(result["code"], "outcome_unknown");
}

#[tokio::test]
async fn a_command_past_the_limit_is_ended_and_the_model_reads_what_it_printed() {
    let name = "terminal_limit";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls("call_sleep", "echo $$; exec sleep 30"),
        answers(),
    ]);
    let core = Core::start_with_args(&database, &magpie, &["--tool-limit", "2"]);
    let began = Instant::now();

    let frames = post(&core, "alpha", "Wait a while.").await;

    assert!(began.elapsed() < Duration::from_secs(20));
    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    let result = result(&magpie, "call_sleep");
    let pid = result["output"].as_str().unwrap();
    assert!(pid.parse::<u32>().is_ok(), "{pid}");
    let error = result["error"].as_str().unwrap();
    for named in ["Timed out", "goal session", "worker"] {
        assert!(error.contains(named), "{error}");
    }
    gone(pid).await;
}

#[tokio::test]
async fn a_large_output_is_cut_to_its_head_and_its_tail() {
    let name = "terminal_large";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![calls("call_seq", "seq 1 20000"), answers()]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Count.").await;

    let printed: String = (1..=20_000).map(|n| format!("{n}\n")).collect();
    let notice = format!(
        "\n\n... [OUTPUT TRUNCATED - {} bytes omitted out of {} total] ...\n\n",
        printed.len() - 50_000,
        printed.len()
    );
    let cut = format!(
        "{}{notice}{}",
        &printed[..20_000],
        printed[printed.len() - 30_000..].trim_end()
    );
    let result = result(&magpie, "call_seq");
    assert_eq!(result["output"], cut);
    assert_eq!(result["exit_code"], 0);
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
    let output = result(&magpie, "call_env")["output"]
        .as_str()
        .unwrap()
        .to_owned();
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
async fn the_folder_and_exported_variables_carry_to_the_next_command() {
    let name = "terminal_carry";
    let database = support::database(name);
    alpha(&database);
    let sub = workdir(&database, name).join("sub");
    fs::create_dir_all(&sub).unwrap();
    let magpie = Magpie::start(vec![
        // A PATH without bash carries too, and the next command still starts.
        calls("call_cd", "cd sub && export LINA_CARRY=yes PATH=/nowhere"),
        answers(),
        calls("call_pwd", "pwd -P; echo $LINA_CARRY $PATH"),
        answers(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Go to sub.").await;
    post(&core, "alpha", "Where are we?").await;

    let sub = fs::canonicalize(&sub).unwrap();
    assert_eq!(
        result(&magpie, "call_pwd"),
        json!({"output": format!("{}\nyes /nowhere", sub.display()), "exit_code": 0})
    );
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

    let result = result(&magpie, "call_bg");
    assert_eq!(result["exit_code"], 0);
    gone(result["output"].as_str().unwrap()).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn on_linux_a_command_reads_anywhere_but_writes_only_in_its_scratch_folder() {
    let name = "terminal_scratch";
    let database = support::database(name);
    alpha(&database);
    let outside = scratch(name);
    fs::write(outside.join("seen"), "read as before\n").unwrap();
    let command = format!(
        r#"cat '{0}/seen'; echo inside > "$TMPDIR/note"; cat "$TMPDIR/note"; echo outside > '{0}/escaped'"#,
        outside.display()
    );
    let magpie = Magpie::start(vec![calls("call_write", &command), answers()]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Write a note.").await;

    let result = result(&magpie, "call_write");
    let output = result["output"].as_str().unwrap();
    assert!(output.starts_with("read as before\ninside\n"), "{output}");
    assert!(!outside.join("escaped").exists());
    let error = result["error"].as_str().unwrap();
    assert!(error.contains("hand it to a goal"), "{error}");
}

#[tokio::test]
async fn the_core_shutting_down_ends_a_running_command_and_its_child() {
    let name = "terminal_shutdown";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let command = r#"echo $$ > "$TMPDIR/shell"; sleep 300 > /dev/null 2>&1 & echo $! > "$TMPDIR/child"; sleep 300"#;
    let magpie = Magpie::start(vec![calls("call_run", command)]);
    let mut core = core_at(&database, &magpie, &home);
    let _stream = send(&core, "alpha", "Start it.").await;
    let shell = written(&home, "shell").await;
    let child = written(&home, "child").await;

    core.terminate();

    gone(&shell).await;
    gone(&child).await;
}

/// A read that waits on an approval nobody gives fails the test within its limit, and its failure names the open
/// approval with the command of its call (lina#1449).
#[tokio::test]
async fn a_read_stalled_on_an_unanswered_approval_fails_within_its_limit_and_names_it() {
    let name = "talk_terminal_unanswered";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        calls(
            "call_rm",
            r#"mkdir -p "$TMPDIR/kept" && rm -rf "$TMPDIR/kept""#,
        ),
        answers(),
    ]);
    let core = core_at(&database, &magpie, &home(name));
    let mut stream = send(&core, "alpha", "Clean up.").await;
    let limit = Duration::from_secs(5);
    let started = Instant::now();

    let failure = tokio::spawn(async move {
        read_within(&mut stream, &mut String::new(), None, limit).await;
    })
    .await
    .unwrap_err()
    .into_panic();

    assert!(started.elapsed() < limit * 2, "{:?}", started.elapsed());
    let message = failure.downcast_ref::<String>().unwrap();
    assert!(
        message.contains("the end of the stream")
            && message.contains("event: approval.request")
            && message.contains("rm -rf"),
        "{message}"
    );
}
