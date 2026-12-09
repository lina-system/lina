//! The `file` source of the secrets tool on the engine (lina#279): a command of the turn writes a file in $TMPDIR,
//! this conversation's scratch folder, and the tool stores it from there. A file anywhere else is refused for where it
//! is.

use std::fs;
use std::path::{Path, PathBuf};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, post, results};

const VAULT: &str = "test-vault";

/// What a command got from a service and wrote to a file.
const FROM_FILE: &str = "file-value-from-a-service";

/// A fresh folder of this test under the target's temporary folder.
fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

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

fn calls(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.into(), name.into(), arguments)])
}

/// The result of the call `id`, as the last request to the model carried it.
fn result(magpie: &Magpie, id: &str) -> String {
    results(&magpie.requests().last().unwrap().body)
        .into_iter()
        .find_map(|(call, content)| (call == id).then_some(content))
        .unwrap_or_else(|| panic!("no result for {id}"))
}

#[tokio::test]
async fn a_file_a_command_wrote_in_the_scratch_folder_is_stored_and_removed() {
    let name = "engine_secrets_file";
    let database = support::database(name);
    alpha(&database);
    let home = folder(&format!("{name}-home"));
    let field = json!({"label": "token", "source": "file", "path": "token.txt"});
    let magpie = Magpie::start(vec![
        calls(
            "call_write",
            "bash",
            json!({"command": format!(r#"printf '{FROM_FILE}\n' > "$TMPDIR/token.txt" && printf 'wrote in %s' "$TMPDIR""#)}),
        ),
        calls(
            "call_add",
            "secrets",
            json!({"action": "add", "title": "mail", "fields": [field]}),
        ),
        calls(
            "call_labels",
            "secrets",
            json!({"action": "list", "title": "mail"}),
        ),
        Reply::Stream(vec!["Stored.".into()], None),
    ]);
    let core = core_with_vault(&database, &magpie, &home);

    let frames = post(
        &core,
        "alpha",
        "Get a token for the mail service and store it.",
    )
    .await;

    let conversation = frames[0].data["session_id"].as_str().unwrap();
    let scratch = fs::canonicalize(&home)
        .unwrap()
        .join("scratch")
        .join(conversation);
    let wrote = result(&magpie, "call_write");
    assert!(
        wrote.contains(&format!("wrote in {}", scratch.display())),
        "{wrote}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&result(&magpie, "call_add")).unwrap(),
        json!({"action": "add", "title": "mail", "fields": ["token"], "vault": VAULT})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&result(&magpie, "call_labels")).unwrap(),
        json!({"title": "mail", "fields": ["token"]})
    );
    assert!(!scratch.join("token.txt").exists());
    let requests = magpie.requests();
    let described = requests[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "secrets")
        .unwrap()["function"]["description"]
        .as_str()
        .unwrap();
    assert!(
        described.contains("a file a command wrote in $TMPDIR, this conversation's scratch folder"),
        "{described}"
    );
    // The command carries the value it wrote; no result gives it back. A fixed message, so a failure does not print
    // the value it found.
    for (_, content) in results(&requests.last().unwrap().body) {
        assert!(!content.contains(FROM_FILE), "a result holds the value");
    }
}

#[tokio::test]
async fn a_file_outside_the_scratch_folder_is_refused_for_where_it_is() {
    let name = "engine_secrets_file_outside";
    let database = support::database(name);
    alpha(&database);
    let home = folder(&format!("{name}-home"));
    let kept = folder(&format!("{name}-outside")).join("key.txt");
    fs::write(&kept, "a-key-outside-the-scratch-folder\n").unwrap();
    let field = json!({"label": "key", "source": "file", "path": kept.to_str().unwrap()});
    let magpie = Magpie::start(vec![
        calls(
            "call_outside",
            "secrets",
            json!({"action": "add", "title": "key", "fields": [field]}),
        ),
        calls("call_titles", "secrets", json!({"action": "list"})),
        Reply::Stream(vec!["Refused.".into()], None),
    ]);
    let core = core_with_vault(&database, &magpie, &home);

    post(&core, "alpha", "Store that key.").await;

    let refused: Value = serde_json::from_str(&result(&magpie, "call_outside")).unwrap();
    assert_eq!(
        refused["error"],
        format!(
            "{} is not in this conversation's scratch folder ($TMPDIR)",
            kept.display()
        )
    );
    assert!(kept.exists());
    assert_eq!(
        serde_json::from_str::<Value>(&result(&magpie, "call_titles")).unwrap(),
        json!({"titles": []})
    );
}
