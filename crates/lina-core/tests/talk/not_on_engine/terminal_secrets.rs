//! On the core's own loop only: a command that uses a vault item for one run.

use std::fs;
use std::path::{Path, PathBuf};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::terminal::{answers, calls, result};
use crate::{alpha, client, events, owner, post, read, send};
use crate::{core_at, home, in_scratch};

/// A value the generic redaction leaves as it is, so only the exact mask can hide it.
const VALUE: &str = "plum-harbor-cobalt-ninety";

/// The stand-in vault's file of this test, holding `items`.
fn vault(name: &str, items: &Value) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-vault.json"));
    fs::write(&path, items.to_string()).unwrap();
    path
}

/// A core at `home` whose vault, named "tests", is the stand-in of the file `vault`.
fn with_vault(database: &support::Database, magpie: &Magpie, home: &Path, vault: &Path) -> Core {
    let vars = [
        ("LINA_HOME", home.to_str().unwrap()),
        ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
    ];
    Core::launch(database, magpie, &vars, &["--secrets", "tests"])
}

/// The model's reply that calls terminal once with this command, the item's field set as SERVICE_TOKEN.
fn uses(id: &str, command: &str, item: &str, field: &str) -> Reply {
    let secrets = json!([{"item": item, "field": field, "env": "SERVICE_TOKEN"}]);
    Reply::Calls(vec![(
        id.into(),
        "terminal".into(),
        json!({"command": command, "secrets": secrets}),
    )])
}

/// Each row of work.secret_uses, without its id and time, and whether it names its conversation.
async fn rows(database: &support::Database) -> Vec<(Value, bool)> {
    owner(database)
        .await
        .query(
            "SELECT (row_to_json(u)::jsonb - 'use_id' - 'at' - 'conversation_id')::text,
                conversation_id IS NOT NULL
             FROM work.secret_uses u",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (serde_json::from_str(row.get(0)).unwrap(), row.get(1)))
        .collect()
}

/// lina#106: a command of a turn on the engine is given no vault item (docs/core/engine.md); the test goes with the core's own loop.
#[tokio::test]
async fn a_command_uses_an_item_and_neither_the_model_nor_the_next_command_sees_it() {
    let name = "terminal_secrets_use";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let vault = vault(name, &json!({"Service": {"credential": VALUE}}));
    let magpie = Magpie::start(vec![
        uses(
            "call_use",
            r#"echo "$SERVICE_TOKEN"; export COPY="copy:$SERVICE_TOKEN" KEPT=stays"#,
            "Service",
            "credential",
        ),
        answers(),
        calls(
            "call_next",
            r#"echo "[${SERVICE_TOKEN-}][${COPY-}][$KEPT]""#,
        ),
        answers(),
    ]);
    let core = with_vault(&database, &magpie, &home, &vault);

    post(&core, "alpha", "Check the service.").await;
    post(&core, "alpha", "And again.").await;

    assert_eq!(
        result(&magpie, "call_use"),
        json!({"output": "«redacted-secret»", "exit_code": 0})
    );
    assert_eq!(
        result(&magpie, "call_next"),
        json!({"output": "[][][stays]", "exit_code": 0})
    );
    for request in magpie.requests() {
        // A fixed message, so a failure does not print the value it found.
        assert!(
            !request.body.to_string().contains(VALUE),
            "a request to the model holds the value"
        );
    }
    let row = json!({
        "agent": "alpha",
        "action": "use",
        "title": "Service",
        "item": "stand-in-1",
        "field": "credential",
        "vault": "tests",
        "run_id": null,
        "call_id": "call_use",
        "shared_with": null,
    });
    assert_eq!(rows(&database).await, [(row, true)]);
}

/// The command each refused call would run, had it run.
const WRITES: &str = r#"echo ran > "$TMPDIR/ran""#;

/// lina#106: a command of a turn on the engine is given no vault item (docs/core/engine.md); the test goes with the core's own loop.
#[tokio::test]
async fn a_read_that_fails_runs_nothing_and_records_nothing() {
    let name = "terminal_secrets_refused";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let items = json!({"Pin": {"code": "1234567"}, "Service": {"credential": VALUE}});
    let vault = vault(name, &items);
    let magpie = Magpie::start(vec![
        uses("call_missing", WRITES, "Absent", "credential"),
        answers(),
        uses("call_short", WRITES, "Pin", "code"),
        answers(),
    ]);
    let core = with_vault(&database, &magpie, &home, &vault);

    post(&core, "alpha", "Use the absent one.").await;
    post(&core, "alpha", "Use the pin.").await;

    assert_eq!(
        result(&magpie, "call_missing"),
        json!({"error": "No item is titled \"Absent\" in this install's vault."})
    );
    assert_eq!(
        result(&magpie, "call_short"),
        json!({"error": "The value of \"Pin\" is too short to be used"})
    );
    assert!(in_scratch(&home, "ran").is_none_or(|ran| !ran.exists()));
    assert_eq!(rows(&database).await, []);

    let name = "terminal_secrets_off";
    let database = support::database(name);
    alpha(&database);
    let home = super::home(name);
    let magpie = Magpie::start(vec![
        uses("call_off", WRITES, "Service", "credential"),
        answers(),
    ]);
    let core = core_at(&database, &magpie, &home);

    post(&core, "alpha", "Use the service.").await;

    assert_eq!(
        result(&magpie, "call_off"),
        json!({"error": "Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN."})
    );
    assert!(in_scratch(&home, "ran").is_none_or(|ran| !ran.exists()));
    assert_eq!(rows(&database).await, []);
}

/// lina#106: a command of a turn on the engine is given no vault item (docs/core/engine.md); the test goes with the core's own loop.
#[tokio::test]
async fn an_upload_of_the_declared_variable_runs_without_asking() {
    let name = "terminal_secrets_guard";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let vault = vault(name, &json!({"Service": {"credential": VALUE}}));
    // A file URL: curl reaches no network.
    let command =
        r#"curl -sS -d "token=$SERVICE_TOKEN" "file://$TMPDIR/none"; echo ran > "$TMPDIR/ran""#;
    let magpie = Magpie::start(vec![
        uses("call_declared", command, "Service", "credential"),
        answers(),
        calls("call_undeclared", command),
        answers(),
    ]);
    let core = with_vault(&database, &magpie, &home, &vault);
    let api = core.agents.strip_suffix("/agents").unwrap().to_owned();

    let frames = post(&core, "alpha", "Sign in.").await;

    let events = events(&frames).join(" ");
    assert!(!events.contains("approval.request"), "{events}");
    assert!(events.ends_with("run.completed done"), "{events}");
    assert!(in_scratch(&home, "ran").is_some_and(|ran| ran.exists()));

    let mut stream = send(&core, "alpha", "Sign in without the item.").await;
    read(
        &mut stream,
        &mut String::new(),
        Some("event: approval.request\n"),
    )
    .await;
    let listed: Value = client()
        .get(format!("{api}/approvals"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(listed["approvals"][0]["code"], "secret_upload");
}

/// lina#106: a command of a turn on the engine is given no vault item (docs/core/engine.md); the test goes with the core's own loop.
#[tokio::test]
async fn the_connections_show_which_items_read_and_which_did_not_and_never_a_value() {
    let name = "terminal_secrets_connections";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let vault = vault(name, &json!({"Service": {"credential": VALUE}}));
    let magpie = Magpie::start(vec![
        uses("call_works", "true", "Service", "credential"),
        answers(),
        uses("call_missing", WRITES, "Absent", "credential"),
        answers(),
    ]);
    let core = with_vault(&database, &magpie, &home, &vault);
    let api = core.agents.strip_suffix("/agents").unwrap().to_owned();

    post(&core, "alpha", "Use the service.").await;
    post(&core, "alpha", "Use the absent one.").await;
    // A read of another vault, by an earlier start of the core: this core does not use it.
    owner(&database)
        .await
        .execute(
            "INSERT INTO work.connections (vault, title) VALUES ('earlier', 'Service')",
            &[],
        )
        .await
        .unwrap();

    let body = client()
        .get(format!("{api}/connections"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    // A fixed message, so a failure does not print the value it found.
    assert!(!body.contains(VALUE), "the answer holds the value");
    let mut answer: Value = serde_json::from_str(&body).unwrap();
    let connections = answer["connections"].as_array_mut().unwrap();
    for connection in &mut *connections {
        assert!(connection["at"].as_i64().is_some_and(|at| at > 0));
        connection["at"] = Value::Null;
    }
    assert_eq!(
        answer["connections"],
        json!([
            {"name": "Absent", "vault": "tests", "ok": false, "at": null,
             "error": "No item is titled \"Absent\" in this install's vault."},
            {"name": "Service", "vault": "tests", "ok": true, "at": null, "error": null},
        ])
    );
}
