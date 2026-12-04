//! The secrets tool (lina#1669): one item of the install's vault listed, added, changed and archived against the
//! stand-in, each write's data as its result and its rows in the record, no value in a result or a row, and the calls
//! it refuses.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::terminal::{home, in_scratch};
use super::{alpha, owner, post, results};

const VAULT: &str = "test-vault";

/// What a command got from a service and wrote to a file.
const FROM_FILE: &str = "file-value-from-a-service";

/// What the person typed and asked to have stored.
const TYPED: &str = "typed-by-the-person";

/// A core with its LINA_HOME at `home`, with secrets on against an empty stand-in read from a file in `home`.
fn core_with_vault(database: &support::Database, magpie: &Magpie, home: &Path) -> Core {
    let vault = home.join("vault.json");
    fs::write(&vault, "{}").unwrap();
    Core::launch(
        database,
        magpie,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
        ],
        &["--secrets", VAULT],
    )
}

/// The model's reply that makes these calls, each `(id, tool, arguments)`.
fn calls(calls: &[(&str, &str, Value)]) -> Reply {
    Reply::Calls(
        calls
            .iter()
            .map(|(id, name, arguments)| ((*id).into(), (*name).into(), arguments.clone()))
            .collect(),
    )
}

fn secrets(id: &str, arguments: Value) -> Reply {
    calls(&[(id, "secrets", arguments)])
}

fn answers() -> Reply {
    Reply::Stream(vec!["Done.".into()], None)
}

/// Every tool result of the last request to magpie, by call id.
fn sent(magpie: &Magpie) -> Vec<(String, String)> {
    results(&magpie.requests().last().unwrap().body)
}

fn result(magpie: &Magpie, id: &str) -> Value {
    let (_, content) = sent(magpie)
        .into_iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("no result for {id}"));
    serde_json::from_str(&content).unwrap()
}

/// Each row of the record as JSON, in order.
async fn uses(database: &support::Database) -> Vec<Value> {
    owner(database)
        .await
        .query(
            "SELECT row_to_json(s) FROM work.secret_uses s ORDER BY use_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn an_item_is_added_listed_changed_and_archived_and_no_value_reaches_a_result_or_a_row() {
    let name = "talk_secrets_writes";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let fields = json!([
        {"label": "password", "source": "generate"},
        {"label": "token", "source": "file", "path": "token.txt"},
        {"label": "username", "source": "text", "text": "person@example.com"},
        {"label": "pin", "source": "text", "text": TYPED, "concealed": true}
    ]);
    let magpie = Magpie::start(vec![
        // The add runs after the command of its own reply that writes its file.
        calls(&[
            (
                "call_write",
                "terminal",
                json!({"command": format!(r#"printf '{FROM_FILE}\n' > "$TMPDIR/token.txt""#)}),
            ),
            (
                "call_add",
                "secrets",
                json!({"action": "add", "title": "mail", "fields": fields}),
            ),
        ]),
        secrets("call_titles", json!({"action": "list"})),
        secrets("call_labels", json!({"action": "list", "title": "mail"})),
        secrets(
            "call_change",
            json!({"action": "change", "title": "mail", "field": {"label": "password", "source": "generate"}}),
        ),
        secrets(
            "call_archive",
            json!({"action": "archive", "title": "mail"}),
        ),
        secrets("call_after", json!({"action": "list"})),
        answers(),
    ]);
    let core = core_with_vault(&database, &magpie, &home);

    post(&core, "alpha", "Store the mail login, then archive it.").await;

    let labels = json!(["password", "token", "username", "pin"]);
    assert_eq!(
        result(&magpie, "call_add"),
        json!({"action": "add", "title": "mail", "fields": labels, "vault": VAULT})
    );
    assert_eq!(result(&magpie, "call_titles"), json!({"titles": ["mail"]}));
    assert_eq!(
        result(&magpie, "call_labels"),
        json!({"title": "mail", "fields": labels})
    );
    assert_eq!(
        result(&magpie, "call_change"),
        json!({"action": "change", "title": "mail", "fields": ["password"], "vault": VAULT})
    );
    assert_eq!(
        result(&magpie, "call_archive"),
        json!({"action": "archive", "title": "mail", "vault": VAULT, "restorable": true})
    );
    assert_eq!(result(&magpie, "call_after"), json!({"titles": []}));
    assert!(!in_scratch(&home, "token.txt").unwrap().exists());

    let rows = uses(&database).await;
    let done: Vec<(&str, Option<&str>, &str)> = rows
        .iter()
        .map(|row| {
            (
                row["action"].as_str().unwrap(),
                row["field"].as_str(),
                row["call_id"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        done,
        [
            ("add", Some("password"), "call_add"),
            ("add", Some("token"), "call_add"),
            ("add", Some("username"), "call_add"),
            ("add", Some("pin"), "call_add"),
            ("change", Some("password"), "call_change"),
            ("archive", None, "call_archive"),
        ]
    );
    let item = rows[0]["item"].as_str().unwrap();
    assert!(!item.is_empty());
    for row in &rows {
        assert_eq!(
            (row["vault"].as_str(), row["item"].as_str()),
            (Some(VAULT), Some(item))
        );
    }

    let results: Vec<String> = sent(&magpie).into_iter().map(|(_, text)| text).collect();
    let rows: Vec<String> = rows.iter().map(Value::to_string).collect();
    for (place, text) in [
        ("a result", results.join("\n")),
        ("the record", rows.join("\n")),
    ] {
        for value in [FROM_FILE, TYPED] {
            // A fixed message, so a failure does not print the value it found.
            assert!(!text.contains(value), "{place} holds a value");
        }
    }
}

#[tokio::test]
async fn a_core_started_without_secrets_answers_that_they_are_off() {
    let name = "talk_secrets_off";
    let database = support::database(name);
    alpha(&database);
    let magpie = Magpie::start(vec![
        secrets("call_list", json!({"action": "list"})),
        answers(),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "What is in the vault?").await;

    assert_eq!(
        result(&magpie, "call_list"),
        json!({"error": "Secrets are off on this install. The operator starts the core with --secrets and LINA_SECRETS_TOKEN."})
    );
}

#[tokio::test]
async fn a_write_of_a_list_of_titles_or_of_a_file_outside_the_scratch_folder_is_refused() {
    let name = "talk_secrets_refused";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let outside = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-outside"));
    fs::create_dir_all(&outside).unwrap();
    let kept = outside.join("key.txt");
    fs::write(&kept, "a-key-outside-the-scratch-folder\n").unwrap();
    let magpie = Magpie::start(vec![
        // A command makes the scratch folder, so the outside file is refused for where it is.
        calls(&[("call_shell", "terminal", json!({"command": "true"}))]),
        secrets(
            "call_add",
            json!({"action": "add", "title": "mail", "fields": [{"label": "username", "source": "text", "text": "person@example.com"}]}),
        ),
        secrets(
            "call_many",
            json!({"action": "archive", "title": ["mail", "bank"]}),
        ),
        secrets(
            "call_outside",
            json!({"action": "add", "title": "key", "fields": [{"label": "key", "source": "file", "path": kept.to_str().unwrap()}]}),
        ),
        secrets("call_list", json!({"action": "list"})),
        answers(),
    ]);
    let core = core_with_vault(&database, &magpie, &home);

    post(&core, "alpha", "Archive everything.").await;

    let many = result(&magpie, "call_many")["error"].to_string();
    assert!(many.contains("secrets arguments"), "{many}");
    let outside = result(&magpie, "call_outside")["error"].to_string();
    assert!(
        outside.contains("is not in this conversation's scratch folder"),
        "{outside}"
    );
    assert!(kept.exists());
    assert_eq!(result(&magpie, "call_list"), json!({"titles": ["mail"]}));
    let rows = uses(&database).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["call_id"], "call_add");
}
