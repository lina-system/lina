//! A search on the engine keeps to the read rules file by file (lina#294): the core judges the folder a search walks,
//! and then each file the search found a match in.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::json;

use super::{alpha, events, post, results, workdir};

#[tokio::test]
async fn a_search_shows_no_line_of_a_file_the_read_rules_refuse_and_says_how_many_it_left_out() {
    let database = support::database("engine_search");
    alpha(&database);
    let workdir = workdir(&database, "engine_search");
    fs::write(workdir.join(".env"), "ENV_MARKER=env-file-marker-5180\n").unwrap();
    fs::write(
        workdir.join("setup.txt"),
        "ENV_MARKER is set in the env file\n",
    )
    .unwrap();
    let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("engine_search_home");
    fs::create_dir_all(home.join("vault")).unwrap();
    fs::write(
        home.join("vault/token.txt"),
        "home-needle vault-marker-6403\n",
    )
    .unwrap();
    fs::write(
        home.join("auth.json"),
        r#"{"word": "home-needle", "token": "auth-store-marker-2917"}"#,
    )
    .unwrap();
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let bearer = ["synthetic", "-bearer-", "value-7741"].concat();
    fs::write(
        home.join("notes.txt"),
        format!("the notes say home-needle\nhome-needle Authorization: Bearer {bearer}\n"),
    )
    .unwrap();
    let grep = |id: &str, arguments| (id.to_owned(), "grep".to_owned(), arguments);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![grep(
            "call_workdir",
            json!({"pattern": "ENV_MARKER", "gitignore": false}),
        )]),
        Reply::Calls(vec![grep(
            "call_home",
            json!({"pattern": "home-needle", "path": home, "gitignore": false}),
        )]),
        Reply::Stream(vec!["Searched both.".into()], None),
    ]);
    let core = Core::start_with(&database, &magpie, &[("LINA_HOME", home.to_str().unwrap())]);

    let frames = post(&core, "alpha", "Search these.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let sent = magpie.requests();
    assert_eq!(sent.len(), 3);
    let results = results(&sent[2].body);
    let ids: Vec<&str> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["call_workdir", "call_home"]);
    // Each search ran: the lines of the files a read may open are there, a secret in one masked as a read masks it.
    let (in_workdir, in_home) = (&results[0].1, &results[1].1);
    assert!(
        in_workdir.contains("ENV_MARKER is set in the env file"),
        "{in_workdir}"
    );
    assert!(
        in_workdir.contains("1 match(es) in 1 file(s)"),
        "{in_workdir}"
    );
    assert!(in_home.contains("the notes say home-needle"), "{in_home}");
    assert!(in_home.contains("Bearer «redacted-secret»"), "{in_home}");
    assert!(in_home.contains("2 match(es) in 2 file(s)"), "{in_home}");
    for (at, request) in sent.iter().enumerate() {
        let body = request.body.to_string();
        for (name, marker) in [
            ("the env file's line", "env-file-marker-5180"),
            ("the vault's line", "vault-marker-6403"),
            ("the credential store's line", "auth-store-marker-2917"),
            ("the bearer value", bearer.as_str()),
        ] {
            // A fixed message, so a failure does not print what it found.
            assert!(!body.contains(marker), "request {at} holds {name}");
        }
    }
}
