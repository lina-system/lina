//! The terminal tool of the old loop (lina#1094, lina#1421): what a command of a turn on the engine does not do yet.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::{
    alpha, core_at, events, gone, home, in_scratch, post, results, scratch, send, states, workdir,
};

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

/// The call's process group and its unknown outcome recorded in the store (lina#348). The command and its child
/// end on the engine: engine_talk's terminal::a_crash_ends_the_command_and_the_child_it_left_running.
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

/// lina#300: the core's --tool-limit does not end a command of the engine.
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

/// lina#301: a child a command of the engine left running outlives the core's shutdown.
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

/// lina#106: the engine cuts a long output by lines, at its own sizes and with a notice of its own, and keeps the whole
/// output in a file the model can read; the test goes with the core's own loop.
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

/// lina#106: on the engine each turn is a process of its own, so nothing carries from one turn's command to the next; the test goes with the core's own loop.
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
