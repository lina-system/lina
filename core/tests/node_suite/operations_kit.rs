//! The operations kit end to end on a live worker run (#1236): the core reruns the kit's health check on the files
//! the run uploaded, so that check, not the worker's own report, decides the run. The run changes nothing: it writes
//! the health files a change would leave.

use lina_core::goals::TaskKind;
use serde_json::json;

use super::code_kit::install_library;
use super::{asks, at_once, call, queue_engine, start, texts, usage, wait};
use crate::TaskOpts;
use crate::magpie::Reply;

const BRIEF: &str = "Move the web service to the new release and keep the label kit-proof-4.";

/// One operations run whose health files say `web` answered `web_healthy` after the change, which it did not roll
/// back. Returns the state, cause and verifier the run ended with.
async fn changed(name: &str, web_healthy: bool) -> (String, String, Option<String>) {
    let before = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
        {"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200"}
    ]});
    let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": false, "checks": [
        {"service": "web", "check": "http", "healthy": web_healthy,
            "detail": if web_healthy { "HTTP 200" } else { "HTTP 503" }}
    ]});
    let command = format!(
        "printf '%s\\n' 'Moved web to the new release.' > change.md; \
         printf '%s\\n' '{before}' > health-before.json; \
         printf '%s\\n' '{after}' > health-after.json; \
         printf '%s\\n' 'result: done' 'title: Web release' 'stands: The change is recorded.' \
         'next: Read it.' 'artifacts: change.md, health-before.json, health-after.json' > RESULT.md"
    );
    let steps = vec![
        at_once(Reply::Asked(
            vec![call("c1", "bash", json!({"command": command}))],
            usage(100, 20),
        )),
        at_once(Reply::Stream(
            vec!["Change recorded.".into()],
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
            skills: &["operations-change"],
            done_when: r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#,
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
    for part in [
        "Change a running service and prove it came back",
        "The owner's recover_within_seconds: 300",
    ] {
        assert!(
            system.contains(part),
            "the worker did not get the operations kit: {system}"
        );
    }
    ended
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_operations_run_whose_service_is_unhealthy_after_the_change_is_rejected_by_the_core()
{
    let (state, cause, verified_by) = changed("live_operations_unhealthy", false).await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("rejected", Some("core")),
        "{cause}"
    );
    assert!(
        cause.contains("operations-health/scripts/check.mjs failed"),
        "{cause}"
    );
    assert!(
        cause.contains("web/http: not healthy after the change: HTTP 503"),
        "{cause}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_operations_run_healthy_after_its_change_is_proven_and_names_what_the_core_checked()
{
    let (state, cause, verified_by) = changed("live_operations_healthy", true).await;
    assert_eq!(
        (state.as_str(), verified_by.as_deref()),
        ("proven", Some("core")),
        "{cause}"
    );
    for part in [
        "operations-health/scripts/check.mjs passed",
        "1 health check of 1 service healthy after the change",
        "change.md",
        "health-after.json",
        "health-before.json",
    ] {
        assert!(cause.contains(part), "{part} is missing from: {cause}");
    }
}
