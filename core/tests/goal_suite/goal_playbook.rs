//! A goal plans and checks by the criteria of its own target and method (lina#1573).

use crate::common::*;

const DOCUMENT: &str = "Stands on its own for a fresh reader";
const CODE: &str = "Done means an observable real result on the live path";
const REVIEW: &str = "Change nothing";
const WORK_ON: &str = "Pin the concrete check that proves the change worked before editing";
/// Lines of the same parts that only a conversation turn follows.
const CHAT_ONLY: [&str; 3] = ["`goal_open`", "`clarify`", "belong to a goal"];

const GOALS: [(&str, &str, Option<&str>, &[&str]); 3] = [
    (
        "Review the guide",
        "review",
        Some("document"),
        &[DOCUMENT, REVIEW],
    ),
    (
        "Review and edit the guide",
        "work-on",
        Some("document"),
        &[DOCUMENT, WORK_ON],
    ),
    ("Review the choice", "review", None, &[REVIEW]),
];

fn open(title: &str, how: &str, what: Option<&str>) -> Value {
    let mut args = json!({"title": title, "purpose": title, "direction": title, "expected": title, "how": how});
    if let Some(what) = what {
        args["what"] = json!(what);
    }
    args
}

fn task(file: &str) -> Value {
    json!({"title": file, "purpose": file, "kind": "other", "brief": format!("Write {file}."),
        "done_when": json!({"nonempty_files": [file]}).to_string(),
        "proof": [{"kind": "file", "what": file}]})
}

fn holds_only(text: &str, wanted: &[&str]) {
    for line in [DOCUMENT, CODE, REVIEW, WORK_ON] {
        assert_eq!(
            text.contains(line),
            wanted.contains(&line),
            "{line}\n{text}"
        );
    }
    for line in CHAT_ONLY {
        assert!(!text.contains(line), "{line}\n{text}");
    }
}

/// The wake's digest alone, without the results of the tools the turn called.
fn wake_digest(req: &Request) -> String {
    content(&messages(req)[0])
}

async fn finish(runner: &Runner, given: &Given, file: &str) {
    runner.upload(given, file, b"written").await;
    let result = format!(
        "result: done\nstands: Written.\nnext: Deliver.\nartifacts: {file}\nproof 1: {file}\n"
    );
    runner.exit(given, &result).await;
}

#[tokio::test]
async fn each_goal_plans_and_checks_by_the_criteria_of_its_own_target_and_method_alone() {
    let (db, s) = store("playbook_own").await;
    let (_, token) = invite_join(&s, "box").await;
    let m = Magpie::answering(|req| {
        let asked_tools = messages(req).iter().any(|m| m["role"] == "tool");
        if asked_tools {
            return text("Noted.");
        }
        if session(req) == "app" {
            let calls = GOALS.iter().enumerate().map(|(i, (title, how, what, _))| {
                (
                    format!("open-{i}"),
                    "goal_open".to_owned(),
                    open(title, how, *what),
                )
            });
            return Reply::Calls(calls.collect());
        }
        if joined(req).contains("Unverified results:") {
            return ver(1, "reject", "Checked against the criteria.");
        }
        let mut reviewed = task("notes.md");
        reviewed["done_when"] = json!("notes.md answers the request");
        call("plan", json!({"add": [reviewed]}))
    });
    let core = driver(&db, &m);
    talk(&core, "Look at the guide and the choice.").await;

    let runner = Runner::engine(&core, &token);
    for _ in GOALS {
        let given = runner.take().await;
        holds_only(&given.brief, &[]);
        finish(&runner, &given, "notes.md").await;
    }
    let wakes = |title: &str, part: &str| -> Vec<String> {
        asked(&m, "goal")
            .iter()
            .map(joined)
            .filter(|d| d.contains(&format!("Goal: {title}\n")) && d.contains(part))
            .collect()
    };
    for (title, _, _, wanted) in GOALS {
        until("the goal was not woken to plan and to verify", async || {
            !wakes(title, "Unverified results:").is_empty()
        })
        .await;
        for digest in wakes(title, "") {
            holds_only(&digest, wanted);
        }
    }
    let systems: std::collections::BTreeSet<String> = asked(&m, "goal")
        .iter()
        .map(|req| content(&req.body["messages"][0]))
        .collect();
    assert_eq!(systems.len(), 1, "the fixed prompt differs between goals");
}

#[tokio::test]
async fn a_corrected_target_keeps_the_named_check_and_holds_the_goal_until_the_rest_is_proven_again()
 {
    let (db, s) = store("playbook_corrected").await;
    let (_, token) = invite_join(&s, "box").await;
    let mut again = task("findings.md");
    again["replaces"] = json!(2);
    let corrected = json!({"playbook": {"how": "review", "what": "code", "keep": [1]}});
    let m = keyed(vec![
        (
            "app",
            call(
                "goal_open",
                open("Review the parser", "review", Some("document")),
            ),
        ),
        ("app", text("Opened.")),
        (
            "goal",
            call(
                "plan",
                json!({"add": [task("prices.csv"), task("findings.md")]}),
            ),
        ),
        ("goal", text("Planned.")),
        ("goal", call_id("corrected", "plan", corrected)),
        ("goal", text("Corrected.")),
        (
            "goal",
            call_id(
                "early",
                "goal_set",
                json!({"state": "done", "line": "Reviewed."}),
            ),
        ),
        ("goal", call_id("again", "plan", json!({"add": [again]}))),
        ("goal", text("Reviewing again.")),
        ("goal", done("The parser is reviewed.")),
        ("goal", text("Reviewed.")),
        ("app", text("Reviewed.")),
    ]);
    let core = driver(&db, &m);
    talk(&core, "Review the parser.").await;
    let (goal, conv) =
        row2::<Uuid, Uuid>(&s, "SELECT goal_id, conversation_id FROM goals.goals", &[]).await;

    let runner = Runner::engine(&core, &token);
    let (a, b) = (runner.take().await, runner.take().await);
    let (prices, findings) = if a.brief.contains("Write prices.csv.") {
        (a, b)
    } else {
        (b, a)
    };
    finish(&runner, &prices, "prices.csv").await;
    until("the prices were not proven", async || {
        runs(&s, prices.task).await[0].state == "proven"
    })
    .await;
    // The person corrects the target while the second task's run is still on its way, in a turn of its own.
    wait_settled(&s, conv).await;
    talk_item(&core, goal, "The parser's code, not its document.").await;
    finish(&runner, &findings, "findings.md").await;

    let redone = runner.take().await;
    assert_eq!(runs(&s, findings.task).await[0].state, "proven");
    assert_eq!(goal_state(&s, GoalId(goal)).await, "open");
    let turns = asked(&m, "goal");
    let after = |id: &str| {
        let answered = |req: &&Request| {
            messages(req)
                .iter()
                .any(|m| m["role"] == "tool" && m["tool_call_id"] == id)
        };
        let turn = turns.iter().find(answered);
        turn.unwrap_or_else(|| panic!("{id} has no result"))
    };
    let corrected = tool_result(after("corrected"), "corrected");
    assert_eq!(corrected["recheck"], json!([2]));
    holds_only(&corrected["criteria"].to_string(), &[CODE, REVIEW]);
    let refused = tool_result(after("early"), "early")["error"].to_string();
    assert!(
        refused.contains("task 2") && !refused.contains("task 1"),
        "{refused}"
    );
    holds_only(&wake_digest(after("early")), &[CODE, REVIEW]);

    finish(&runner, &redone, "findings.md").await;
    until("the goal did not end on the fresh proof", async || {
        goal_state(&s, GoalId(goal)).await == "done"
    })
    .await;
    let ended = item(&core, goal).await;
    let proven = ended["goal"]["finish"]["proven"].as_array().unwrap();
    assert_eq!(proven.iter().map(|t| &t["n"]).collect::<Vec<_>>(), [1, 3]);
}
