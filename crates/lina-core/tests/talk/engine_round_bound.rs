//! The results of one round of tool calls on the engine (lina#320): a round has no total budget; each result has a
//! cap of its own, and a round is bounded by them.

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, events, post, results, workdir};

/// Above the cap of a `read` (about 49 KB) and of a `bash` result (about 50 KB), with room for their notes.
const CAP: usize = 64 * 1024;

#[tokio::test]
async fn each_result_of_a_round_stays_under_its_cap() {
    let database = support::database("engine_round_bound");
    alpha(&database);
    let workdir = workdir(&database, "engine_round_bound");
    let names = ["a", "b", "c", "d", "e", "f"];
    for name in names {
        // 800 KB each, far over the cap.
        let line = format!("{name}{}\n", "-".repeat(198));
        fs::write(workdir.join(format!("{name}.txt")), line.repeat(4_000)).unwrap();
    }
    let mut calls: Vec<(String, String, Value)> = names
        .iter()
        .map(|name| {
            (
                format!("call_{name}"),
                "read".to_owned(),
                json!({"path": format!("{name}.txt")}),
            )
        })
        .collect();
    calls.push((
        "call_bash".to_owned(),
        "bash".to_owned(),
        json!({"command": "cat a.txt"}),
    ));
    let magpie = Magpie::start(vec![
        Reply::Calls(calls),
        Reply::Stream(vec!["All read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read all of them.").await;

    assert_eq!(events(&frames).last(), Some(&"done"), "{frames:?}");
    let results = results(&magpie.requests()[1].body);
    let sizes: Vec<usize> = results.iter().map(|(_, content)| content.len()).collect();
    assert_eq!(sizes.len(), 7);
    assert!(sizes.iter().all(|size| *size < CAP), "{sizes:?}");
    // A read that was cut says how to read on.
    for (call, content) in &results[..6] {
        assert!(content.contains("to continue"), "{call}: {sizes:?}");
    }
}
