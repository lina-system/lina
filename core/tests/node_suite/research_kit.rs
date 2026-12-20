//! The research kit end to end on a live worker run (#539): the core reruns the kit's source check on the files the
//! run uploaded, so that check, not the worker's own report, decides the run.

use lina_core::goals::TaskKind;
use serde_json::json;

use super::code_kit::install_library;
use super::{asks, at_once, call, queue_engine, start, texts, usage, wait};
use crate::TaskOpts;
use crate::magpie::Reply;

const BRIEF: &str =
    "Report how much rain fell in Harbor Town in 2024 and keep the label kit-proof-3.";
/// The copy of the source the run keeps.
const PAGE: &str = "<p>Rainfall in 2024 was 1,240 mm</p>";

/// One research run that keeps `PAGE` as its source's copy and states `figure` as what that source says. Returns the
/// state, cause and verifier the run ended with.
async fn researched(name: &str, figure: &str) -> (String, String, Option<String>) {
    let quote = format!("Rainfall in 2024 was {figure} mm");
    let sources = json!({
        "sources": [{"id": "s1", "title": "Harbor Town Water Report", "url": "https://reports.example/water",
            "published_on": null, "period_start": null, "period_end": null,
            "read_at": "2026-12-10T09:30:00+09:00", "capture": "page.html"}],
        "claims": [{"id": "c1", "evidence": [{"source": "s1", "quote": quote, "value": figure}]}]
    });
    let command = format!(
        "printf '%s\\n' '{quote} (Harbor Town Water Report, date unknown, read 2026-12-10).' '' \
         '| Harbor Town Water Report | unknown | unknown | 2026-12-10 |' > report.md; \
         printf '%s\\n' '{sources}' > sources.json; \
         printf '%s\\n' '{PAGE}' > page.html; \
         printf '%s\\n' 'result: done' 'title: Harbor Town rainfall' 'stands: The report is written.' \
         'next: Read it.' 'artifacts: report.md, sources.json, page.html' > RESULT.md"
    );
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": command}))],
            usage(100, 20),
        )),
        at_once(Reply::Stream(
            vec!["Report written.".into()],
            Some(usage(140, 5)),
        )),
    ];
    let (h, _gate) = start(name, steps).await;
    install_library(&h);
    let (_, run) = queue_engine(
        &h,
        TaskOpts {
            kind: TaskKind::Other { doer: None },
            brief: BRIEF,
            skills: &["research-report"],
            done_when: r#"{"nonempty_files":["report.md","sources.json"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, token) = h.join("box").await;
    let _node = h.runner("machine", &token, 1, &[]);

    let ended: (String, String, Option<String>) = wait("the run did not end", async || {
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
        .unwrap_or_else(|| panic!("the run ended before it asked: {ended:?}"));
    let system = texts(&first.body, &["system", "developer"]).join("\n");
    assert!(
        system.contains("Answer a research question"),
        "the worker did not get the research kit: {system}"
    );
    ended
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_research_run_quoting_what_its_kept_source_does_not_say_is_rejected_by_the_core() {
    let (state, cause, verified_by) = researched("live_research_off_quote", "1,420").await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("rejected", Some("core")),
        "{cause}"
    );
    assert!(cause.contains("sourcechk/scripts/check.mjs"), "{cause}");
    assert!(cause.contains("the quote is not in the source"), "{cause}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_research_run_quoting_its_kept_source_is_proven_and_names_what_the_core_checked() {
    let (state, cause, verified_by) = researched("live_research_held_quote", "1,240").await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("proven", Some("core")),
        "{cause}"
    );
    for part in [
        "sourcechk/scripts/check.mjs",
        "passed",
        "1 claim verified against 1 source",
        "page.html",
        "report.md",
        "sources.json",
    ] {
        assert!(cause.contains(part), "{part} is missing from: {cause}");
    }
}
