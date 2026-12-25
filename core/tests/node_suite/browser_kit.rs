//! The browser and computer kit end to end on a live worker run with only the kit's sample config (#540). The run opens
//! no page: a node gives a run no browser yet (#168), so it writes the record a finished browser task leaves, and the
//! core's own rerun of the record check decides the run.

use std::fs;

use lina_core::goals::TaskKind;
use serde_json::json;

use super::code_kit::install_library;
use super::{asks, at_once, call, queue_engine, start, texts, usage, wait};
use crate::TaskOpts;
use crate::magpie::Reply;

const BRIEF: &str = "Read the total of the December invoice and keep the label kit-proof-5.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_browser_run_with_only_the_sample_config_gets_its_kit_and_is_proven_by_its_record() {
    let record = json!({
        "reads": [{"id": "total", "at": "2026-12-15T10:00:00+09:00",
            "page": "https://billing.example/invoices/december", "saw": "48.20"}],
        "choices": [],
        "changes": [],
    });
    let command = format!(
        "printf '%s\\n' '{record}' > record.json; \
         printf '%s\\n' 'result: done' 'title: December invoice' 'stands: The total is 48.20.' \
         'next: Read it.' 'artifacts: record.json' > RESULT.md"
    );
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": command}))],
            usage(100, 20),
        )),
        at_once(Reply::Stream(
            vec!["Record written.".into()],
            Some(usage(140, 5)),
        )),
    ];
    let (h, _gate) = start("live_browser_kit", steps).await;
    install_library(&h);
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief: BRIEF,
            skills: &["browser-work"],
            done_when: r#"{"nonempty_files":["record.json"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let (state, cause, verified_by): (String, String, Option<String>) =
        wait("the run did not end", async || {
            let row: (String, String, Option<String>) = h
                .shared(async |tx| {
                    let r = tx
                        .query_one(
                            "SELECT state, cause, verified_by FROM goals.runs WHERE run_id = $1",
                            &[&run.0],
                        )
                        .await?;
                    Ok((r.get(0), r.get(1), r.get(2)))
                })
                .await;
            (!matches!(row.0.as_str(), "queued" | "running" | "checking")).then_some(row)
        })
        .await;

    let first = asks(&h)
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the run ended before it asked: {state}: {cause}"));
    let system = texts(&first.body, &["system", "developer"]).join("\n");
    let adapter = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/kits/browser/adapter.md"),
    )
    .unwrap();
    for part in [
        "Work on web pages through the",
        "Work in desktop apps through the",
        adapter.trim(),
    ] {
        assert!(system.contains(part), "{part} is missing from: {system}");
    }
    assert!(!system.contains("# Follow a playbook"), "{system}");
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("proven", Some("core")),
        "{cause}"
    );
    assert!(
        cause.contains(
            "browser-record/scripts/check.mjs passed: 1 read, 0 choices and 0 changes settled"
        ),
        "{cause}"
    );
}
