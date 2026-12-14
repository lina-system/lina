//! `lina_act` and the progress file through the node protocol (lina#165): a later run of a task, on a node that has
//! no session of the earlier one, starts from the progress the earlier run sent and the core's record of its acts.

use std::time::{SystemTime, UNIX_EPOCH};

use lina_core::goals::{self, NewRun, RunId, StartedBy, TaskId};
use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{Harness, ScriptedRunner, TaskOpts};

const PROGRESS: &str = "Done: wrote the price summary (step 1).\nDone: sent the quote request form (step 2).\n\
Left: compare the answers.\nNow: waiting for the vendor's answer.";

struct Taken {
    run: RunId,
    claim: String,
    brief: String,
    worker_brief: String,
}

async fn take(node: &ScriptedRunner) -> Taken {
    let response = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(&json!({"room": 1, "tools": ["lina-engine"], "claims": [], "facts": super::facts()}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let taken: Value = response.json().await.unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{taken}");
    let run = &taken["run"];
    Taken {
        run: RunId(run["run"].as_str().unwrap().parse().unwrap()),
        claim: run["claim"].as_str().unwrap().to_owned(),
        brief: run["brief"].as_str().unwrap().to_owned(),
        worker_brief: run["worker"]["brief"].as_str().unwrap().to_owned(),
    }
}

async fn act(node: &ScriptedRunner, run: &Taken, args: Value) -> (StatusCode, Value) {
    let response = node
        .client
        .post(format!("{}/runs/{}/act", node.base, run.run.0))
        .bearer_auth(&node.token)
        .json(&json!({"claim": run.claim, "args": args}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap_or(Value::Null))
}

/// What the node sends after a step changed the run's PROGRESS.md.
async fn progress(node: &ScriptedRunner, run: &Taken, text: &str) {
    progress_at(node, run, text, 0).await;
}

/// The same, from a node whose clock reads `ahead` seconds past the core's.
async fn progress_at(node: &ScriptedRunner, run: &Taken, text: &str, ahead: u64) {
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + ahead;
    let line = json!({"seq": 1, "at": at, "kind": "text", "data": {"message": "PROGRESS.md", "text": text}});
    let response = node
        .client
        .post(format!("{}/runs/{}/activity", node.base, run.run.0))
        .bearer_auth(&node.token)
        .json(&json!({"claim": run.claim, "lines": [line]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

/// The node of the run is killed: its lease runs out and the core takes the run back as lost.
async fn killed(h: &Harness, run: RunId) {
    let lapse = "UPDATE goals.runs SET lease_until = now() - interval '2 hours' WHERE run_id = $1";
    h.shared(async |tx| Ok(tx.execute(lapse, &[&run.0]).await?))
        .await;
    assert!(h.shared(async |tx| goals::run_lost(tx, run).await).await);
}

/// The next run of the task, which the driver may have queued already.
async fn later(h: &Harness, task: TaskId) {
    let new = NewRun {
        brief: "ship it",
        started_by: StartedBy::Plan,
        tool: None,
    };
    h.shared(async |tx| goals::run_queue(tx, task, new).await)
        .await;
}

async fn acts(h: &Harness, task: TaskId) -> Vec<(String, Option<String>)> {
    let q = "SELECT state, result FROM goals.acts WHERE task_id = $1 ORDER BY created_at";
    h.shared(async |tx| Ok(tx.query(q, &[&task.0]).await?))
        .await
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

fn form() -> Value {
    json!({"call": "begin", "kind": "form_submit", "summary": "Submit the quote request form",
        "content": {"url": "https://vendor.example/quote", "fields": {"chairs": 12, "account": "buyer-7"}}})
}

#[tokio::test]
async fn a_later_run_on_another_node_starts_from_the_progress_and_the_acts_and_does_not_repeat_them()
 {
    let h = Harness::with_args("acts_resume", &["--lease", "90"]).await;
    let (_, first_token) = h.join("first").await;
    let first = h.scripted(&first_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    assert!(one.brief.starts_with("Kind of work:"), "{}", one.brief);
    assert!(
        one.brief
            .contains("Keep PROGRESS.md in the folder you start in")
    );
    assert!(one.brief.contains("with `lina_act` `begin` first"));

    progress(&first, &one, PROGRESS).await;
    let (status, begun) = act(&first, &one, form()).await;
    assert_eq!(
        (status, begun["answer"].as_str()),
        (StatusCode::OK, Some("go"))
    );
    let key = begun["key"].as_str().unwrap().to_owned();
    let end = json!({"call": "end", "key": key, "ok": true, "result": "request 42 accepted"});
    let (_, ended) = act(&first, &one, end).await;
    assert_eq!(ended["recorded"], "done");
    killed(&h, one.run).await;

    later(&h, task).await;
    let (_, second_token) = h.join("second").await;
    let second = h.scripted(&second_token);
    let two = take(&second).await;
    assert_ne!(two.run, one.run);
    assert_eq!(two.brief, two.worker_brief);
    let brief = &two.brief;
    assert!(brief.starts_with("This task ran before."), "{brief}");
    let at = |part: &str| {
        brief
            .find(part)
            .unwrap_or_else(|| panic!("{part} not in {brief}"))
    };
    let (said, recorded) = (
        at(PROGRESS),
        at("- done: form_submit, Submit the quote request form."),
    );
    let (rule, handoff) = (
        at("Before you go on, read the state of the folder"),
        at("Kind of work:"),
    );
    assert!(
        said < recorded && recorded < rule && rule < handoff,
        "{brief}"
    );
    assert!(brief.contains("Result: request 42 accepted"));

    let (status, again) = act(&second, &two, form()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            again["answer"].as_str(),
            again["key"].as_str(),
            again["result"].as_str()
        ),
        (
            Some("done"),
            Some(key.as_str()),
            Some("request 42 accepted")
        )
    );
    assert_eq!(
        acts(&h, task).await,
        [("done".to_owned(), Some("request 42 accepted".to_owned()))]
    );
}

#[tokio::test]
async fn an_act_cut_off_with_its_node_is_never_begun_again_and_a_stale_claim_declares_nothing() {
    let h = Harness::with_args("acts_cut_off", &["--lease", "90"]).await;
    let (_, first_token) = h.join("first").await;
    let first = h.scripted(&first_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&first).await;
    let (_, begun) = act(&first, &one, form()).await;
    assert_eq!(begun["answer"], "go");
    let (_, twice) = act(&first, &one, form()).await;
    assert_eq!(twice["answer"], "outcome_unknown");
    let stray = json!({"call": "end", "key": "0".repeat(64), "ok": true, "result": "sent"});
    assert_eq!(act(&first, &one, stray).await.1["recorded"], Value::Null);
    let wrong = json!({"call": "begin", "kind": "form_submit", "summary": "", "content": {}});
    assert_eq!(act(&first, &one, wrong).await.0, StatusCode::BAD_REQUEST);
    let no_card = json!({"call": "begin", "kind": "package_publish", "summary": "Publish", "content": {"v": 1}});
    assert_eq!(act(&first, &one, no_card).await.1["answer"], "refused");
    killed(&h, one.run).await;
    assert_eq!(act(&first, &one, form()).await.0, StatusCode::CONFLICT);
    assert_eq!(acts(&h, task).await, [("outcome_unknown".to_owned(), None)]);

    later(&h, task).await;
    let (_, second_token) = h.join("second").await;
    let second = h.scripted(&second_token);
    let two = take(&second).await;
    assert!(
        two.brief.contains("The last run sent no PROGRESS.md."),
        "{}",
        two.brief
    );
    assert!(
        two.brief
            .contains("- outcome_unknown: form_submit, Submit the quote request form.")
    );
    assert_eq!(
        act(&second, &two, form()).await.1["answer"],
        "outcome_unknown"
    );
    assert_eq!(acts(&h, task).await, [("outcome_unknown".to_owned(), None)]);
}

#[tokio::test]
async fn the_later_runs_progress_is_read_even_when_the_earlier_nodes_clock_runs_ahead() {
    let h = Harness::with_args("acts_clocks", &["--lease", "90"]).await;
    let (_, ahead_token) = h.join("ahead").await;
    let ahead = h.scripted(&ahead_token);
    let (_, task, _) = h.queue_one("chairs", TaskOpts::default()).await;
    let one = take(&ahead).await;
    progress_at(&ahead, &one, "Done: step 1 (the earlier run).", 86_400).await;
    killed(&h, one.run).await;

    later(&h, task).await;
    let (_, behind_token) = h.join("behind").await;
    let behind = h.scripted(&behind_token);
    let two = take(&behind).await;
    progress(&behind, &two, "Done: step 1 and step 2 (the later run).").await;
    killed(&h, two.run).await;

    later(&h, task).await;
    let three = take(&behind).await;
    assert!(three.brief.contains("(the later run)"), "{}", three.brief);
    assert!(
        !three.brief.contains("(the earlier run)"),
        "{}",
        three.brief
    );
}
