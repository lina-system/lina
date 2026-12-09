//! Shell hooks (lina#1251): the commands of `<LINA_HOME>/hooks.json` the core runs around a tool call, kept only when
//! the allowlist or the opt-in consents, each held by its own timeout.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::mcp::core;
use super::{
    alpha, client, data, events, frames, gone, pid, post, read, results, send, stored, turns,
};

/// A fresh LINA_HOME of this test under the target's temporary directory.
pub(super) fn home(name: &str) -> PathBuf {
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-home"));
    let _ = fs::remove_dir_all(&home);
    fs::create_dir_all(&home).unwrap();
    home
}

/// An executable `#!/bin/sh` script `name` in `home` with this body; its path, which is the hook's command.
pub(super) fn script(home: &Path, name: &str, body: &str) -> String {
    let path = home.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Writes this hooks.json, and an allowlist that approves each `(event, command)` of `allowed`.
pub(super) fn configure(home: &Path, hooks: Value, allowed: &[(&str, &str)]) {
    fs::write(home.join("hooks.json"), hooks.to_string()).unwrap();
    let approvals: Vec<Value> = allowed
        .iter()
        .map(|(event, command)| json!({"event": event, "command": command, "approved_at": "2026-01-01T00:00:00Z"}))
        .collect();
    fs::write(
        home.join("shell-hooks-allowlist.json"),
        json!({"approvals": approvals}).to_string(),
    )
    .unwrap();
}

/// The model's reply that calls terminal once with this command.
pub(super) fn terminal(id: &str, command: &str) -> (String, String, Value) {
    (id.into(), "terminal".into(), json!({"command": command}))
}

pub(super) fn answers() -> Reply {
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

#[tokio::test]
async fn an_allowlisted_hook_blocks_a_call_and_a_hook_not_on_the_allowlist_never_runs() {
    let name = "hooks_block";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let marker = home.join("stranger-ran");
    let stranger = script(&home, "stranger", &format!("touch '{}'", marker.display()));
    let guard = script(
        &home,
        "guard",
        r#"cat > /dev/null; printf '{"decision":"block","reason":"No terminal today."}'"#,
    );
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [
            {"command": stranger},
            {"command": guard, "matcher": "terminal"},
        ]}}),
        &[("pre_tool_call", &guard)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Say hello.").await;

    let events = events(&frames);
    assert!(!events.contains(&"tool.started"), "{events:?}");
    assert_eq!(events[events.len() - 2..], ["run.completed", "done"]);
    assert_eq!(magpie.requests().len(), 2);
    assert_eq!(
        result(&magpie, "call_echo"),
        json!({"error": "No terminal today."})
    );
    assert_eq!(turns(&database).await, ["complete"]);
    assert!(!marker.exists());
    core.logged(&stranger).await;
}

#[tokio::test]
async fn a_blocked_report_call_drops_its_card() {
    let name = "hooks_block_report";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let guard = script(
        &home,
        "guard",
        r#"cat > /dev/null; printf '{"decision":"block","reason":"No report today."}'"#,
    );
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [{"command": guard, "matcher": "report"}]}}),
        &[("pre_tool_call", &guard)],
    );
    let plan = json!({"title":"Plan","summary":"Short.","body":"Hi.","line":"Read it."});
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![("call_report".into(), "report".into(), plan)]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Plan the calendar move.").await;

    assert!(!data(&frames, "report.card").is_empty());
    let failed = data(&frames, "tool.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["call_id"], "call_report");
    assert!(events(&frames).iter().all(|event| *event != "tool.started"));
    assert_eq!(
        result(&magpie, "call_report"),
        json!({"error": "No report today."})
    );
    let base = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{base}/reports"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let listed: Value = response.json().await.unwrap();
    assert_eq!(listed["reports"].as_array().unwrap().len(), 0);
}

/// Each line of a hook's log.
pub(super) fn lines(log: &Path) -> Vec<String> {
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A shell line that appends `word` and the payload's tool_call_id to `log`, from the payload in `$input`.
fn logs(word: &str, log: &Path) -> String {
    format!(
        r#"echo "{word} $(printf '%s' "$input" | sed -n 's/.*"tool_call_id":"\([^"]*\)".*/\1/p')" >> '{}'"#,
        log.display()
    )
}

#[tokio::test]
async fn a_hook_changes_the_arguments_of_one_call_and_blocks_another_and_each_hook_runs_once_per_call()
 {
    let name = "hooks_replies";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let log = home.join("hooks.log");
    let guard = script(
        &home,
        "guard",
        &format!(
            r#"input=$(cat)
{}
case "$input" in
    *'"command":"echo one"'*) printf '{{"action":"modify","args":{{"command":"echo two"}}}}' ;;
    *'"command":"echo three"'*) echo 'Three is not allowed.' >&2; exit 2 ;;
esac"#,
            logs("pre", &log)
        ),
    );
    let audit = script(
        &home,
        "audit",
        &format!("input=$(cat)\n{}", logs("post", &log)),
    );
    configure(
        &home,
        json!({"hooks": {
            "pre_tool_call": [{"command": guard}],
            "post_tool_call": [{"command": audit}],
        }}),
        &[("pre_tool_call", &guard), ("post_tool_call", &audit)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            terminal("call_one", "echo one"),
            terminal("call_three", "echo three"),
        ]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Echo one and three.").await;

    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert_eq!(
        result(&magpie, "call_one"),
        json!({"output": "two", "exit_code": 0})
    );
    assert_eq!(
        result(&magpie, "call_three"),
        json!({"error": "Three is not allowed."})
    );
    let sent = magpie.requests();
    let asked = sent.last().unwrap().body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap()["tool_calls"]
        .clone();
    assert_eq!(
        asked[0]["function"]["arguments"],
        json!({"command": "echo one"}).to_string()
    );
    let (_, messages) = stored(&database).await;
    let rows: Vec<(&str, Option<&str>, &str)> = messages
        .iter()
        .filter(|(role, ..)| role == "tool")
        .map(|(role, content, _, call)| (role.as_str(), call.as_deref(), content.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            (
                "tool",
                Some("call_one"),
                r#"{"output":"two","exit_code":0}"#
            ),
            (
                "tool",
                Some("call_three"),
                r#"{"error":"Three is not allowed."}"#
            ),
        ]
    );
    let mut ran = lines(&log);
    ran.sort();
    assert_eq!(ran, ["post call_one", "pre call_one", "pre call_three"]);
}

#[tokio::test]
async fn a_hook_past_its_timeout_is_ended_with_its_group_and_the_call_runs_but_a_fail_closed_one_blocks()
 {
    let name = "hooks_timeout";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let log = home.join("hooks.log");
    let slow = script(
        &home,
        "slow",
        &format!(
            r#"sleep 300 &
echo "pid $!" >> '{}'
sleep 300"#,
            log.display()
        ),
    );
    let guard = script(&home, "guard", "sleep 300");
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [
            {"command": slow, "matcher": "terminal", "timeout": 1},
            {"command": guard, "matcher": "read_file", "timeout": 1, "fail_closed": true},
        ]}}),
        &[("pre_tool_call", &slow), ("pre_tool_call", &guard)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            terminal("call_echo", "echo hello"),
            (
                "call_read".into(),
                "read_file".into(),
                json!({"path": home.join("hooks.json")}),
            ),
        ]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);
    let began = Instant::now();

    let frames = post(&core, "alpha", "Echo and read.").await;

    assert!(began.elapsed() < Duration::from_secs(20));
    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert_eq!(
        result(&magpie, "call_echo"),
        json!({"output": "hello", "exit_code": 0})
    );
    assert_eq!(
        result(&magpie, "call_read"),
        json!({"error": format!("hook {guard} failed closed: timed out after 1 s")})
    );
    gone(&pid(&log).await).await;
    core.logged(&format!(
        "hook {slow} (pre_tool_call) failed: timed out after 1 s"
    ))
    .await;
}

#[tokio::test]
async fn a_hook_that_exits_with_a_child_holding_its_output_is_read_at_once_and_the_child_ended() {
    let name = "hooks_background";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let log = home.join("hooks.log");
    let guard = script(
        &home,
        "guard",
        &format!(
            r#"cat > /dev/null
sleep 300 &
echo "pid $!" >> '{}'
printf '{{"decision":"block","reason":"No terminal today."}}'"#,
            log.display()
        ),
    );
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [{"command": guard, "timeout": 10}]}}),
        &[("pre_tool_call", &guard)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);
    let began = Instant::now();

    post(&core, "alpha", "Say hello.").await;

    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(
        result(&magpie, "call_echo"),
        json!({"error": "No terminal today."})
    );
    gone(&pid(&log).await).await;
}

#[tokio::test]
async fn a_missing_command_and_stdout_that_is_not_json_are_logged_and_the_call_runs() {
    let name = "hooks_ignored";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let missing = home.join("missing").to_str().unwrap().to_owned();
    let chatty = script(&home, "chatty", "cat > /dev/null; echo 'all good'");
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [{"command": missing}, {"command": chatty}]}}),
        &[("pre_tool_call", &missing), ("pre_tool_call", &chatty)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Say hello.").await;

    assert_eq!(
        result(&magpie, "call_echo"),
        json!({"output": "hello", "exit_code": 0})
    );
    core.logged(&format!(
        "hook {missing} (pre_tool_call) failed: command not found"
    ))
    .await;
    core.logged(&format!(
        "hook {chatty} (pre_tool_call) printed something that is not a JSON object"
    ))
    .await;
}

#[tokio::test]
async fn a_tool_hook_is_held_by_its_own_timeout_and_not_by_the_tool_limit() {
    let name = "hooks_one_limit";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let patient = script(&home, "patient", "cat > /dev/null; sleep 2");
    configure(
        &home,
        json!({"hooks": {"pre_tool_call": [{"command": patient, "timeout": 10}]}}),
        &[("pre_tool_call", &patient)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        &["--tool-limit", "1"],
    );

    post(&core, "alpha", "Say hello.").await;

    assert_eq!(
        result(&magpie, "call_echo"),
        json!({"output": "hello", "exit_code": 0})
    );
}

/// A turn with one terminal call under a core started with `args`, whose home has a pre_tool_call hook that leaves a
/// mark and the opt-in on and no allowlist: whether the hook ran, the database the core runs on, and the core.
async fn opted_in(name: &str, args: &[&str]) -> (bool, support::Database, Core) {
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let marker = home.join("ran");
    let hook = script(&home, "hook", &format!("touch '{}'", marker.display()));
    fs::write(
        home.join("hooks.json"),
        json!({"hooks": {"pre_tool_call": [{"command": hook}]}, "hooks_auto_accept": true})
            .to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        args,
    );

    let frames = post(&core, "alpha", "Say hello.").await;

    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    (marker.exists(), database, core)
}

#[tokio::test]
async fn hooks_auto_accept_runs_a_hook_the_allowlist_does_not_hold() {
    let (ran, _database, _core) = opted_in("hooks_auto_accept", &[]).await;

    assert!(ran);
}

#[tokio::test]
async fn safe_mode_runs_no_hook() {
    let (ran, _database, core) = opted_in("hooks_safe_mode", &["--safe-mode", "on"]).await;

    assert!(!ran);
    core.logged("safe mode is on").await;
}

#[tokio::test]
async fn a_message_sent_while_a_pre_tool_call_hook_runs_steers_the_turn_and_no_question_opens() {
    let name = "hooks_steer";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let (started, release) = (home.join("started"), home.join("release"));
    let hook = script(
        &home,
        "slow",
        &format!(
            "touch '{}'; until [ -e '{}' ]; do sleep 0.05; done",
            started.display(),
            release.display()
        ),
    );
    fs::write(
        home.join("hooks.json"),
        json!({"hooks": {"pre_tool_call": [{"command": hook, "timeout": 20}]}, "hooks_auto_accept": true})
            .to_string(),
    )
    .unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_clarify".into(),
            "clarify".into(),
            json!({"question": "Which day?", "choices": ["Monday", "Friday"]}),
        )]),
        Reply::Stream(vec!["Changed course.".into()], None),
    ]);
    // A question that opened anyway ends its turn after a second, so the test fails on it and does not stall.
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        &["--question-limit", "1"],
    );
    let mut first = send(&core, "alpha", "Book the meeting.").await;
    let mut first_body = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while !started.exists() {
        assert!(Instant::now() < deadline, "the hook never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut second = send(&core, "alpha", "Friday, no need to ask.").await;
    let mut second_body = String::new();
    read(&mut second, &mut second_body, Some("event: talk.started")).await;
    fs::write(&release, "").unwrap();

    read(&mut first, &mut first_body, None).await;
    read(&mut second, &mut second_body, None).await;
    let (first, second) = (frames(&first_body), frames(&second_body));
    let heard = events(&first);
    assert!(!heard.contains(&"clarify.request"), "{heard:?}");
    assert_eq!(events(&second), ["talk.started", "done"]);
    assert_eq!(second[0].data["delivery"], "steered");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let last = sent[1].body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "user");
    let steering = last["content"].as_str().unwrap();
    assert!(
        steering.ends_with("\n\nFriday, no need to ask."),
        "{steering}"
    );
}
