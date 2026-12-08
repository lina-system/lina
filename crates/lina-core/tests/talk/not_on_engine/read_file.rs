//! What read_file masks in a file it reads, which a read on the engine does not yet.

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use crate::{alpha, events, post, workdir};

/// lina#297.
#[tokio::test]
async fn a_private_key_cut_by_a_page_is_masked_on_every_line() {
    let database = support::database("talk_tool_key_pages");
    alpha(&database);
    let workdir = workdir(&database, "talk_tool_key_pages");
    // Built from parts, so no literal here has the shape a secret scanner flags.
    let begin = ["-----BEGIN ", "PRIVATE KEY-----"].concat();
    let end = ["-----END ", "PRIVATE KEY-----"].concat();
    let bodies = [
        "c3ludGhldGljIGJvZHkgQQ",
        "c3ludGhldGljIGJvZHkgQg",
        "c3ludGhldGljIGJvZHkgQw",
    ];
    let mut lines = vec![begin.clone(), bodies[0].to_owned(), end.clone()];
    lines.extend((4..=1998).map(|n| format!("filler {n}")));
    lines.extend([begin, bodies[1].to_owned(), bodies[2].to_owned(), end]);
    lines.push("Plain line after.".to_owned());
    fs::write(workdir.join("keys.txt"), lines.join("\n") + "\n").unwrap();
    let read = |id: &str, args: Value| (id.to_owned(), "read_file".to_owned(), args);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            read(
                "call_inside",
                json!({"path": "keys.txt", "offset": 2, "limit": 1}),
            ),
            read("call_first", json!({"path": "keys.txt"})),
            read("call_rest", json!({"path": "keys.txt", "offset": 2001})),
        ]),
        Reply::Stream(vec!["Three pages read.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    let frames = post(&core, "alpha", "Read the keys.").await;

    assert_eq!(events(&frames).last(), Some(&"done"));
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    let pages: Vec<(String, String)> = sent[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            let result: Value = serde_json::from_str(message["content"].as_str().unwrap()).unwrap();
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                result["content"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let calls: Vec<&str> = pages.iter().map(|(call, _)| call.as_str()).collect();
    assert_eq!(calls, ["call_inside", "call_first", "call_rest"]);
    for (call, page) in &pages {
        for body in bodies {
            assert!(!page.contains(body), "a key body in {call}");
        }
    }
    let mask = "[REDACTED PRIVATE KEY]";
    assert!(pages[0].1 == format!("2|{mask}"), "call_inside");
    let first: Vec<&str> = pages[1].1.split('\n').collect();
    assert_eq!(first.len(), 2000, "call_first");
    for number in [1, 2, 3, 1999, 2000] {
        assert!(
            first[number - 1] == format!("{number}|{mask}"),
            "call_first line {number}"
        );
    }
    assert!(first[3] == "4|filler 4", "call_first line 4");
    assert!(
        pages[2].1 == format!("2001|{mask}\n2002|{mask}\n2003|Plain line after."),
        "call_rest"
    );
}
