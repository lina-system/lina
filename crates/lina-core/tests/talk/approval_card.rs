//! The card of a call that needs the person's yes on the engine (lina#278): the to-do carries what is approved, the
//! rule's code and the call's target, and for a secret the item's title and the vault's name, and nothing secret.

use std::fs;
use std::path::{Path, PathBuf};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;
use serde_json::{Value, json};

use super::{alpha, client, events, history, post};

const VAULT: &str = "test-vault";

/// A value of the item no card may show.
const PASSWORD: &str = "a-password-of-some-length";

/// A token a command carries, which the card masks.
const TOKEN_IN_COMMAND: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

fn calls(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.into(), name.into(), arguments)])
}

/// A fresh folder of this test under the target's temporary folder.
fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

async fn get(core: &Core, path: &str) -> Value {
    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = client()
        .get(format!("{api}{path}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{path}");
    response.json().await.unwrap()
}

/// The one to-do on the person, as the list gives it and as its own read does.
async fn card(core: &Core) -> Value {
    let listed = get(core, "/work/items?on_person=true").await;
    let items = listed["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "one card: {items:?}");
    let item = get(
        core,
        &format!("/work/items/{}", items[0]["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(item["todo"], items[0]["todo"]);
    item
}

#[tokio::test]
async fn a_dangerous_commands_card_carries_the_rules_code_and_the_command_masked() {
    let database = support::database("engine_approval_card_command");
    alpha(&database);
    let command = format!("find . -maxdepth 1 -name no-such-file -delete; echo {TOKEN_IN_COMMAND}");
    let magpie = Magpie::start(vec![
        calls("call_find", "bash", json!({"command": command})),
        Reply::Stream(vec!["I asked.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Clean up the folder.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let item = card(&core).await;
    assert_eq!(
        item["todo"]["options"],
        json!(["approve", "reject"]),
        "{item}"
    );
    let approval = &item["todo"]["approval"];
    assert_eq!(approval["code"], "find_delete", "{item}");
    // The command itself, not only the rule that asked.
    let target = approval["target"].as_str().unwrap();
    assert!(
        target.starts_with("find . -maxdepth 1 -name no-such-file -delete; echo "),
        "{target}"
    );
    assert_eq!(approval.as_object().unwrap().len(), 2, "{approval}");
    // A fixed message, so a failure does not print the value it found.
    assert!(
        !item.to_string().contains(TOKEN_IN_COMMAND),
        "the card holds the token"
    );
}

/// The history lists a command's card where the conversation had it (lina#312): after the message of the person
/// whose turn made the call and before the call's own entry and what that turn said next, with the turn before it
/// above them.
#[tokio::test]
async fn the_history_lists_a_commands_card_after_the_message_that_led_to_it() {
    let database = support::database("engine_approval_card_order");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["Hello.".into()], None),
        calls(
            "call_find",
            "bash",
            json!({"command": "find . -maxdepth 1 -name no-such-file -delete"}),
        ),
        Reply::Stream(vec!["I asked.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Hi.").await;
    post(&core, "alpha", "Clean up the folder.").await;

    let history = history(&core, "alpha").await;
    let listed: Vec<String> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| {
            if message["ref"]["kind"] == "item" {
                "card".to_owned()
            } else {
                let content = message["content"].as_str().unwrap();
                let said = content.rsplit("\n\n").next().unwrap();
                format!("{}: {said}", message["role"].as_str().unwrap())
            }
        })
        .collect();
    assert_eq!(
        listed,
        [
            "user: Hi.",
            "assistant: Hello.",
            "user: Clean up the folder.",
            "card",
            "approval: find -delete",
            "assistant: I asked.",
        ],
        "{history}"
    );
}

/// A core with secrets on against a stand-in that holds the item `mail`, and the model calling `secrets` once.
fn asked_of_the_vault(name: &str, call: Value) -> (support::Database, Magpie, Core) {
    let database = support::database(name);
    alpha(&database);
    let home = folder(&format!("{name}-home"));
    let vault = home.join("vault.json");
    fs::write(&vault, json!({"mail": {"password": PASSWORD}}).to_string()).unwrap();
    let magpie = Magpie::start(vec![
        calls("call_secret", "secrets", call),
        Reply::Stream(vec!["I asked.".into()], None),
    ]);
    let core = Core::launch(
        &database,
        &magpie,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("LINA_CORE_STAND_IN", vault.to_str().unwrap()),
        ],
        &["--secrets", VAULT],
    );
    (database, magpie, core)
}

#[tokio::test]
async fn a_secret_deletes_card_carries_its_code_the_items_title_and_the_vaults_name() {
    let (_database, _magpie, core) = asked_of_the_vault(
        "engine_approval_card_secret",
        json!({"action": "delete", "title": "mail"}),
    );

    let frames = post(&core, "alpha", "Delete the mail login.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let item = card(&core).await;
    assert_eq!(
        item["todo"]["approval"],
        json!({
            "target": "mail",
            "code": "secret_delete",
            "data": {"title": "mail", "vault": VAULT},
        }),
        "{item}"
    );
    assert_eq!(item["todo"]["options"], json!(["approve", "reject"]));
    assert!(
        !item.to_string().contains(PASSWORD),
        "the card holds the value"
    );
}

#[tokio::test]
async fn a_secret_shares_card_carries_the_item_and_the_addresses_it_goes_to_and_no_value() {
    let (_database, _magpie, core) = asked_of_the_vault(
        "engine_approval_card_share",
        json!({"action": "share", "title": "mail", "addresses": ["friend@example.com"], "once": true}),
    );

    let frames = post(&core, "alpha", "Share the mail login with my friend.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let item = card(&core).await;
    assert_eq!(
        item["todo"]["approval"],
        json!({
            "target": "mail",
            "code": "secret_share",
            "data": {
                "title": "mail",
                "vault": VAULT,
                "addresses": ["friend@example.com"],
                "expires_in": 604_800,
                "once": true,
            },
        }),
        "{item}"
    );
    assert!(
        !item.to_string().contains(PASSWORD),
        "the card holds the value"
    );
}
