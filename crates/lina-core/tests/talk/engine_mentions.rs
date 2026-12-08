//! A path the person writes after `@` is their text and nothing else: the engine reads no file for it (lina#296).

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, events, heard, post, workdir};

#[tokio::test]
async fn a_path_named_after_an_at_sign_is_not_read_into_the_request() {
    let database = support::database("engine_mentions");
    alpha(&database);
    let workdir = workdir(&database, "engine_mentions");
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
    fs::write(workdir.join("notes.txt"), "notes-marker-3308\n").unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine_mentions_home");
    fs::create_dir_all(home.join("vault")).unwrap();
    let token = home.join("vault/token.txt");
    fs::write(&token, "vault-marker-7730\n").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Seen.".into()], None)]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);
    let said = format!("Look at @.env, @notes.txt and @{}", token.display());

    let frames = post(&core, "alpha", &said).await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 1);
    let messages = sent[0].body["messages"].as_array().unwrap();
    // The system prompt and the person's message, which carries the paths as written.
    assert_eq!(messages.len(), 2, "{messages:?}");
    let content = &frames[1].data["user_message"]["content"];
    assert!(content.as_str().unwrap().ends_with(&said), "{content}");
    heard(&messages[1], content);
    let body = sent[0].body.to_string();
    for marker in [
        "env-file-marker-4121",
        "notes-marker-3308",
        "vault-marker-7730",
    ] {
        assert!(!body.contains(marker), "the request holds {marker}");
    }
}
