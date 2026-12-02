//! Shell hooks of a turn (lina#1251): pre_llm_call before its first model request, pre_verify when a turn that edited
//! files would end, and post_llm_call once it completed.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::support;

use super::hooks::{answers, configure, home, lines, script, terminal};
use super::mcp::core;
use super::patch::folders;
use super::{alpha, data, events, history, post, said, stored, turns};

/// The user messages of a request body, by their content.
fn users(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .map(|message| message["content"].as_str().unwrap().to_owned())
        .collect()
}

/// The content of each assistant.completed frame.
fn completed(frames: &[super::Frame]) -> Vec<&str> {
    data(frames, "assistant.completed")
        .iter()
        .map(|data| data["content"].as_str().unwrap())
        .collect()
}

/// The payloads a hook appended to `log`, one per line, once it has any.
async fn payloads(log: &Path) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let lines = lines(log);
        if !lines.is_empty() {
            return lines
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        }
        assert!(Instant::now() < deadline, "nothing in {}", log.display());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A hook body that appends its payload to `log` as one line.
fn records(log: &Path) -> String {
    format!(
        r#"input=$(cat)
printf '%s\n' "$input" >> '{}'"#,
        log.display()
    )
}

#[tokio::test]
async fn a_pre_llm_call_hook_that_blocks_ends_the_turn_with_its_message_before_any_model_request() {
    let name = "hooks_veto";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let veto = script(
        &home,
        "veto",
        r#"cat > /dev/null; printf '{"action":"block","message":"Not today."}'"#,
    );
    configure(
        &home,
        json!({"hooks": {"pre_llm_call": [{"command": veto}]}}),
        &[("pre_llm_call", &veto)],
    );
    let magpie = Magpie::start(Vec::new());
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Say hello.").await;

    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert_eq!(completed(&frames), ["Not today."]);
    assert!(magpie.requests().is_empty());
    let (turns, messages) = stored(&database).await;
    assert_eq!(turns, ["complete"]);
    let rows: Vec<(&str, &str)> = messages
        .iter()
        .map(|(role, content, ..)| (role.as_str(), content.as_str()))
        .collect();
    assert_eq!(rows[1..], [("assistant", "Not today.")]);
}

#[tokio::test]
async fn a_pre_llm_call_hooks_context_is_a_row_of_its_turn_that_every_later_request_carries_and_the_history_hides()
 {
    let name = "hooks_context";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let runs = home.join("runs");
    let context = script(
        &home,
        "context",
        &format!(
            r#"cat > /dev/null
run=$(( $(cat '{runs}' 2>/dev/null || echo 0) + 1 ))
echo "$run" > '{runs}'
printf '{{"context":"Context %s."}}' "$run""#,
            runs = runs.display()
        ),
    );
    configure(
        &home,
        json!({"hooks": {"pre_llm_call": [{"command": context}]}}),
        &[("pre_llm_call", &context)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Say hello.").await;
    post(&core, "alpha", "Say goodbye.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    for request in &sent[..2] {
        let users = users(&request.body);
        assert_eq!(users.len(), 2, "{users:?}");
        assert!(users[0].ends_with("Say hello."), "{users:?}");
        assert_eq!(users[1], "[LINA hook]\n\nContext 1.");
    }
    let before = sent[1].body["messages"].as_array().unwrap();
    let after = sent[2].body["messages"].as_array().unwrap();
    assert_eq!(
        after[..before.len()],
        before[..],
        "an already-sent prefix changed"
    );
    let users = users(&sent[2].body);
    assert_eq!(users.len(), 4, "{users:?}");
    assert!(users[2].ends_with("Say goodbye."), "{users:?}");
    assert_eq!(users[3], "[LINA hook]\n\nContext 2.");
    let (_, messages) = stored(&database).await;
    let (role, opening, ..) = &messages[0];
    assert_eq!(role, "user");
    assert!(opening.ends_with("Say hello."), "{opening}");
    let shown: Vec<Value> = said(&history(&core, "alpha").await)
        .into_iter()
        .map(|(_, _, content)| content)
        .collect();
    assert_eq!(shown.len(), 4, "{shown:?}");
    assert!(
        shown
            .iter()
            .all(|content| !content.as_str().unwrap().contains("Context")),
        "{shown:?}"
    );
}

#[tokio::test]
async fn after_a_turn_edited_a_file_a_pre_verify_hook_that_answers_continue_keeps_it_going_one_more_round()
 {
    let name = "hooks_verify";
    let database = support::database(name);
    alpha(&database);
    let (_workdir, home) = folders(&database, name);
    let log = home.join("verify.log");
    let verify = script(
        &home,
        "verify",
        &format!(
            r#"{}
case "$input" in
    *'"attempt":0'*) printf '{{"action":"continue","message":"Run the tests first."}}' ;;
esac"#,
            records(&log)
        ),
    );
    configure(
        &home,
        json!({"hooks": {"pre_verify": [{"command": verify}]}}),
        &[("pre_verify", &verify)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_write".into(),
            "write_file".into(),
            json!({"path": "notes.txt", "content": "hello\n"}),
        )]),
        Reply::Stream(vec!["Written.".into()], None),
        Reply::Stream(vec!["Tests pass.".into()], None),
    ]);
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Write the notes.").await;

    let events = events(&frames).join(" ");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert_eq!(completed(&frames), ["Written.", "Tests pass."]);
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let messages = sent[2].body["messages"].as_array().unwrap();
    let [.., interim, nudge] = &messages[..] else {
        panic!("{messages:?}")
    };
    assert_eq!(
        (&interim["role"], &interim["content"]),
        (&json!("assistant"), &json!("Written."))
    );
    assert_eq!(nudge["role"], "user");
    assert_eq!(nudge["content"], "[LINA hook]\n\nRun the tests first.");
    let shown = said(&history(&core, "alpha").await);
    assert!(
        shown
            .iter()
            .all(|(_, _, content)| !content.as_str().unwrap().contains("Run the tests first.")),
        "{shown:?}"
    );
    let (turns, stored) = stored(&database).await;
    assert_eq!(turns, ["complete"]);
    let roles: Vec<&str> = stored.iter().map(|(role, ..)| role.as_str()).collect();
    assert_eq!(
        roles,
        [
            "user",
            "assistant",
            "tool",
            "assistant",
            "user",
            "assistant"
        ]
    );
    let heard = payloads(&log).await;
    assert_eq!(heard.len(), 2);
    assert_eq!(heard[0]["hook_event_name"], "pre_verify");
    assert_eq!(heard[0]["extra"]["attempt"], 0);
    assert_eq!(heard[0]["extra"]["final_response"], "Written.");
    let changed = heard[0]["extra"]["changed_paths"].as_array().unwrap();
    assert!(
        changed.len() == 1 && changed[0].as_str().unwrap().ends_with("notes.txt"),
        "{changed:?}"
    );
    assert_eq!(heard[1]["extra"]["attempt"], 1);
    assert_eq!(heard[1]["extra"]["final_response"], "Tests pass.");
}

#[tokio::test]
async fn a_turn_that_edited_nothing_fires_no_pre_verify() {
    let name = "hooks_no_verify";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let marker = home.join("verified");
    let verify = script(
        &home,
        "verify",
        &format!(
            r#"cat > /dev/null; touch '{}'; printf '{{"action":"continue","message":"Check again."}}'"#,
            marker.display()
        ),
    );
    configure(
        &home,
        json!({"hooks": {"pre_verify": [{"command": verify}]}}),
        &[("pre_verify", &verify)],
    );
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![terminal("call_echo", "echo hello")]),
        answers(),
    ]);
    let core = core(&database, &magpie, &home);

    post(&core, "alpha", "Say hello.").await;

    assert_eq!(magpie.requests().len(), 2);
    assert!(!marker.exists());
    assert_eq!(turns(&database).await, ["complete"]);
}

#[tokio::test]
async fn a_post_llm_call_hook_hears_the_answer_of_a_completed_turn_once_after_the_reply_ended() {
    let name = "hooks_post_llm";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let log = home.join("post.log");
    let hook = script(
        &home,
        "hook",
        &format!(
            r#"input=$(cat)
sleep 2
printf '%s\n' "$input" >> '{}'"#,
            log.display()
        ),
    );
    configure(
        &home,
        json!({"hooks": {"post_llm_call": [{"command": hook}]}}),
        &[("post_llm_call", &hook)],
    );
    let magpie = Magpie::start(vec![Reply::Stream(vec!["All done.".into()], None)]);
    let core = core(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Say hello.").await;

    assert!(!log.exists(), "the reply waited for the hook");
    assert_eq!(completed(&frames), ["All done."]);
    let heard = payloads(&log).await;
    assert_eq!(heard.len(), 1);
    assert_eq!(heard[0]["hook_event_name"], "post_llm_call");
    assert_eq!(heard[0]["extra"]["assistant_response"], "All done.");
    let opening = heard[0]["extra"]["user_message"].as_str().unwrap();
    assert!(opening.ends_with("Say hello."), "{opening}");
}
