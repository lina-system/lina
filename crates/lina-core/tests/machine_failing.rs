//! The tools that fail on a work machine are data on its row (lina#1629): no to-do is opened for the person, and the
//! migration ends the ones opened before it.

mod support;

use std::time::Duration;

use lina_core::store::{AgentId, Store};
use lina_core::work::{
    self, Ask, Asked, Facts, FailingTool, Failure, FailureKind, NewTodo, OpenedBy, Os,
};
use serde_json::{Value, json};

#[tokio::test]
async fn a_failing_tool_keeps_its_since_leaves_when_no_longer_named_and_opens_no_todo() {
    let database = support::database("machine_failing");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let machine = store
        .shared(async |transaction| {
            let alpha = AgentId::new("alpha");
            let valid = Duration::from_secs(60);
            work::machine_invite(transaction, "box", &alpha, "code", valid).await
        })
        .await
        .unwrap();
    let facts = Facts {
        os: Os::Linux,
        arch: "x86_64".to_owned(),
        cpus: 1,
        memory: 1,
        gpus: Vec::new(),
        permissions: work::Permissions::default(),
        unconfined: Vec::new(),
        user_setup: Vec::new(),
        slots: 1,
        gpu_slots: 0,
        steady: true,
        fast_link: true,
    };
    let poll = async |failing: &[FailingTool]| -> Value {
        store
            .shared(async |transaction| {
                work::machine_seen(transaction, machine, &[], &facts).await?;
                work::machine_tools(transaction, machine, failing).await?;
                let machines = work::machines(transaction).await?;
                Ok(serde_json::to_value(&machines[0]).unwrap()["runners"].clone())
            })
            .await
            .unwrap()
    };
    let claude = |kind, exit_code| FailingTool {
        tool: "claude".to_owned(),
        failure: Failure {
            kind,
            exit_code,
            tail: "not signed in".to_owned(),
        },
    };

    let first = poll(&[claude(FailureKind::NoToken, Some(1))]).await;
    assert_eq!(first[0]["state"], "failing");
    let since = first[0]["failure"]["since"].as_i64().unwrap();
    // A second on the clock, so a since taken anew would differ.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let second = poll(&[claude(FailureKind::Version, None)]).await;
    assert_eq!(
        second[0]["failure"],
        json!({"kind": "version", "exitCode": null, "tail": "not signed in", "since": since})
    );
    let asked = store
        .shared(async |transaction| {
            work::machine_ask(transaction, "box", Ask::SignIn { runner: "claude" }).await
        })
        .await
        .unwrap();
    assert_eq!(asked, Asked::Started);
    assert_eq!(poll(&[]).await, json!([]));

    let todos: i64 = store
        .shared(async |transaction| {
            let sql = "SELECT count(*) FROM work.todos";
            Ok(transaction.query_one(sql, &[]).await?.get(0))
        })
        .await
        .unwrap();
    assert_eq!(todos, 0);
}

#[tokio::test]
async fn the_migration_ends_an_open_tool_todo_as_the_cores_with_no_answer() {
    let database = support::database("machine_failing_migration");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    store
        .shared(async |transaction| {
            let new = NewTodo {
                goal: None,
                task: None,
                what: "claude on machine box failed its proof run",
                why: "why",
                recommend: "recommend",
                material: "",
                once_key: Some("tool:box:claude"),
                options: &[],
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            work::todo_open(transaction, &AgentId::new("alpha"), new).await
        })
        .await
        .unwrap();
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    // The database was made already migrated, so the column goes before the file runs again over the open to-do.
    owner
        .batch_execute("ALTER TABLE work.machines DROP COLUMN failing")
        .await
        .unwrap();
    owner
        .batch_execute(include_str!(
            "../../../services/store/migrations/0115_machine_failing_tools.sql"
        ))
        .await
        .unwrap();

    let row = owner
        .query_one("SELECT state, ended_by, answer FROM work.todos", &[])
        .await
        .unwrap();
    let ended: (String, Option<String>, Option<String>) = (row.get(0), row.get(1), row.get(2));
    assert_eq!(ended, ("done".to_owned(), Some("core".to_owned()), None));
}

#[test]
fn an_older_runners_report_and_a_word_the_core_does_not_know_read_as_unknown() {
    for sent in [
        json!({"tool": "claude", "why": "it failed", "recommend": "sign in"}),
        json!({"tool": "claude", "kind": "melted"}),
    ] {
        let read: FailingTool = serde_json::from_value(sent).unwrap();
        assert_eq!(read.failure, Failure::default());
        assert_eq!(read.failure.kind, FailureKind::Unknown);
    }
}
