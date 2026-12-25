use lina_core::goals::{Proof, ProofKind};
use reqwest::StatusCode;

use crate::common::*;

const BRIEF: &str = "Collect five chair vendors with their prices.";

async fn submit_table(runner: &Runner, given: &Given, bytes: &'static [u8]) -> Value {
    use goals::check::{Observation, parse_condition, summarize};
    runner.upload(given, "review.json", bytes).await;
    let end = runner.req(reqwest::Method::POST, &format!("/runs/{}/end", given.run.0));
    let report = json!({"claim": given.claim, "cause":"exit", "exit_code":0, "checks":true,
        "result":"result: done\nstands: Reviewed.\nnext: Deliver.\nartifacts: review.json\nproof 1: review.json\n"});
    let check: Value = end
        .json(&report)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let condition = parse_condition(check["spec"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let observation = summarize(
        &condition,
        &Observation::File {
            path: "review.json",
            bytes,
        },
    );
    json!({"check_id":check["check_id"],"fingerprint":check["fingerprint"],"head":check["head"],"observation":observation})
}

async fn observe_table(runner: &Runner, given: &Given, answer: Value) {
    let req = runner.req(
        reqwest::Method::POST,
        &format!("/runs/{}/check", given.run.0),
    );
    assert_eq!(
        req.json(&answer).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn only_the_current_checked_table_applies_the_exclusion() {
    const OLD: &[u8] = br#"{"rows":["oak","pine"]}"#;
    const NEW: &[u8] = br#"{"rows":["oak"]}"#;
    let (db, s) = store("review_exclusion").await;
    let (_, token) = invite_join(&s, "box").await;
    let spec = |rows: Value| {
        json!({"file":{"path":"review.json","json":{"field":"rows","value":rows}}}).to_string()
    };
    let mut table = new_task("Review", other());
    table.tool = Some("lina-engine".into());
    table.done_when = spec(json!(["oak", "pine"]));
    let mut independent = new_task("Prices", other());
    independent.tool = table.tool.clone();
    independent.done_when = r#"{"nonempty_files":["prices.csv"]}"#.into();
    let (goal, conv, ids) = open_goal(
        &s,
        "alpha",
        "Review woods",
        "Review and price woods",
        &[table, independent],
    )
    .await;
    let change = "Exclude pine from the review.";
    let mut correction = add(&spec(json!(["oak"])), file_proof());
    correction["add"][0]["purpose"] = json!("Review");
    let command = r#"printf '%s' '{"rows":["oak","pine"]}' | sed 's/,"pine"//' > review.json
printf 'result: done\nstands: Reviewed.\nnext: Deliver.\nartifacts: review.json\nproof 1: review.json\n' > RESULT.md"#;
    correction["add"][0]["brief"] = json!(format!("{change}\n{command}"));
    correction["add"][0]["replaces"] = json!(1);
    correction["drop"] = json!([{"task":1,"why":change}]);
    correction["decided"] = json!([{"by":"person","said":change,"tier":2}]);
    // Revising the plan twice still implements the same owner instruction.
    let mut revision = correction.clone();
    revision["add"][0]["replaces"] = json!(3);
    revision["drop"][0]["task"] = json!(3);
    let m = Magpie::keyed(
        crate::goal_resend_worker::key,
        vec![
            ("worker", call("bash", json!({"command":command}))),
            ("worker", text("Reviewed.")),
            ("goal", call("plan", correction)),
            ("goal", call("plan", revision)),
            ("goal", text("Review revised.")),
            ("goal", text("Retry the review.")),
            ("goal", text("Ready.")),
            ("goal", text("Ready.")),
            ("goal", text("The review is ready.")),
        ],
    );
    let core = driver(&db, &m);
    let runner = Runner::engine(&core, &token);
    let (a, b) = (runner.take().await, runner.take().await);
    let (old, prices) = if a.task == ids[0] { (a, b) } else { (b, a) };
    let late = submit_table(&runner, &old, OLD).await;
    talk_item(&core, goal.0, change).await;
    let outcome = async || {
        let lines = history(&core, "/agents/alpha/talk").await;
        lines
            .iter()
            .find(|m| m["to_goal"] == true && m["text"] == change)
            .unwrap_or_else(|| panic!("{lines:?}"))["outcome"]
            .clone()
    };
    let saved = outcome().await;
    assert_eq!(saved["saved"]["decided"], 1, "{saved}");
    assert_eq!(saved["saved"]["dropped"], json!([1, 3]));
    assert_eq!(saved["delivery"], "read");
    runner.upload(&prices, "prices.csv", b"oak,10").await;
    runner
        .exit(
            &prices,
            "result: done\nstands: Prices.\nnext: Deliver.\nartifacts: prices.csv\n",
        )
        .await;
    let wrong = runner.take().await;
    assert!(wrong.brief.contains(change));
    observe_table(&runner, &wrong, submit_table(&runner, &wrong, OLD).await).await;
    wait_runs(&s, wrong.task, 2).await;
    assert_eq!(runs(&s, wrong.task).await[0].state, "rejected");
    observe_table(&runner, &old, late).await;
    until("old check pending", async || {
        runs(&s, old.task).await[0].state != "checking"
    })
    .await;
    assert_eq!(outcome().await["delivery"], "read");
    assert_eq!(goal_state(&s, goal).await, "open");

    // Only the obsolete and rejected uploads were scripted. The real node executes
    // the corrected brief and must upload and check the same bytes.
    let scratch = crate::lina_node::Scratch::new("review-correction");
    let bin = scratch.0.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::os::unix::fs::symlink(
        std::fs::canonicalize(crate::server::engine()).unwrap(),
        bin.join("lina-agent-runtime"),
    )
    .unwrap();
    let node = scratch.0.join("node");
    let _worker = crate::lina_node::Runner::start(&node, &core, &token, 1, &bin, &[]);
    until("review not proven", async || {
        runs(&s, wrong.task).await[1].state == "proven"
    })
    .await;
    let right = runs(&s, wrong.task).await[1].id;
    assert!(
        m.requests()
            .iter()
            .any(|req| crate::goal_resend_worker::key(req) == "worker"
                && joined(req).contains(change))
    );
    let file = node.join(format!("tasks/{}/work/review.json", wrong.task.0));
    assert_eq!(std::fs::read(file).unwrap(), NEW);
    let applied = outcome().await;
    assert_eq!(applied["delivery"], "applied", "{applied}");
    assert_eq!(
        applied["proof_ref"],
        json!({"run":right.0,"file":"review.json","sha256":sha256_hex(NEW)})
    );
    assert_eq!(runs(&s, prices.task).await[0].state, "proven");

    // The same revision may have been saved by a later wake citing the original
    // message. Change only its saving turn, leaving the instruction and proof intact.
    // With every run ended the driver wakes the goal three times, then reads it as stuck. A message sent before the
    // third wake ends can steer a wake instead of opening its own turn.
    wait_asked(&m, "goal", 6).await;
    wait_settled(&s, conv).await;
    talk_item(&core, goal.0, "What is the status?").await;
    let later: Uuid = sq1(
        &s,
        "alpha",
        "SELECT turn_id FROM talk.messages WHERE speaker='owner' ORDER BY message_id DESC LIMIT 1",
        &[],
    )
    .await;
    exec(
        &s,
        "UPDATE goals.tasks SET added_turn=$1 WHERE task_id=$2",
        &[&later, &wrong.task.0],
    )
    .await;
    assert_eq!(outcome().await["proof_ref"], applied["proof_ref"]);
}

#[tokio::test]
async fn a_passing_observation_cannot_certify_a_different_upload() {
    let (db, s) = store("review_mismatch").await;
    let (_, token) = invite_join(&s, "box").await;
    let mut table = new_task("Review", other());
    table.done_when =
        r#"{"file":{"path":"review.json","json":{"field":"rows","value":["oak"]}}}"#.into();
    open_goal(&s, "alpha", "Review woods", "Exclude pine", &[table]).await;
    let m = keyed(vec![]);
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &token);
    let given = runner.take().await;
    let mut mismatch = submit_table(&runner, &given, br#"{"rows":["oak","pine"]}"#).await;
    // The node saw the corrected working copy, but uploaded the previous file.
    mismatch["observation"] =
        json!({"kind":"file","sha256":sha256_hex(br#"{"rows":["oak"]}"#),"json_matches":true});
    observe_table(&runner, &given, mismatch).await;
    until("check pending", async || {
        runs(&s, given.task).await[0].state != "checking"
    })
    .await;
    let attempts = runs(&s, given.task).await;
    assert_eq!(attempts[0].state, "rejected");
    assert!(attempts[0].cause.contains("review.json"));
}

fn add(done_when: &str, extra: Value) -> Value {
    let mut task = json!({"title": "Collect vendors", "purpose": "Vendors to choose from", "done_when": done_when, "kind": "other", "brief": BRIEF});
    for (key, value) in extra.as_object().unwrap() {
        task[key] = value.clone();
    }
    json!({"add": [task]})
}
fn branch_proof(kind: &str) -> Value {
    json!({"kind": kind, "repo": "https://example.com/owner/name.git", "proof": [{"kind": "branch", "what": "the change"}]})
}
fn file_proof() -> Value {
    json!({"proof": [{"kind": "file", "what": "the vendor list"}]})
}

#[tokio::test]
async fn handoff_dropping_the_report_does_not_let_the_table_prove_it() {
    let (_db, s) = store("contract_uncovered").await;
    let (goal, _) = reviewed_goal(&s, "Vendor table").await;
    let mut report = new_task("Price report", other());
    report.proof.push(Proof {
        kind: ProofKind::File,
        what: "report.md".into(),
    });
    shared(&s, async |tx| {
        let ids = goals::plan_change(tx, goal, &[report], &[]).await?;
        goals::plan_change(tx, goal, &[], &[(ids[0], "Change worker")]).await?;
        assert!(!goals::goal_done(tx, goal, Some("Ready"), &[], &[]).await?);
        assert_eq!(
            goals::goal_done_by_person(tx, goal).await?,
            goals::Marked::Done
        );
        Ok(())
    })
    .await;
    let line: String = q1(
        &s,
        "SELECT line FROM goals.goals WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert!(line.contains("Price report"), "{line}");
}

#[tokio::test]
async fn handoff_correction_keeps_the_table_but_delivers_only_the_new_report() {
    let (db, s) = store("contract_revision").await;
    let (_, token) = invite_join(&s, "box").await;
    let tasks = ["table.csv", "old.md"].map(|name| {
        let mut t = new_task(name, other());
        t.tool = Some("lina-engine".into());
        t.done_when = json!({"nonempty_files":[name]}).to_string();
        t.proof.push(Proof {
            kind: ProofKind::File,
            what: name.into(),
        });
        t
    });
    let (goal, _, _) = open_goal(&s, "alpha", "Check prices", "Correct the report", &tasks).await;
    let mut correction = add(r#"{"nonempty_files":["new.md"]}"#, file_proof());
    correction["add"][0]["replaces"] = json!(2);
    correction["add"][0]["purpose"] = json!("old.md");
    let m = keyed(vec![
        ("goal", call("plan", correction)),
        ("goal", text("The report needs a correction.")),
        ("goal", done("The table and corrected report are ready.")),
        ("goal", text("Delivered.")),
        ("app", text("Delivered.")),
    ]);
    let core = driver(&db, &m);
    let runner = Runner::engine(&core, &token);
    for _ in 0..3 {
        let given = runner.take().await;
        let n: i32 = q1(
            &s,
            "SELECT n FROM goals.tasks WHERE task_id=$1",
            &[&given.task.0],
        )
        .await;
        if n == 3 {
            assert_eq!(goal_state(&s, goal).await, "open");
        }
        let name = ["table.csv", "old.md", "new.md"][n as usize - 1];
        runner.upload(&given, name, b"prices").await;
        runner.exit(&given,&format!("result: done\nstands: Prices.\nnext: Deliver.\nartifacts: {name}\nproof 1: {name}\n")).await;
    }
    until("corrected goal did not close", async || {
        goal_state(&s, goal).await == "done"
    })
    .await;
    let finish = item(&core, goal.0).await;
    let current = finish["goal"]["finish"]["proven"].as_array().unwrap();
    assert_eq!(current.iter().map(|t| &t["n"]).collect::<Vec<_>>(), [1, 3]);
}

#[tokio::test]
async fn handoff_selects_the_kit_by_kind_and_refuses_a_procedure_or_impossible_test() {
    let mut valid = add("Compare prices", file_proof());
    valid["add"][0]["kind"] = json!("research");
    let mut invalid = add(r#"{"nonempty_files":["list.csv"]}"#, file_proof());
    invalid["add"][0]["proof"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"test","what":"price tests"}));
    let mut procedure = add("Compare prices", file_proof());
    procedure["add"][0]["skills"] = json!(["technical-writing"]);
    let replies = vec![
        ("goal", call_id("bad_test", "plan", invalid)),
        ("goal", call_id("procedure", "plan", procedure)),
        ("goal", call_id("research", "plan", valid)),
        ("goal", text("Planned.")),
    ];
    let (db, s) = store("contract_kind").await;
    open_goal(&s, "alpha", "Find chair vendors", "do it well", &[]).await;
    let home = temp_dir("contract_kind");
    let library = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills");
    std::os::unix::fs::symlink(library, home.join("skills")).unwrap();
    let m = keyed(replies);
    let _core = driver_home(&db, &m, &home);
    wait_asked(&m, "goal", 4).await;
    let turns = asked(&m, "goal");
    let error = tool_result(&turns[1], "bad_test");
    assert!(error.to_string().contains("proof 2"), "{error}");
    assert!(tool_result(&turns[2], "procedure")["error"].is_string());
    assert_eq!(tool_result(&turns[3], "research")["tasks"][0]["n"], 1);
    let task = TaskId(q1(&s, "SELECT task_id FROM goals.tasks", &[]).await);
    let brief = shared(&s, async |tx| {
        Ok(goals::handoff::Handoff::of(tx, task).await?.brief())
    })
    .await;
    assert!(brief.starts_with("Kind of work: research\n"), "{brief}");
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
        (
            add("vendors.md lists five vendors", branch_proof("other")),
            "only a code task pushes a branch to prove",
        ),
        (
            add("The parser reads dates", branch_proof("code")),
            "is not one of the person's Forge",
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

/// The sign-in is made up (lina#2733).
#[tokio::test]
async fn plan_makes_no_task_of_an_address_with_a_sign_in_and_repeats_none_of_it() {
    const SIGN_IN: &str = "made-up-sign-in";
    let code = |repo: &str| {
        let proof = json!([{"kind": "file", "what": "the vendor list"}]);
        add(
            "vendors.md lists five vendors",
            json!({"kind": "code", "repo": repo, "proof": proof}),
        )
    };
    let signed_in = format!("https://someone:{SIGN_IN}@example.com/owner/name.git");
    let plain = "git@example.com:owner/name.git";
    let replies = vec![
        ("goal", call_id("signed_in", "plan", code(&signed_in))),
        ("goal", call_id("plain", "plan", code(plain))),
        ("goal", text("One task is planned.")),
    ];
    let (_db, s, m, mut core) = planning("signed_in_plan", replies).await;
    wait_asked(&m, "goal", 3).await;
    let repos: Vec<String> = col1(&s, "SELECT repo FROM goals.tasks ORDER BY n", &[]).await;
    assert_eq!(repos, [plain], "a task was made of the address");
    let turns = asked(&m, "goal");
    let refusal = tool_result(&turns[1], "signed_in")["error"].to_string();
    assert!(refusal.contains("sign the node in to Git"), "{refusal}");
    assert_eq!(tool_result(&turns[2], "plain")["tasks"][0]["n"], 1);
    let log = core.stop_reading().join("\n");
    for (whose, text) in [("tool", &refusal), ("core", &log)] {
        assert!(!text.contains(SIGN_IN), "{whose}: {text}");
    }
}

#[tokio::test]
async fn plan_limits_at_delivery_to_direct_url_checks_and_goal_set_fails_closed() {
    let mut bad_file = add(r#"{"nonempty_files":["report.csv"]}"#, file_proof());
    bad_file["add"][0]["at_delivery"] = json!(true);
    let mut bad_handed = add(
        r#"{"url":{"url":"http://127.0.0.1:0/total","status":200,"body":"total=42"}}"#,
        file_proof(),
    );
    bad_handed["add"][0]["at_delivery"] = json!(true);
    bad_handed["add"][0]["agent"] = json!("beta");
    let mut good_url = add(
        r#"{"url":{"url":"http://127.0.0.1:0/total","status":200,"body":"total=42"}}"#,
        file_proof(),
    );
    good_url["add"][0]["at_delivery"] = json!(true);
    let replies = vec![
        ("goal", call_id("bad_file", "plan", bad_file)),
        ("goal", call_id("bad_handed", "plan", bad_handed)),
        ("goal", call_id("good_url", "plan", good_url)),
        ("goal", text("Planned.")),
    ];
    let (_db, s, m, _core) = planning("at_delivery_plan", replies).await;
    wait_asked(&m, "goal", 4).await;
    let turns = asked(&m, "goal");
    assert!(
        tool_result(&turns[1], "bad_file")
            .to_string()
            .contains("applies only to a url done_when check")
    );
    assert!(
        tool_result(&turns[2], "bad_handed")
            .to_string()
            .contains("takes no at_delivery check")
    );
    assert_eq!(tool_result(&turns[3], "good_url")["tasks"][0]["n"], 1);
    let at_delivery: bool = q1(
        &s,
        "SELECT coalesce(needs->'at_delivery' = 'true'::jsonb, false) FROM goals.tasks",
        &[],
    )
    .await;
    assert!(at_delivery);

    // Through the real goal_set tool, an unreachable/local at_delivery URL refuses closure,
    // keeps the goal open, sends no outgoing goal_end row, and persists unconfirmed status.
    let (db, s) = store("at_delivery_goal_set").await;
    let url = "http://127.0.0.1:0/total";
    let done_when = json!({"url":{"url":url,"status":200,"body":"total=42"}}).to_string();
    let mut spec = new_task("Published total", other());
    spec.done_when = done_when.clone();
    spec.needs.at_delivery = true;
    let (goal, conv, tasks) =
        open_goal(&s, "alpha", "Publish total", "Keep total current", &[spec]).await;
    let (_, token) = invite_join(&s, "box").await;
    let m = keyed(vec![
        ("goal", done("Published total 42.")),
        ("goal", text("Still open; current page is unconfirmed.")),
    ]);
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &token);
    let given = runner.take().await;
    let fp = goals::check::fingerprint(&done_when);
    let check_at: i64 = shared(&s, async |tx| {
        let node: Uuid = tx
            .query_one("SELECT node_id FROM goals.runs WHERE run_id = $1", &[&given.run.0])
            .await?
            .get(0);
        assert!(
            goals::run_end(
                tx,
                given.run,
                goals::Claim(given.claim),
                goals::End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: Some("result: done\nstands: Published.\nnext: Hand off.\n"),
                    head: None,
                },
            )
            .await?
        );
        let at: i64 = tx
            .query_one(
                "INSERT INTO goals.run_checks
                    (run_id, node_id, end_claim, kind, fingerprint, head, deadline, observation, observed_at)
                 VALUES ($1, $2, $3, 'url', $4, NULL, now() + interval '1 minute', $5, clock_timestamp() - interval '5 seconds')
                 RETURNING floor(extract(epoch FROM observed_at))::bigint",
                &[&given.run.0, &node, &given.claim, &fp, &json!({"kind":"get","status":200,"body_matches":true})],
            )
            .await?
            .get(0);
        tx.execute(
            "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL",
            &[&given.run.0],
        )
        .await?;
        goals::run_check(tx, given.run, goals::Check::Proven).await?;
        Ok(at)
    })
    .await;
    wait_asked(&m, "goal", 2).await;
    wait_settled(&s, conv).await;
    assert!(digest(&m, 0).contains("; rechecked at delivery"));
    let refusal = content(&tool_refusal(&asked(&m, "goal")[1]));
    assert!(refusal.contains("unconfirmed"), "{refusal}");
    assert!(refusal.contains("do not republish"), "{refusal}");
    assert_eq!(goal_state(&s, goal).await, "open");
    let outgoing: i64 = q1(
        &s,
        "SELECT count(*) FROM public.outgoing WHERE once_key = $1",
        &[&format!("goal_end:{}", goal.0)],
    )
    .await;
    assert_eq!(outgoing, 0);
    let shown = item(&core, tasks[0].0).await;
    assert_eq!(shown["task"]["delivery_check"]["status"], "unconfirmed");
    assert_eq!(
        shown["task"]["delivery_check"]["last_observation"],
        json!({"kind":"get","status":200,"body_matches":true})
    );
    assert_eq!(
        shown["task"]["delivery_check"]["last_observed_at"],
        check_at
    );
}
