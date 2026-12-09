//! A tool call whose arguments are not JSON, on the engine (lina#319): the call is not run, its result is an error
//! that says why and shows the text, and the turn goes on. The model is not asked again for the reply.

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use super::{alpha, call, events, post, results, turns, workdir};

#[tokio::test]
async fn a_call_whose_arguments_are_not_json_is_answered_with_an_error_and_not_run() {
    let database = support::database("engine_broken_arguments");
    alpha(&database);
    let workdir = workdir(&database, "engine_broken_arguments");
    fs::write(workdir.join("notes.txt"), "notes-marker-4471\n").unwrap();
    let broken = r#"{"path": "notes.txt""#;
    let magpie = Magpie::start(vec![
        Reply::Said(Vec::new(), vec![call("call_broken", "read", broken)]),
        Reply::Stream(vec!["Moving on.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the notes.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    assert_eq!(turns(&database).await, ["complete"]);
    // One more request and no third: the broken reply was answered, not asked again.
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let results = results(&sent[1].body);
    let [(id, result)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(id, "call_broken");
    assert!(result.contains("not valid JSON"), "{result}");
    assert!(result.contains(broken), "{result}");
    assert!(!result.contains("notes-marker-4471"), "{result}");
}
