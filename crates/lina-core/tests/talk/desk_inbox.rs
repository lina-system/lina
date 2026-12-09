//! The Desk's inbox is visible to the agents (lina#1422): a file the person puts there through the core is read by the
//! engine's `read` at the inbox folder, and the turn's first request names that folder to the model (lina#321).

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use crate::support;
use reqwest::StatusCode;
use serde_json::json;

use super::{alpha, client, events, post, results};

#[tokio::test]
async fn a_file_the_person_puts_in_the_inbox_is_read_at_the_folder_the_request_names() {
    let database = support::database("talk_desk_inbox");
    alpha(&database);
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("talk_desk_inbox");
    let _ = fs::remove_dir_all(&root);
    let forge = root.join("forge");
    fs::create_dir_all(&forge).unwrap();
    let init = Command::new("git")
        .current_dir(&forge)
        .args(["init", "--quiet", "--bare", "inbox.git"])
        .status()
        .unwrap();
    assert!(init.success());
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let inbox = home.join("desk/inbox");
    let left = inbox.join("notes/from-person.md");
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_inbox".to_owned(),
            "read".to_owned(),
            json!({"path": left.to_str().unwrap()}),
        )]),
        Reply::Stream(vec!["Read it.".into()], None),
    ]);
    let mut args = vec![
        "--forge".to_owned(),
        format!("file://{}/{{repo}}.git", forge.display()),
    ];
    args.extend(owner_args(&root));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::launch(
        &database,
        &magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        &args,
    );

    let base = core.agents.strip_suffix("/agents").unwrap();
    let put = client()
        .put(format!(
            "{base}/desk/file?repo=inbox&path=notes/from-person.md"
        ))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .body("Bring the umbrella on Friday.\n")
        .send()
        .await
        .unwrap();
    assert_eq!(
        put.status(),
        StatusCode::OK,
        "{}",
        put.text().await.unwrap()
    );

    let frames = post(&core, "alpha", "Read what I left in the inbox.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let first = sent[0].body.to_string();
    assert!(
        first.contains(&format!("is the folder {}.", inbox.display())),
        "{first}"
    );
    let results = results(&sent[1].body);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, "call_inbox");
    let page = &results[0].1;
    assert!(page.contains("Bring the umbrella on Friday."), "{page}");
}
