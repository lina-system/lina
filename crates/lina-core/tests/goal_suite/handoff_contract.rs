use lina_core::goals::{Proof, ProofKind};
use reqwest::StatusCode;

use crate::common::*;

const BRIEF: &str = "Collect five chair vendors with their prices.";

fn add(done_when: &str, extra: Value) -> Value {
    let mut task = json!({"title": "Collect vendors", "purpose": "Vendors to choose from", "done_when": done_when, "kind": "other", "brief": BRIEF});
    for (key, value) in extra.as_object().unwrap() {
        task[key] = value.clone();
    }
    json!({"add": [task]})
}
fn file_proof() -> Value {
    json!({"proof": [{"kind": "file", "what": "the vendor list"}]})
}
async fn planning(
    name: &str,
    replies: Vec<(&'static str, Reply)>,
) -> (Database, Store, Magpie, Core) {
    let (db, s) = store(name).await;
    open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let m = keyed(replies);
    let core = driver(&db, &m);
    (db, s, m, core)
}
async fn ends(runner: &Runner, given: &Given, result: &str) {
    let report = json!({"cause": "exit", "exit_code": 1, "result": result, "head": null});
    assert_eq!(runner.end(given, report).await, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_planned_task_keeps_its_proof_and_outward_steps_and_its_run_is_handed_each_part_once_in_order()
 {
    let proof = json!([
        {"kind": "file", "what": "the vendor list"},
        {"kind": "source", "what": "where each price was read"},
    ]);
    let plan = add(
        "vendors.md lists five vendors",
        json!({"proof": proof, "outward": ["comment"]}),
    );
    let replies = vec![
        ("goal", call("plan", plan)),
        ("goal", text("One task is planned.")),
    ];
    let (_db, s, m, core) = planning("contract_brief", replies).await;
    let (_, token) = invite_join(&s, "box").await;
    wait_asked(&m, "goal", 2).await;

    let kept = "SELECT proof, outward FROM goals.tasks";
    assert_eq!(
        row2::<Value, Value>(&s, kept, &[]).await,
        (proof, json!(["comment"]))
    );

    let given = Runner::engine(&core, &token).take().await;
    let parts = [
        "Kind of work: other",
        "What to reach: Vendors to choose from",
        "Done when: vendors.md lists five vendors",
        "Proof to bring:\n1. file: the vendor list\n2. source: where each price was read",
        "Outward steps allowed: comment.",
        BRIEF,
        "Rules of this run:",
        "Work only in the folder you start in.",
        "`proof <number>: <evidence>`",
    ];
    let mut from = 0;
    for part in parts {
        assert_eq!(
            given.brief.matches(part).count(),
            1,
            "{part} in:\n{}",
            given.brief
        );
        let at = given.brief[from..].find(part);
        from += at.unwrap_or_else(|| panic!("{part} is out of order in:\n{}", given.brief))
            + part.len();
    }
    assert!(given.brief.starts_with(parts[0]), "{}", given.brief);
    assert!(
        !given.brief.to_lowercase().contains("playbook"),
        "{}",
        given.brief
    );
}

#[tokio::test]
async fn a_task_with_no_proof_or_no_done_when_a_check_can_decide_is_refused_and_plans_nothing() {
    let no_check = "holds nothing a check can decide";
    let mut mixed = add("Check the prices", file_proof());
    let mut invalid = add(r#"{"unknown_check":["prices"]}"#, file_proof());
    invalid["add"][0]["title"] = json!("Check stock");
    mixed["add"]
        .as_array_mut()
        .unwrap()
        .push(invalid["add"][0].take());
    let refused = [
        (mixed, "invalid done_when for 'Check stock'"),
        (
            add("vendors.md lists five vendors", json!({})),
            "add/0/proof: is required",
        ),
        (
            add("vendors.md lists five vendors", json!({"proof": []})),
            "add/0/proof: must have at least 1 items",
        ),
        (
            add(
                "vendors.md lists five vendors",
                json!({"proof": [{"kind": "video", "what": "a clip"}]}),
            ),
            "add/0/proof/0/kind: must be one of the allowed enum values",
        ),
        (
            add(
                "vendors.md lists five vendors",
                json!({"proof": [{"kind": "file", "what": "  "}]}),
            ),
            "needs a what",
        ),
        (
            add("   ", file_proof()),
            "needs a title, a purpose and a done_when",
        ),
        (add("{}", file_proof()), no_check),
        (add("[]", file_proof()), no_check),
        (add("\"\"", file_proof()), no_check),
        (add("null", file_proof()), no_check),
        (add(r#"{"nonempty_files": []}"#, file_proof()), no_check),
        (
            add(r#"{"files": [" ", null], "note": ""}"#, file_proof()),
            no_check,
        ),
        (
            add(
                "vendors.md lists five vendors",
                json!({"proof": [{"kind": "file", "what": "the vendor list"}], "outward": ["email"]}),
            ),
            "add/0/outward/0: must be one of the allowed enum values",
        ),
        (
            add(
                "vendors.md lists five vendors",
                json!({"proof": [{"kind": "file", "what": "the vendor list"}], "outward": ["push"], "agent": "beta"}),
            ),
            "takes no outward",
        ),
    ];
    let kept = [
        add("vendors.md lists five vendors", file_proof()),
        add(
            r#"{"nonempty_files": ["vendors.csv"]}"#,
            json!({"title": "Export vendors", "proof": [{"kind": "file", "what": "vendors.csv"}]}),
        ),
    ];
    let plans = refused.iter().map(|(plan, _)| plan).chain(&kept);
    let mut replies: Vec<_> = plans
        .map(|plan| ("goal", call("plan", plan.clone())))
        .collect();
    replies.push(("goal", text("Two tasks are planned.")));
    let calls = replies.len() - 1;
    let (_db, s, m, _core) = planning("contract_refused", replies).await;
    wait_asked(&m, "goal", calls + 1).await;

    let last = messages(&asked(&m, "goal")[calls]);
    let results: Vec<String> = last
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(content)
        .collect();
    assert_eq!(results.len(), calls, "{results:?}");
    for ((_, why), result) in refused.iter().zip(&results) {
        assert!(result.contains(why), "{why}: {result}");
    }
    for (n, result) in results[refused.len()..].iter().enumerate() {
        let planned: Value = serde_json::from_str(result).unwrap();
        assert_eq!(planned["tasks"][0]["n"], n + 1, "{result}");
    }
    let planned = "SELECT done_when FROM goals.tasks ORDER BY n";
    assert_eq!(
        col1::<String>(&s, planned, &[]).await,
        [
            "vendors.md lists five vendors",
            r#"{"nonempty_files": ["vendors.csv"]}"#
        ]
    );
}

#[tokio::test]
async fn accept_is_refused_until_the_runs_result_holds_the_proof_its_task_named() {
    let (db, s) = store("contract_accept").await;
    let (_, token) = invite_join(&s, "box").await;
    let mut spec = new_task("Collect vendors", other());
    spec.proof = vec![
        Proof {
            kind: ProofKind::File,
            what: "the vendor list".into(),
        },
        Proof {
            kind: ProofKind::Source,
            what: "where each price was read".into(),
        },
    ];
    let (goal, conv, tasks) =
        open_goal(&s, "alpha", "Find chair vendors", "do it well", &[spec]).await;
    let replies = vec![
        (
            "goal",
            ver(1, "accept", "The run says the list is written."),
        ),
        (
            "goal",
            call(
                "verify",
                json!({"task": 1, "verdict": "retry", "note": "The vendor list was not uploaded.", "brief": "Upload vendors.md and say where each price was read."}),
            ),
        ),
        ("goal", text("I asked for the proof.")),
        (
            "goal",
            ver(
                1,
                "accept",
                "vendors.md is uploaded and each price names its page.",
            ),
        ),
        ("goal", done("Five vendors are listed with their prices.")),
        ("goal", text("The goal is done.")),
    ];
    let m = keyed(replies);
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &token);
    let source = "proof 2: read 2026-12-12, at https://example.com/vendors";
    let result = format!(
        "result: done\nstands: Five vendors are listed.\nnext: Pick one.\nartifacts: vendors.md\nproof 1: vendors.md\n{source}\n\nSee the list."
    );

    let first = runner.take().await;
    ends(&runner, &first, &result).await;
    wait_asked(&m, "goal", 2).await;
    let refusal = content(&tool_refusal(&asked(&m, "goal")[1]));
    let missing = "task 1 is not accepted: its run's result does not hold the proof the task named: proof 1 (file: the vendor list) names `vendors.md`, which the run did not upload. Retry the task";
    assert!(refusal.contains(missing), "{refusal}");
    assert!(!refusal.contains("proof 2"), "{refusal}");

    let second = runner.take().await;
    assert_eq!(runs(&s, tasks[0]).await[0].state, "rejected");
    assert_eq!(task_state(&s, tasks[0]).await, "planned");
    runner.upload(&second, "vendors.md", b"Five vendors.").await;
    ends(&runner, &second, &result).await;
    until("the goal did not end", async || {
        goal_state(&s, goal).await == "done"
    })
    .await;
    wait_settled(&s, conv).await;
    let verdicts: Vec<_> = runs(&s, tasks[0])
        .await
        .into_iter()
        .map(|run| (run.state, run.verified_by))
        .collect();
    let by = Some("alpha".to_owned());
    assert_eq!(
        verdicts,
        [
            ("rejected".to_owned(), by.clone()),
            ("accepted".to_owned(), by)
        ]
    );
    assert_eq!(task_state(&s, tasks[0]).await, "done");
}

#[tokio::test]
async fn accepting_a_branch_requires_observed_test_proof_from_that_run() {
    let (db, s) = store("accept_test_proof").await;
    let (_, token) = invite_join(&s, "box").await;
    let mut spec = new_task(
        "Check totals",
        TaskKind::Code {
            repo: "example/chairs".into(),
            base: None,
        },
    );
    spec.done_when = r#"{"command":{"argv":["make","test"],"timeout_secs":30}}"#.into();
    spec.proof.push(Proof {
        kind: ProofKind::Test,
        what: "The totals tests pass".into(),
    });
    let (goal, conv, tasks) =
        open_goal(&s, "alpha", "Check the totals", "Check the tests", &[spec]).await;
    let replies = keyed(vec![
        (
            "goal",
            ver(1, "accept", "The report says the tests passed."),
        ),
        (
            "goal",
            call(
                "verify",
                json!({"task":1,"verdict":"retry","note":"The test result was missing.","brief":"Run the totals tests and report the counts."}),
            ),
        ),
        ("goal", text("I asked for the test result.")),
        (
            "goal",
            ver(1, "accept", "The checked command passed on the branch."),
        ),
        ("goal", done("The totals tests passed.")),
        ("goal", text("The goal is done.")),
    ]);
    let core = driver(&db, &replies);
    let runner = Runner::new(&core, &token);
    let first = runner.take().await;
    let mut report = json!({"cause":"exit","exit_code":0,"head":"a".repeat(40),
        "result":"result: done\nstands: Tests passed.\nnext: Review the branch.\nproof 1: passed 3, failed 0, by make test\n"});
    assert_eq!(
        runner.end(&first, report.clone()).await,
        StatusCode::NO_CONTENT
    );
    wait_asked(&replies, "goal", 2).await;
    let refusal = content(&tool_refusal(&asked(&replies, "goal")[1]));
    assert!(refusal.contains("no matching command"), "{refusal}");
    let second = runner.take().await;
    report["claim"] = json!(second.claim);
    report["checks"] = json!(true);
    let post = |path: &str| {
        http()
            .post(format!("{}/node/runs/{}/{path}", api(&core), second.run.0))
            .bearer_auth(&token)
    };
    let request: Value = post("end")
        .json(&report)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let evidence = json!({"check_id": request["check_id"], "head": request["head"], "fingerprint": request["fingerprint"],
        "observation": {"kind":"command", "exit_code":0, "stdout_matches":true}});
    assert_eq!(
        post("check").json(&evidence).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    until("the branch was not accepted", async || {
        goal_state(&s, goal).await == "done"
    })
    .await;
    wait_settled(&s, conv).await;
    let states: Vec<_> = runs(&s, tasks[0])
        .await
        .into_iter()
        .map(|run| run.state)
        .collect();
    assert_eq!(states, ["rejected", "accepted"]);
}
