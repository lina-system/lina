//! The secrets tool (lina#1669) in a turn on the engine: off without a vault, and a share (lina#1670) asks the person
//! with a card first, so a no reaches no vault.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{alpha, api, client, home, in_scratch, owner, post, results, turns};

const VAULT: &str = "test-vault";

/// What a command got from a service and wrote to a file.
const FROM_FILE: &str = "file-value-from-a-service";

/// What the person typed and asked to have stored.
const TYPED: &str = "typed-by-the-person";

/// A core with its LINA_HOME at `home`, with secrets on against an empty stand-in read from a file in `home`.
fn core_with_vault(database: &support::Database, magpie: &Magpie, home: &Path) -> Core {
    core_with_items(database, magpie, home, &json!({}))
}

/// The same, with the stand-in holding `items`, `{"<title>": {"<label>": "<value>"}}`.
fn core_with_items(
    database: &support::Database,
    magpie: &Magpie,
    home: &Path,
    items: &Value,
) -> Core {
    let vault = home.join("vault.json");
    fs::write(&vault, items.to_string()).unwrap();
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
async fn a_share_asks_with_its_addresses_and_a_no_makes_no_link_and_no_row() {
    let name = "talk_secrets_share";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let share = json!({"action": "share", "title": "mail", "addresses": ["friend@example.com"], "once": true});
    let magpie = Magpie::start(vec![
        secrets(
            "call_empty",
            json!({"action": "share", "title": "mail", "addresses": []}),
        ),
        secrets("call_share", share),
        answers(),
        answers(),
    ]);
    let items = json!({"mail": {"password": "a-password-of-some-length"}});
    let core = core_with_items(&database, &magpie, &home, &items);

    post(&core, "alpha", "Share the mail login with my friend.").await;

    let empty = result(&magpie, "call_empty")["error"].to_string();
    assert!(
        empty.contains("share needs at least one address"),
        "{empty}"
    );
    let (_, refused) = sent(&magpie).pop().unwrap();
    assert!(
        refused.contains("This call did not run: it needs the person's yes."),
        "{refused}"
    );
    let cards = on_person(&core).await;
    let [card] = &cards[..] else {
        panic!("one card: {cards:?}");
    };
    let approval = &card["todo"]["approval"];
    assert_eq!(
        (&approval["code"], &approval["data"]),
        (
            &json!("secret_share"),
            &json!({
                "title": "mail",
                "vault": VAULT,
                "addresses": ["friend@example.com"],
                "expires_in": 604_800,
                "once": true
            })
        )
    );
    assert!(uses(&database).await.is_empty());

    answer(&core, card, "reject").await;

    // The no queues a turn that carries it.
    let deadline = Instant::now() + Duration::from_secs(30);
    while turns(&database).await != ["complete", "complete"] {
        assert!(Instant::now() < deadline, "the answer opened no turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !magpie
            .requests()
            .iter()
            .any(|request| { request.body.to_string().contains("share.invalid") })
    );
    assert!(uses(&database).await.is_empty());
}

/// Gives the card this answer.
async fn answer(core: &Core, card: &Value, option: &str) {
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

/// The open to-dos that wait on the person.
async fn on_person(core: &Core) -> Vec<Value> {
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
                "bash",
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
        calls(&[("call_shell", "bash", json!({"command": "true"}))]),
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

    // The engine holds the call to the tool's schema, and a list is not text (lina#341): the call is refused by the
    // argument's name before it reaches the core, so no item is looked up and nothing is archived.
    let (_, many) = sent(&magpie)
        .into_iter()
        .find(|(call, _)| call == "call_many")
        .unwrap();
    // The message also repeats the arguments it got, so the issue's own line is what names the argument.
    assert!(
        many.starts_with("Validation failed for tool \"secrets\"")
            && many.contains("title: expected string, received array"),
        "{many}"
    );
    assert!(!many.contains("No item is titled"), "{many}");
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

/// The question kept on the call's row, with its answer.
async fn kept(database: &support::Database, call: &str) -> (Value, Option<String>) {
    let row = owner(database)
        .await
        .query_one(
            "SELECT question, answer FROM memory.tool_calls WHERE call_id = $1",
            &[&call],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn a_delete_asks_with_its_code_and_data_and_runs_after_a_yes() {
    let name = "talk_secrets_delete";
    let database = support::database(name);
    alpha(&database);
    let home = home(name);
    let delete = json!({"action": "delete", "title": "mail"});
    let magpie = Magpie::start(vec![
        secrets("call_delete", delete.clone()),
        answers(),
        // After the yes the model makes the call again, and it runs.
        secrets("call_again", delete),
        secrets("call_after", json!({"action": "list"})),
        answers(),
    ]);
    let items = json!({"mail": {"password": "a-password-of-some-length"}});
    let core = core_with_items(&database, &magpie, &home, &items);

    post(&core, "alpha", "Delete the mail login.").await;

    let cards = on_person(&core).await;
    let [card] = &cards[..] else {
        panic!("one card: {cards:?}");
    };
    let (_, asked) = sent(&magpie).pop().unwrap();
    assert!(
        asked.contains("This call did not run: it needs the person's yes."),
        "{asked}"
    );
    let data = json!({"title": "mail", "vault": VAULT});
    assert_eq!(card["title"], "secret_delete", "{card}");
    assert_eq!(
        card["todo"]["approval"],
        json!({"target": "mail", "code": "secret_delete", "data": data})
    );
    assert!(uses(&database).await.is_empty());
    answer(&core, card, "approve").await;
    let deadline = Instant::now() + Duration::from_secs(30);
    while turns(&database).await != ["complete", "complete"] {
        assert!(Instant::now() < deadline, "the yes opened no turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    assert_eq!(
        result(&magpie, "call_again"),
        json!({"action": "delete", "title": "mail", "vault": VAULT})
    );
    assert_eq!(result(&magpie, "call_after"), json!({"titles": []}));
    let rows = uses(&database).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&rows[0]["action"], &rows[0]["title"], &rows[0]["call_id"]),
        (&json!("delete"), &json!("mail"), &json!("call_again"))
    );
    assert!(!rows[0]["item"].as_str().unwrap().is_empty());
    let (question, answer) = kept(&database, "call_delete").await;
    assert_eq!(
        (&question["code"], &question["data"], answer.as_deref()),
        (&json!("secret_delete"), &data, Some("approve"))
    );
}
