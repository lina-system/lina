//! The secrets tool (lina#1669) in a turn on the engine: off without a vault, and a share (lina#1670) asks the person
//! with a card first, so a no reaches no vault.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{alpha, api, client, home, owner, post, results, turns};

const VAULT: &str = "test-vault";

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
async fn a_share_asks_with_a_card_and_a_no_makes_no_link_and_no_row() {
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
    assert!(uses(&database).await.is_empty());

    let answered = client()
        .post(format!(
            "{}/work/items/{}/answer",
            api(&core),
            card["id"].as_str().unwrap()
        ))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"option": "reject"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);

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
