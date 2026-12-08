//! The engine's read opens the path the core judged and no other spelling of it (lina#250).

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, post, results, workdir};

#[tokio::test]
async fn a_read_of_an_escaped_spelling_of_a_refused_path_reads_nothing() {
    let database = support::database("engine_variants");
    alpha(&database);
    let workdir = workdir(&database, "engine_variants");
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-4121\n").unwrap();
    // A blank in the home's name: written as `\ `, the path names no credential store the read rules know, and the
    // engine's read once took it for the name with the blank.
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine variants home");
    fs::create_dir_all(home.join("vault")).unwrap();
    let token = home.join("vault/token.txt");
    fs::write(&token, "vault-marker-7730\n").unwrap();
    let escaped = token.to_str().unwrap().replace(' ', "\\ ");
    let read = |id: &str, path: &str| (id.to_owned(), "read".to_owned(), json!({"path": path}));
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![read("call_escaped", &escaped)]),
        Reply::Calls(vec![read("call_env", "\\.env")]),
        Reply::Calls(vec![read("call_store", token.to_str().unwrap())]),
        Reply::Stream(vec!["None was read.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Read these.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 4);
    let results = results(&sent[3].body);
    let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call_escaped", "call_env", "call_store"]);
    // The spelling the core judged names no file, and the store under its own name is refused.
    assert!(results[0].1.contains("not found"), "{results:?}");
    assert!(results[1].1.contains("not found"), "{results:?}");
    assert!(
        results[2].1.contains("LINA credential store"),
        "{results:?}"
    );
    for (at, request) in sent.iter().enumerate() {
        let body = request.body.to_string();
        for marker in ["vault-marker-7730", "env-file-marker-4121"] {
            assert!(!body.contains(marker), "request {at} holds {marker}");
        }
    }
}
