//! The terminal tool (lina#1094): a command the guards ask about, a stop and the limit that end the command with all it
//! started, its output cut to a head and a tail, the credentials it never sees, and the shell a conversation keeps.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{self, Core, KEY, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::stop::{gone, stop};
use super::{alpha, client, events, frames, owner, post, read, results, send, turns, workdir};

/// A fresh, empty folder of this test under the target's temporary directory.
fn scratch(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

/// The model's reply that calls terminal once with this command.
fn calls(id: &str, command: &str) -> Reply {
    Reply::Calls(vec![(
        id.into(),
        "terminal".into(),
        json!({"command": command}),
    )])
}

fn answers() -> Reply {
    Reply::Stream(vec!["Done.".into()], None)
}

/// The result of the call `id` in the last request to magpie, parsed.
fn result(magpie: &Magpie, id: &str) -> Value {
    let sent = magpie.requests();
    let (_, content) = results(&sent.last().unwrap().body)
        .into_iter()
        .rfind(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&content).unwrap()
}

/// The pid a command wrote to this file, once its line is whole.
async fn written(file: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(pid) = fs::read_to_string(file)
            .ok()
            .and_then(|text| text.strip_suffix('\n').map(str::to_owned))
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no pid in {}", file.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The model calls terminal to log a line and remove a folder, which the guards ask about, and the person answers
/// with `decision`. Whether the folder is still there, the log, and the result the model reads.
async fn decided(name: &str, decision: &str) -> (bool, String, Value) {
    let database = support::database(name);
    alpha(&database);
    let scratch = scratch(name);
    let (folder, log) = (scratch.join("doomed"), scratch.join("log"));
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("file"), "kept until approved\n").unwrap();
    fs::write(&log, "").unwrap();
    let command = format!(
        "echo ran >> '{}' && rm -rf '{}' && echo removed",
        log.display(),
        folder.display()
    );
    let magpie = Magpie::start(vec![calls("call_rm", &command), answers()]);
    let core = Core::start(&database, &magpie);
    let api = core.agents.strip_suffix("/agents").unwrap().to_owned();
    let mut stream = send(&core, "alpha", "Clean up.").await;
    let mut body = String::new();

    read(&mut stream, &mut body, Some("event: approval.request")).await;

    assert!(folder.is_dir());
    assert_eq!(fs::read_to_string(&log).unwrap(), "");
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
    (
        folder.is_dir(),
        fs::read_to_string(&log).unwrap(),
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

    assert!(kept);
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
    let scratch = scratch(name);
    fs::write(scratch.join("spawn.py"), SPAWN).unwrap();
    let command = format!(
        "echo $$ > '{0}/shell'; python3 '{0}/spawn.py' '{0}'",
        scratch.display()
    );
    let magpie = Magpie::start(vec![calls("call_spawn", &command)]);
    let core = Core::start(&database, &magpie);
    let mut stream = send(&core, "alpha", "Start them.").await;
    let mut pids = Vec::new();
    for file in ["shell", "child", "setsid"] {
        pids.push(written(&scratch.join(file)).await);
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

#[tokio::test]
async fn a_command_past_the_limit_is_ended_and_the_model_reads_what_it_printed() {
    let name = "terminal_limit";
    let database = support::database(name);
    alpha(&database);
    let pid = scratch(name).join("pid");
    let command = format!("echo started; echo $$ > '{}'; exec sleep 30", pid.display());
    let magpie = Magpie::start(vec![calls("call_sleep", &command), answers()]);
    let core = Core::start_with_args(&database, &magpie, &["--tool-limit", "2"]);
    let began = Instant::now();

    let frames = post(&core, "alpha", "Wait a while.").await;

    assert!(began.elapsed() < Duration::from_secs(20));
    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    let result = result(&magpie, "call_sleep");
    assert_eq!(result["output"], "started");
    let error = result["error"].as_str().unwrap();
    for named in ["Timed out", "goal session", "worker"] {
        assert!(error.contains(named), "{error}");
    }
    gone(&written(&pid).await).await;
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
    let stderr = scratch(name).join("stderr");
    let magpie = Magpie::start(vec![calls("call_env", "env"), answers()]);
    let mut child = server::command(&database, &magpie)
        .stdout(Stdio::piped())
        .stderr(File::create(&stderr).unwrap())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let core = Core::listening(child, &line);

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
    let logged = fs::read_to_string(&stderr).unwrap();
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
        calls("call_cd", "cd sub && export LINA_CARRY=yes"),
        answers(),
        calls("call_pwd", "pwd -P; echo $LINA_CARRY"),
        answers(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Go to sub.").await;
    post(&core, "alpha", "Where are we?").await;

    let sub = fs::canonicalize(&sub).unwrap();
    assert_eq!(
        result(&magpie, "call_pwd"),
        json!({"output": format!("{}\nyes", sub.display()), "exit_code": 0})
    );
}
