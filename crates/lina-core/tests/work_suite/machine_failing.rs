use std::time::Duration;

use lina_core::store::AgentId;
use lina_core::work::{self, Ask, Asked, FailingTool, Failure, FailureKind, NewTodo, OpenedBy, Os};
use serde_json::{Value, json};

use crate::{facts, new_todo, open_todo, owner, set_agents, store, support};

#[tokio::test]
async fn a_failing_tool_keeps_its_since_leaves_when_no_longer_named_and_opens_no_todo() {
    let db = support::database("machine_failing");
    set_agents(&db, &["alpha"]);
    let s = store(&db, 1).await;
    let m = sh! { &s, |tx| work::machine_invite(tx, "box", &AgentId::new("alpha"), "code", Duration::from_secs(60)).await };
    let f = facts(Os::Linux, Vec::new(), 0, 1, 1);
    let poll = async |failing: &[FailingTool]| -> Value {
        sh! { &s, |tx| {
            work::machine_seen(tx, m, &[], &f).await?;
            work::machine_tools(tx, m, failing).await?;
            Ok(serde_json::to_value(&work::machines(tx).await?[0]).unwrap()["runners"].clone())
        } }
    };
    let claude = |kind, exit_code| FailingTool {
        tool: "claude".into(),
        failure: Failure {
            kind,
            exit_code,
            tail: "not signed in".into(),
        },
    };
    let first = poll(&[claude(FailureKind::NoToken, Some(1))]).await;
    eq! { first[0]["state"], "failing" };
    let since = first[0]["failure"]["since"].as_i64().unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = poll(&[claude(FailureKind::Version, None)]).await;
    eq! { second[0]["failure"], json!({"kind": "version", "exitCode": null, "tail": "not signed in", "since": since}) };
    eq! { sh! { &s, |tx| work::machine_ask(tx, "box", Ask::SignIn { runner: "claude" }).await }, Asked::Started };
    let n: i64 = q1! { &s, "SELECT count(*) FROM work.todos" };
    eq! { (poll(&[]).await, n), (json!([]), 0) };
}

#[tokio::test]
async fn the_migration_ends_an_open_tool_todo_as_the_cores_with_no_answer() {
    let db = support::database("machine_failing_migration");
    set_agents(&db, &["alpha"]);
    let s = store(&db, 1).await;
    let new = NewTodo {
        why: "why",
        recommend: "recommend",
        once_key: Some("tool:box:claude"),
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "claude on machine box failed its proof run")
    };
    open_todo(&s, "alpha", new).await;
    let o = owner(&db).await;
    o.batch_execute("ALTER TABLE work.machines DROP COLUMN failing")
        .await
        .unwrap();
    o.batch_execute(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../services/store/migrations/0115_machine_failing_tools.sql"
    )))
    .await
    .unwrap();
    let r = o
        .query_one("SELECT state, ended_by, answer FROM work.todos", &[])
        .await
        .unwrap();
    eq! { (r.get::<_, String>(0), r.get::<_, Option<String>>(1), r.get::<_, Option<String>>(2)), ("done".into(), Some("core".into()), None) };
}

#[test]
fn an_older_runners_report_and_a_word_the_core_does_not_know_read_as_unknown() {
    for sent in [
        json!({"tool": "claude", "why": "it failed", "recommend": "sign in"}),
        json!({"tool": "claude", "kind": "melted"}),
    ] {
        let read: FailingTool = serde_json::from_value(sent).unwrap();
        eq! { (read.failure.clone(), read.failure.kind), (Failure::default(), FailureKind::Unknown) };
    }
}
